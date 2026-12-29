//! What a script leaves running while it goes on: background jobs, coprocesses
//! and process substitutions.
//!
//! Each runs in a subshell on a thread of its own, for the reasons given at
//! [`crate::commands::spawn_stage`]. A job that is one external program needs
//! no shell at all, and one that is a builtin which never blocks needs no
//! thread (see [`JobPlace`]). A task of the runtime stands for it: it
//! never blocks, and what ends that task ends the thread, as soon as that waits
//! for something or asks whether it is cancelled. Only a system call that does
//! not return can keep the thread after that, and the slot that it holds (see
//! [`crate::stages`]) limits how many of those there can be.

use std::sync::Arc;

use futures::future::Either;
use tokio::{sync::oneshot, time};
use tokio_util::sync::{CancellationToken, DropGuard};

use crate::{
	ErrorKind, ExecutionExitCode, ExecutionParameters, ExecutionResult, Shell,
	commands::{self, Refused},
	error,
	extensions::ShellExtensions,
	job_queue::{self, JobQueue, Late, Ticket},
	jobs::JobJoinHandle,
	stages::{PATIENCE, StageLimits},
};

type StageResult = Result<ExecutionResult, error::Error>;

/// How long what a shell leaves running may run: until the session ends, or, in
/// a job, until that is aborted. What a job leaves behind when it ends by
/// itself passes to the shell that started the job.
#[derive(Clone)]
pub(crate) struct Lifetime {
	/// Fires when the session ends or the job is aborted.
	over:   CancellationToken,
	/// The job that this is the lifetime of.
	of_job: Option<Arc<JobLifetime>>,
}

struct JobLifetime {
	/// Fires when the job ended by itself.
	ended: CancellationToken,
	/// The lifetime of the shell that started the job.
	outer: Lifetime,
}

impl Lifetime {
	/// The lifetime of a new session, and what ends it.
	pub(crate) fn of_session() -> (Self, DropGuard) {
		let over = CancellationToken::new();
		(Self { over: over.clone(), of_job: None }, over.drop_guard())
	}

	/// The lifetime of a job that `over` aborts. `ended` tells that it ended by
	/// itself.
	fn of_job(self, over: CancellationToken, ended: CancellationToken) -> Self {
		Self { over, of_job: Some(Arc::new(JobLifetime { ended, outer: self })) }
	}

	pub(crate) async fn ends(self) {
		let mut lifetime = self;
		while let Some(job) = lifetime.of_job.clone() {
			tokio::select! {
				biased;
				() = lifetime.over.cancelled() => return,
				() = job.ended.cancelled() => {},
			}
			lifetime = job.outer.clone();
		}
		lifetime.over.cancelled().await;
	}
}

/// What a background job runs on.
#[derive(Clone, Copy, Debug)]
pub(crate) enum JobPlace {
	/// A thread of its own, of which there is a limited number.
	Thread,
	/// The runtime, for a job that never blocks. There can be any number.
	Runtime,
}

/// Runs `body` as a background job. To abort the returned task ends the job; to
/// drop the handle lets it go on.
pub(crate) fn spawn_job<SE: ShellExtensions, Body>(
	place: JobPlace,
	mut shell: Shell<SE>,
	mut params: ExecutionParameters,
	body: impl FnOnce(Shell<SE>, ExecutionParameters) -> Body,
) -> JobJoinHandle
where
	Body: Future<Output = StageResult> + Send + 'static,
{
	let aborted = params.split_cancel_token();
	let ended = CancellationToken::new();
	shell.lifetime = shell
		.lifetime
		.clone()
		.of_job(aborted.clone(), ended.clone());
	let job = match place {
		JobPlace::Thread => {
			let limits = shell.job_limits.clone();
			Either::Left(run(limits, aborted, shell, params, body))
		},
		JobPlace::Runtime => {
			let guard = aborted.drop_guard();
			let body = body(shell, params);
			Either::Right(async move {
				let result = body.await;
				guard.disarm();
				result
			})
		},
	};
	tokio::spawn(async move {
		let result = job.await;
		ended.cancel();
		result
	})
}

