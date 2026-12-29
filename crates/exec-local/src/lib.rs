//! Local `omp-exec` backend through envd's process authority.

use std::{
	future::Future,
	path::{Component, Path, PathBuf},
	sync::Arc,
	time::Duration,
};

use omp_adw::{PhaseName, Posture, Requirement};
use omp_core::{Str, encoding::hex};
use omp_exec::{
	BackendCapabilities, BackendId, CacheSupport, CancelOutcome, CancelSupport, Enforcer, ExecError,
	ExecEvent, ExecHost, ExecRun, ExecutionBackend, ExecutionError, ExecutionEvent, ExecutionId,
	ExecutionRequest, ExecutionResult, ExecutionRun, HostConfinement, MissingCapability, Outcome,
	OutputFrame, OutputSpec, REFUSAL_PROP, ReattachHandle, Refusal, Rejection, ResumeSupport,
	Stream, Timing, TransferCounts, Unplaceable,
};
use omp_proto::{
	env::v1::{
		EnvironmentDelta, ExecOutcome, ExecRequest, OpenSessionRequest, OutputRequest, Script,
	},
	inference::v1::value::Kind,
};
use thiserror::Error;
use url::Url;

/// Configuration for one local backend.
#[derive(Clone)]
pub struct Config<H> {
	/// Operator-visible backend identity.
	pub id:       BackendId,
	/// Root used to resolve request-relative working directories.
	pub root:     PathBuf,
	/// Environment process authority.
	pub host:     H,
	/// Platform offered by the host.
	pub platform: omp_exec::Platform,
	/// Posture enforced by the host.
	pub enforced: Posture,
}

/// Local backend backed by an environment [`ExecHost`].
#[derive(Clone)]
pub struct LocalBackend<H: ExecHost> {
	config:       Arc<Config<H>>,
	capabilities: BackendCapabilities,
}

impl<H: ExecHost> LocalBackend<H> {
	/// Creates a local backend from an already-composed environment host.
	#[must_use]
	pub fn new(config: Config<H>) -> Self {
		let capabilities = BackendCapabilities {
			platforms:      Arc::new([config.platform]),
			needs:          omp_exec::NeedSet::new(),
			max_timeout:    None,
			action_cache:   CacheSupport::None,
			cancel:         CancelSupport::Confirmed,
			resume:         ResumeSupport::Unsupported,
			max_blob_bytes: None,
			warm_caches:    true,
			enforced:       config.enforced,
		};
		Self { config: Arc::new(config), capabilities }
	}

	/// Refuses a request whose requirement this host does not meet.
	///
	/// The write and network scope come from the host that runs the command. The
	/// configured posture only says what the settings ask for, and a host that
	/// never received them confines nothing.
	fn admit(&self, request: &ExecutionRequest) -> Result<(), ExecutionError> {
		if request.requirement == Requirement::default() {
			return Ok(());
		}
		let HostConfinement { write, network } = self.config.host.confinement();
		let posture = Posture { write, network, ..self.config.enforced };
		request
			.requirement
			.check(PhaseName::from_ref(request.id.as_str()), &posture)
			.map_err(|error| ExecutionError::Unplaceable {
				need: Unplaceable::NoBackend { rejections: Arc::new([Rejection::Posture { error }]) },
			})
	}
}

impl<H: ExecHost> ExecutionBackend for LocalBackend<H> {
	type Run = LocalRun<H>;

	fn id(&self) -> &BackendId<str> {
		&self.config.id
	}

	fn capabilities(&self) -> &BackendCapabilities {
		&self.capabilities
	}

	fn start(
		&self,
		request: ExecutionRequest,
	) -> impl Future<Output = Result<Self::Run, ExecutionError>> + Send + '_ {
		async move {
			if let Some(refusal) = self.config.host.command_refusal() {
				return Err(ExecutionError::Refused { refusal });
			}
			self.admit(&request)?;
			let cwd = resolve_cwd(&self.config.root, request.cwd.as_str()).map_err(config_error)?;
			let cwd_uri = Url::from_directory_path(&cwd)
				.map_err(|()| config_error(LocalError::InvalidCwd { cwd: request.cwd.clone() }))?
				.to_string();
			let mut environment = EnvironmentDelta::default();
			for entry in request.env.iter() {
				environment
					.set
					.insert(entry.name.to_string(), entry.value.to_string());
			}
			let opened = self
				.config
				.host
				.open_session(OpenSessionRequest {
					cwd_uri,
					env_delta: Some(environment),
					..OpenSessionRequest::default()
				})
				.await
				.map_err(infrastructure)?;
			let output_request = match &request.outputs {
				OutputSpec::Metadata => OutputRequest::Bounded,
				OutputSpec::Logs | OutputSpec::Artifacts { .. } | OutputSpec::All => {
					OutputRequest::Complete
				},
			};
			let script = quote_argv(&request.argv).map_err(config_error)?;
			let (_, run) = self
				.config
				.host
				.exec(
					ExecRequest {
						session: opened.session.clone(),
						source: Some(Script { text: script, ..Script::default() }),
						output_request: output_request as i32,
						..ExecRequest::default()
					},
					Some(request.timeout),
				)
				.await
				.map_err(infrastructure)?;
			Ok(LocalRun {
				host: self.config.host.clone(),
				session: opened.session,
				run,
				backend: self.config.id.clone(),
				id: request.id,
				operation: None,
				state: RunState::Queued,
				settled: None,
				timeout: request.timeout,
			})
		}
	}

	fn reattach(
		&self,
		handle: ReattachHandle,
		_context: omp_exec::ReattachContext,
	) -> impl Future<Output = Result<Self::Run, ExecutionError>> + Send + '_ {
		async move {
			let _ = handle;
			Err(config_error(LocalError::ReattachUnsupported))
		}
	}
}

