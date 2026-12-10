//! Completion probe host (ADR 0056 P3): one estimate per running subagent job.
//!
//! The probe runs at depth 0 only, on an interactive host only, and only while
//! `sv_task_completion_probe` is on. Each probe copies the child's journal
//! through the private root `/seance` uses (ADR 0056 D3), composes the child's
//! own kernel options over that copy, asks one question, and writes the parsed
//! estimate to the parent's job node. The child's own journal is only read.

use std::{path::PathBuf, sync::Arc};

use omp_agent::{RunControl, TurnInput};
use omp_con::Ctx;
use omp_core::Str;
use tokio_util::sync::CancellationToken;

use super::{
	settings::{SV_TASK_COMPLETION_PROBE, SV_TASK_RECURSION_DEPTH},
	workpool_scheduler::SessionMutator,
};
use crate::{
	completion_probe::{ProbeOutcome, probe_delay, run_probe},
	consult::{self, ConsultSource},
	headless::kernel::{KernelOptions, compose_kernel},
};

/// The one question a probe asks, answered as one JSON line.
///
/// It states the reply limits of ADR 0056 D7, because `parse_reply` drops a
/// reply that breaks them. The numbers here must equal
/// [`MAX_STAGE_CHARS`](crate::completion_probe::MAX_STAGE_CHARS) and
/// [`MAX_WATCH_CHARS`](crate::completion_probe::MAX_WATCH_CHARS); a test below
/// fails when they drift.
pub const PROBE_TASK: &str =
	"Estimate how far this subagent's work has progressed. Reply with exactly one line of JSON and \
	 nothing else: {\"pct\": <0-100>, \"stage\": \"<what it is doing now>\", \"watch\": \"<what to \
	 watch for>\"}. pct is an integer from 0 to 100. stage is at most 80 characters. watch is at \
	 most 200 characters. A longer stage or watch makes the whole reply unusable, so keep both \
	 short. Do not call tools.";

/// Whether a probe may run for a child spawned by a session at `depth`: depth
/// 0 only, and only while the convar is on. The interactive-host condition is
/// decided where the parent's mutator is attached.
#[must_use]
pub const fn gate(depth: u32, enabled: bool) -> bool {
	depth == 0 && enabled
}

/// Whether the probe may run for a child spawned under `parent`.
#[must_use]
pub fn enabled(parent: &Ctx) -> bool {
	gate(SV_TASK_RECURSION_DEPTH.get(parent), SV_TASK_COMPLETION_PROBE.get(parent))
}

/// Everything one probe reads from the child it estimates.
pub struct ProbeSource {
	/// The child's job id.
	pub id:           Str,
	/// The child's model selector.
	pub model:        Str,
	/// The child's own journal; it is only read, through a private copy.
	pub session_path: PathBuf,
	/// Data directory the child composed under.
	pub data_dir:     PathBuf,
	/// Project root the child works in.
	pub project_root: PathBuf,
	/// The probe copy's own context, never the child's.
	pub ctx:          Arc<Ctx>,
	/// The child's kernel options; the probe overrides the session and posture.
	pub options:      KernelOptions,
}

/// A probe source plus the parent's write path for its estimate.
pub(super) struct ProbeTarget {
	pub(super) source:  ProbeSource,
	pub(super) mutator: SessionMutator,
}

/// Starts the probe loop for one child. The loop ends when the job no longer
/// reads `running` in the parent tree, or when a write or read of the parent
/// fails.
pub(super) fn spawn(target: ProbeTarget) {
	tokio::spawn(run(Arc::new(target)));
}

async fn run(target: Arc<ProbeTarget>) {
	let cancel = CancellationToken::new();
	let mut attempt = 0_u32;
	loop {
		tokio::time::sleep(probe_delay(attempt)).await;
		attempt = attempt.saturating_add(1);
		match target
			.mutator
			.job_running(&cancel, target.source.id.as_str())
			.await
		{
			Ok(true) => {},
			Ok(false) | Err(_) => return,
		}
		let asked = Arc::clone(&target);
		match run_probe(&cancel, move || ask(asked)).await {
			ProbeOutcome::Estimate(estimate) => {
				match target
					.mutator
					.record_estimate(&cancel, target.source.id.as_str(), &estimate)
					.await
				{
					Ok(true) => {},
					Ok(false) | Err(_) => return,
				}
			},
			ProbeOutcome::Dropped(error) => {
				tracing::debug!(%error, "completion probe reply dropped");
			},
			ProbeOutcome::Aborted => return,
		}
	}
}

/// One probe: a private copy of the child's journal, the child's own options
/// over it, and one turn that asks for the JSON line. Any failure reads as an
/// empty reply, which the parser drops.
async fn ask(target: Arc<ProbeTarget>) -> String {
	ask_source(&target.source).await
}

/// One probe over `source`: the body of the loop's `ask`, public so a host
/// test can drive it against a scripted gateway.
pub async fn ask_source(source: &ProbeSource) -> String {
	let consult_source = ConsultSource {
		id:    source.id.clone(),
		path:  source.session_path.clone(),
		model: source.model.clone(),
	};
	let root = match consult::prepare_root(&std::env::temp_dir(), &consult_source) {
		Ok(root) => root,
		Err(error) => {
			tracing::debug!(%error, "completion probe copy failed");
			return String::new();
		},
	};
	let options = KernelOptions {
		session: Some(root.journal().to_path_buf()),
		sessions_dir: Some(root.path().to_path_buf()),
		sessions: None,
		session_name: None,
		parent_session: None,
		approval_mode: Some(omp_contract::posture::ApprovalMode::AlwaysAsk),
		..source.options.clone()
	};
	let composed = compose_kernel(
		&source.data_dir,
		&source.project_root,
		source.model.as_str(),
		Arc::clone(&source.ctx),
		options,
	)
	.await;
	let (mut kernel, mut session, _) = match composed {
		Ok(composed) => composed,
		Err(error) => {
			tracing::debug!(%error, "completion probe composition failed");
			return String::new();
		},
	};
	let control = RunControl::new(CancellationToken::new(), None).with_request_budget(1);
	let input = TurnInput { text: Str::new_static(PROBE_TASK), attachments: Vec::new() };
	match kernel.run_turn(&mut session, input, control).await {
		Ok(turn) => turn.assistant_text.as_str().to_owned(),
		Err(error) => {
			tracing::debug!(%error, "completion probe turn failed");
			String::new()
		},
	}
}

#[cfg(test)]
mod tests {
	use super::{PROBE_TASK, gate};
	use crate::completion_probe::{MAX_STAGE_CHARS, MAX_WATCH_CHARS};

	#[test]
	fn the_probe_runs_only_at_depth_zero_with_the_convar_on() {
		assert!(gate(0, true));
		assert!(!gate(0, false), "off by default: the convar gates the probe");
		assert!(!gate(1, true), "no probe for a child of a child");
		assert!(!gate(2, true));
	}

	#[test]
	fn the_probe_question_states_the_reply_limits() {
		// PROBE_TASK spells the limits out as literals; these assertions fail
		// when a constant in completion_probe.rs changes without the question.
		assert!(
			PROBE_TASK.contains(&format!("at most {MAX_STAGE_CHARS} characters")),
			"stage limit missing from PROBE_TASK"
		);
		assert!(
			PROBE_TASK.contains(&format!("at most {MAX_WATCH_CHARS} characters")),
			"watch limit missing from PROBE_TASK"
		);
	}
}
