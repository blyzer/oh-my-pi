//! Concurrent `@tiny` description label for a spawned child (ADR 0023 D5-1).
//!
//! The label never gates the child. It starts beside the child's turn; once the
//! child settles it gets a short grace period, and a label that is not ready
//! leaves `ChildResult::description` unset, so the task card shows the
//! assignment's first line. The route is the one speech rewriting uses: the
//! kernel's `@tiny` role, with the role's own `commit` then `smol` fallback and
//! no hosted fallback of its own.

use std::{future::Future, time::Duration};

use omp_ai::chores::{ChoreBackend, describe::describe_assignment};
use omp_core::Str;
use tokio::{task::JoinHandle, time};
use tokio_util::sync::CancellationToken;

use crate::headless::kernel::{SpeechRewriteClient, SpeechRewriteClientError};

/// How long a label may outlive the child turn before the card falls back.
pub(super) const DEFAULT_GRACE: Duration = Duration::from_secs(1);

/// Deadline for the label call itself, independent of the child turn.
const LABEL_TIMEOUT: Duration = Duration::from_secs(6);

/// [`ChoreBackend`] over the kernel's `@tiny` route, cancelled with the child.
struct TinyChore {
	client: SpeechRewriteClient,
	cancel: CancellationToken,
}

impl ChoreBackend for TinyChore {
	type Error = SpeechRewriteClientError;

	fn complete(
		&mut self,
		instruction: &'static str,
		text: Str,
	) -> impl Future<Output = Result<Str, Self::Error>> + Send {
		let client = self.client.clone();
		let cancel = self.cancel.clone();
		async move { client.rewrite(instruction, text, cancel).await }
	}
}

/// A label call running beside the child turn. Dropping it abandons the call.
pub(super) struct LabelTask(JoinHandle<Option<Str>>);

impl LabelTask {
	fn start<B>(mut backend: B, assignment: Str) -> Self
	where
		B: ChoreBackend + Send + 'static,
	{
		Self(tokio::spawn(async move {
			match describe_assignment(&mut backend, assignment.as_str(), LABEL_TIMEOUT).await {
				Ok(output) => Some(output.label),
				Err(error) => {
					tracing::debug!(%error, "subagent description unavailable");
					None
				},
			}
		}))
	}
}

impl Drop for LabelTask {
	fn drop(&mut self) {
		// Aborting a finished task is a no-op; an unfinished one must not
		// outlive a child that failed before it could use the label.
		self.0.abort();
	}
}

/// Starts labelling `assignment` on the child's `@tiny` route. `None` when no
/// tiny role resolved, so the card keeps the assignment's first line.
pub(super) fn begin(
	client: Option<SpeechRewriteClient>,
	cancel: CancellationToken,
	assignment: Str,
) -> Option<LabelTask> {
	let client = client?;
	Some(LabelTask::start(TinyChore { client, cancel }, assignment))
}

/// Waits at most `grace` for the label, then gives up on it. The child's
/// settle time is therefore never delayed by more than `grace`.
pub(super) async fn settle(label: Option<LabelTask>, grace: Duration) -> Option<Str> {
	let mut task = label?;
	match time::timeout(grace, &mut task.0).await {
		Ok(Ok(label)) => label,
		Ok(Err(_)) | Err(_) => None,
	}
}

#[cfg(test)]
mod tests {
	use std::{future::Future, time::Duration};

	use omp_ai::chores::ChoreBackend;
	use omp_core::Str;
	use thiserror::Error;
	use tokio::time::{self, Instant};
	use tokio_util::sync::CancellationToken;

	use super::{DEFAULT_GRACE, LabelTask, begin, settle};

	const TURN: Duration = Duration::from_secs(5);

	#[derive(Debug, Error)]
	#[error("fake chore backend failed")]
	struct FakeFailure;

	/// Replies after `delay`, or fails when `reply` is `None`.
	struct FakeChore {
		delay: Duration,
		reply: Option<&'static str>,
	}

	impl ChoreBackend for FakeChore {
		type Error = FakeFailure;

		fn complete(
			&mut self,
			_instruction: &'static str,
			_text: Str,
		) -> impl Future<Output = Result<Str, FakeFailure>> + Send {
			let (delay, reply) = (self.delay, self.reply);
			async move {
				time::sleep(delay).await;
				reply.map(Str::new_static).ok_or(FakeFailure)
			}
		}
	}

	fn start(delay: Duration, reply: Option<&'static str>) -> LabelTask {
		LabelTask::start(FakeChore { delay, reply }, Str::new_static("Fix the lexer crash"))
	}

	#[tokio::test(start_paused = true)]
	async fn label_that_finishes_during_the_turn_becomes_the_description() {
		let label = start(Duration::from_millis(50), Some("\"Fix the lexer\"\n"));
		time::sleep(TURN).await;
		let settled = Instant::now();
		let description = settle(Some(label), DEFAULT_GRACE).await;
		assert_eq!(description.as_ref().map(Str::as_str), Some("Fix the lexer"));
		assert_eq!(settled.elapsed(), Duration::ZERO, "a ready label costs no wait");
	}

	#[tokio::test(start_paused = true)]
	async fn label_slower_than_the_grace_is_dropped_without_delaying_the_child() {
		let label = start(Duration::from_secs(30), Some("Fix the lexer"));
		time::sleep(TURN).await;
		let settled = Instant::now();
		let description = settle(Some(label), DEFAULT_GRACE).await;
		assert_eq!(description, None);
		assert!(settled.elapsed() <= DEFAULT_GRACE, "settled after {:?}", settled.elapsed());
	}

	#[tokio::test(start_paused = true)]
	async fn failed_or_absent_label_leaves_the_description_unset() {
		let failed = start(Duration::ZERO, None);
		time::sleep(TURN).await;
		assert_eq!(settle(Some(failed), DEFAULT_GRACE).await, None);

		let settled = Instant::now();
		assert!(begin(None, CancellationToken::new(), Str::new_static("Fix")).is_none());
		assert_eq!(settle(None, DEFAULT_GRACE).await, None);
		assert_eq!(settled.elapsed(), Duration::ZERO, "no role means no wait");
	}
}