/// Local run state mapped from environment-host events.
pub struct LocalRun<H: ExecHost> {
	host:      H,
	session:   bytes::Bytes,
	run:       H::Run,
	backend:   BackendId,
	id:        ExecutionId,
	operation: Option<Str>,
	state:     RunState,
	timeout:   Duration,
	/// The final event, held back while a last note goes out.
	settled:   Option<ExecutionEvent>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RunState {
	Queued,
	WaitingStart,
	WaitingEvents,
	Settled,
}

impl<H: ExecHost> ExecutionRun for LocalRun<H> {
	fn next_event(&mut self) -> impl Future<Output = Option<ExecutionEvent>> + Send + '_ {
		async move {
			match self.state {
				RunState::Queued => {
					self.state = RunState::WaitingStart;
					return Some(ExecutionEvent::Queued);
				},
				RunState::Settled => return self.settled.take(),
				RunState::WaitingStart | RunState::WaitingEvents => {},
			}
			match self.run.next_event().await? {
				ExecEvent::Started { exec_id } => {
					let operation = Str::from(hex::encode(&exec_id).into_string());
					self.operation = Some(operation.clone());
					self.state = RunState::WaitingEvents;
					Some(ExecutionEvent::Accepted {
						handle: ReattachHandle::new(self.backend.clone(), operation, self.id.clone()),
					})
				},
				ExecEvent::Output(frame) => Some(ExecutionEvent::Output(OutputFrame {
					stream: match omp_proto::env::v1::OutputChannel::try_from(frame.channel)
						.unwrap_or(omp_proto::env::v1::OutputChannel::Unspecified)
					{
						omp_proto::env::v1::OutputChannel::Stdout
						| omp_proto::env::v1::OutputChannel::Pty => Stream::Stdout,
						omp_proto::env::v1::OutputChannel::Stderr => Stream::Stderr,
						omp_proto::env::v1::OutputChannel::Unspecified => Stream::Stdout,
					},
					bytes:  omp_core::CowBytes::from(frame.data.to_vec()),
				})),
				ExecEvent::Exit(exit) => {
					self.state = RunState::Settled;
					let status = exit.status.unwrap_or_default();
					let notes = failure_notes(&status);
					let settled = settle(&self.backend, &self.id, self.timeout, status);
					let Some(bytes) = notes else {
						return Some(settled);
					};
					self.settled = Some(settled);
					Some(ExecutionEvent::Output(OutputFrame { stream: Stream::Stderr, bytes }))
				},
			}
		}
	}

	fn cancel(&self) -> impl Future<Output = CancelOutcome> + Send + '_ {
		async move {
			self.run.cancel();
			CancelOutcome::Requested
		}
	}

	fn detach(self) -> ReattachHandle {
		ReattachHandle::new(
			self.backend.clone(),
			self.operation.clone().unwrap_or_default(),
			self.id.clone(),
		)
	}
}

impl<H: ExecHost> Drop for LocalRun<H> {
	fn drop(&mut self) {
		let _ = self.host.close_session(&self.session);
	}
}