/// Makes a job on the runtime of `rest`, which has begun already. `aborted` is
/// the token that it runs with, and fires when the job is aborted.
pub(crate) fn go_on_as_job(
	aborted: CancellationToken,
	rest: impl Future<Output = StageResult> + Send + 'static,
) -> JobJoinHandle {
	let guard = aborted.drop_guard();
	tokio::spawn(async move {
		let result = rest.await;
		guard.disarm();
		result
	})
}

/// Runs `body`, the command of a process substitution, for as long as `shell`
/// lets it. Nobody asks for its result. One that is `kept`, by `exec`, is there
/// for as long as a job can be, and takes the place of one.
pub(crate) fn spawn_substitution<SE: ShellExtensions, Body>(
	kept: bool,
	shell: Shell<SE>,
	mut params: ExecutionParameters,
	body: impl FnOnce(Shell<SE>, ExecutionParameters) -> Body,
) where
	Body: Future<Output = StageResult> + Send + 'static,
{
	let aborted = params.split_cancel_token();
	let lifetime = shell.lifetime.clone();
	let limits = if kept {
		shell.job_limits.clone().with_patience()
	} else {
		shell.stage_limits.clone()
	};
	let substitution = run(limits, aborted, shell, params, body);
	tokio::spawn(async move {
		tokio::select! {
			biased;
			() = lifetime.ends() => {},
			_ = substitution => {},
		}
	});
}

/// Starts `body` on a thread of its own, or puts it in the queue for one, and
/// returns the wait for its result. To drop that wait ends the thread, and
/// fires `aborted` for the builtins and stages that `body` waits for.
///
/// When there is no thread for it, its standard error says so, and it fails. A
/// job waits instead, and its standard error says that after a while.
fn run<SE: ShellExtensions, Body>(
	limits: StageLimits,
	aborted: CancellationToken,
	shell: Shell<SE>,
	params: ExecutionParameters,
	body: impl FnOnce(Shell<SE>, ExecutionParameters) -> Body,
) -> impl Future<Output = StageResult> + Send + 'static
where
	Body: Future<Output = StageResult> + Send + 'static,
{
	let mut stderr = params.stderr(&shell);
	let limits = limits.until(Some(aborted.clone()));
	let is_patient = limits.is_patient();
	let ticket = limits.jobs().map(JobQueue::enter);
	let body = job_queue::run_as(ticket.as_ref(), Box::pin(body(shell, params)));
	let started = commands::start_on_own_thread(limits, body);
	// Made here, not in the task, which can be aborted before its first turn.
	let guard = aborted.drop_guard();
	async move {
		// From here on dropped after the receiver, so that the thread first learns
		// that nobody waits for it, and drops what it runs, as an aborted task does.
		let guard = guard;
		let ticket = ticket.inspect(Ticket::is_of_this_task);
		let mut started = Box::pin(started);
		let started = loop {
			tokio::select! {
				biased;
				started = &mut started => break started,
				() = time::sleep(PATIENCE), if is_patient => {
					match ticket.as_ref().map(Ticket::is_late) {
						Some(Late::Stuck(error)) => {
							let _ = std::io::Write::write_fmt(&mut stderr, format_args!("error: {error}\n"));
							return Ok(ExecutionExitCode::GeneralError.into());
						},
						Some(Late::Tell { running, waiting }) => {
							let _ = std::io::Write::write_fmt(
								&mut stderr,
								format_args!(
									"note: background jobs: {running} running, {waiting} waiting until others end; if all that run wait for those, only a cancel ends this\n"
								),
							);
						},
						Some(Late::Known) | None => {},
					}
				},
			}
		};
		let receiver: oneshot::Receiver<StageResult> = match started {
			Ok(receiver) => {
				if let Some(ticket) = &ticket {
					ticket.runs();
				}
				// The host waits until no copy of it is left.
				drop(stderr);
				receiver
			},
			Err(Refused { error, .. }) if matches!(error.kind(), ErrorKind::Interrupted) => {
				return Err(error);
			},
			Err(Refused { error, stage }) => {
				let _ = std::io::Write::write_fmt(&mut stderr, format_args!("error: {error}\n"));
				// Only now does a command that reads from it see the end, so that it cannot
				// go on before the reason is shown.
				drop(stage);
				return Ok(ExecutionExitCode::GeneralError.into());
			},
		};
		let result = receiver.await;
		guard.disarm();
		result.map_err(|_| ErrorKind::StageLost)?
	}
}