fn settle(
	backend: &BackendId<str>,
	id: &ExecutionId,
	timeout: Duration,
	status: omp_proto::env::v1::ExecStatusMsg,
) -> ExecutionEvent {
	let outcome = ExecOutcome::try_from(status.outcome).unwrap_or(ExecOutcome::Unspecified);
	let event = match outcome {
		ExecOutcome::Exited => Ok(ExecutionResult {
			id:             id.clone(),
			backend:        backend.to_owned(),
			outcome:        Outcome::Exited { code: status.exit_code.unwrap_or(1) },
			logs:           None,
			artifacts:      Arc::from([]),
			output_digests: std::collections::BTreeMap::new(),
			timing:         Timing {
				total: status.wall_clock_ms.min(u64::from(u32::MAX)) as u32,
				..Timing::default()
			},
			transfer:       TransferCounts::default(),
			cache_hit:      false,
			fallback:       None,
		}),
		ExecOutcome::Failed => status.exit_code.map_or_else(
			|| Err(ExecutionError::Infrastructure { source: Arc::new(LocalError::Failed) }),
			|code| {
				Ok(ExecutionResult {
					id:             id.clone(),
					backend:        backend.to_owned(),
					outcome:        Outcome::Exited { code },
					logs:           None,
					artifacts:      Arc::from([]),
					output_digests: std::collections::BTreeMap::new(),
					timing:         Timing::default(),
					transfer:       TransferCounts::default(),
					cache_hit:      false,
					fallback:       None,
				})
			},
		),
		ExecOutcome::Timeout => Err(ExecutionError::TimedOut { limit: timeout }),
		ExecOutcome::Cancelled => {
			Err(ExecutionError::Cancelled { remote: omp_exec::RemoteCancel::Confirmed })
		},
		ExecOutcome::Denied => Err(ExecutionError::Refused { refusal: refusal(&status) }),
		ExecOutcome::Unspecified => {
			Err(ExecutionError::Infrastructure { source: Arc::new(LocalError::Failed) })
		},
	};
	ExecutionEvent::Settled(event)
}

/// What the environment said about a command that failed, one note a line.
fn failure_notes(
	status: &omp_proto::env::v1::ExecStatusMsg,
) -> Option<omp_core::CowBytes<'static>> {
	if status.outcome == ExecOutcome::Exited as i32 || status.diags.is_empty() {
		return None;
	}
	let mut notes = String::new();
	for diag in &status.diags {
		notes.push('\n');
		notes.push_str(&diag.text);
	}
	notes.push('\n');
	Some(omp_core::CowBytes::from(notes.into_bytes()))
}

/// The refusal that a denied run's status carries.
fn refusal(status: &omp_proto::env::v1::ExecStatusMsg) -> Refusal {
	status
		.props
		.as_ref()
		.and_then(|props| props.fields.get(REFUSAL_PROP))
		.and_then(|value| match value.kind.as_ref()? {
			Kind::String(text) => serde_json::from_str(text).ok(),
			_ => None,
		})
		.unwrap_or(Refusal {
			missing:     MissingCapability::Unidentified,
			enforced_by: Enforcer::Sandbox,
		})
}

fn resolve_cwd(root: &Path, cwd: &str) -> Result<PathBuf, LocalError> {
	let relative = Path::new(cwd);
	if relative.is_absolute()
		|| relative
			.components()
			.any(|component| component == Component::ParentDir)
	{
		return Err(LocalError::InvalidCwd { cwd: Str::new(cwd) });
	}
	Ok(root.join(relative))
}

fn quote_argv(argv: &[Str]) -> Result<String, LocalError> {
	let Some(program) = argv.first() else {
		return Err(LocalError::EmptyArgv);
	};
	let mut command = String::new();
	for (index, arg) in argv.iter().enumerate() {
		if index != 0 {
			command.push(' ');
		}
		command.push('\'');
		for (part_index, part) in arg.split("'").enumerate() {
			if part_index != 0 {
				command.push_str("'\\''");
			}
			command.push_str(part.as_str());
		}
		command.push('\'');
	}
	if program.is_empty() {
		return Err(LocalError::EmptyArgv);
	}
	Ok(command)
}

fn config_error(error: LocalError) -> ExecutionError {
	ExecutionError::Config { source: Arc::new(error) }
}

fn infrastructure(error: ExecError) -> ExecutionError {
	ExecutionError::Infrastructure { source: Arc::new(error) }
}

#[derive(Debug, Error)]
enum LocalError {
	#[error("local execution argv is empty")]
	EmptyArgv,
	#[error("local execution working directory is invalid: {cwd}")]
	InvalidCwd { cwd: Str },
	#[error("local execution reattach is unsupported")]
	ReattachUnsupported,
	#[error("local execution failed")]
	Failed,
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn argv_quoting_preserves_single_quotes() {
		let argv = [Str::new_static("printf"), Str::new_static("a'b")];
		assert_eq!(quote_argv(&argv).expect("quote"), "'printf' 'a'\\''b'");
	}

	#[test]
	fn cwd_rejects_escape() {
		assert!(matches!(
			resolve_cwd(Path::new("/tmp/root"), "../escape"),
			Err(LocalError::InvalidCwd { .. })
		));
	}
}
