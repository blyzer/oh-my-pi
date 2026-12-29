//! How many pipeline stages, substitutions and background jobs may run at the
//! same time.
//!
//! Each has a thread of its own (see [`crate::commands::spawn_stage`]), and the
//! system's own limit on threads is no substitute for one here: where a script
//! reaches that, the runtime cannot start its threads either, and panics.
//!
//! A stage above a limit waits in a queue. It is refused only when no stage has
//! ended for a while: the running ones may all wait for the one in the queue,
//! as the levels of a deep recursion do. Bash does much the same when it cannot
//! fork: it tries again for 15 seconds, then gives up.
//!
//! Background jobs and coprocesses have limits of their own. They can run for
//! as long as the session does, and nothing waits for them, so they must not
//! take what a pipeline needs. One above the limit is never refused: a script
//! that starts many and then waits for them all would not notice. It waits
//! until there is room or its run is cancelled, and says so after a while (see
//! [`crate::job_queue`]).
//!
//! A process substitution counts as a stage: the command that it is part of
//! waits for it. One that `exec` keeps for the rest of the session takes the
//! place of a job, but is refused as a stage is.

use std::{
	future,
	sync::{
		Arc, LazyLock,
		atomic::{AtomicUsize, Ordering},
	},
	time::Duration,
};

use tokio::{
	sync::{OwnedSemaphorePermit, Semaphore},
	time,
};
use tokio_util::sync::CancellationToken;

use crate::{ErrorKind, job_queue::JobQueue};

/// The most stages of one session, which a shell and all its subshells are.
/// Half of what the process allows, so that no session can take it all.
pub(crate) const SESSION_LIMIT: usize = 512;
/// The most stages in this process. macOS allows a process 2048 or 4096
/// threads, and the runtime needs some of them.
pub(crate) const PROCESS_LIMIT: usize = 1024;
/// The most background jobs and coprocesses of one session.
pub(crate) const SESSION_JOB_LIMIT: usize = 256;
/// The most of them in this process. With [`PROCESS_LIMIT`] this leaves the
/// runtime a quarter of the 2048 threads that a small Mac allows.
pub(crate) const PROCESS_JOB_LIMIT: usize = 512;
/// How long a stage waits while no other one ends.
pub(crate) const PATIENCE: Duration = Duration::from_secs(15);

static PROCESS_SLOTS: LazyLock<Arc<StageSlots>> =
	LazyLock::new(|| Arc::new(StageSlots::new(PROCESS_LIMIT)));
static PROCESS_JOB_SLOTS: LazyLock<Arc<StageSlots>> =
	LazyLock::new(|| Arc::new(StageSlots::new(PROCESS_JOB_LIMIT)));

/// The slots of a session or of the process.
pub(crate) struct StageSlots {
	limit: usize,
	/// Serves those that wait in the order in which they came.
	free:  Arc<Semaphore>,
	/// How many stages have given their slot back.
	ended: AtomicUsize,
}

impl StageSlots {
	pub(crate) fn new(limit: usize) -> Self {
		Self { limit, free: Arc::new(Semaphore::new(limit)), ended: AtomicUsize::new(0) }
	}

	async fn take(
		self: Arc<Self>,
		patience: Option<Duration>,
		refusal: fn(usize) -> ErrorKind,
	) -> Result<Slot, ErrorKind> {
		if let Ok(permit) = Arc::clone(&self.free).try_acquire_owned() {
			return Ok(Slot { slots: self, _permit: permit });
		}
		// One future for the whole wait, because it holds the place in the queue.
		let mut permit = Box::pin(Arc::clone(&self.free).acquire_owned());
		let Some(patience) = patience else {
			let permit = permit.await.map_err(|_| refusal(self.limit))?;
			return Ok(Slot { slots: self, _permit: permit });
		};
		loop {
			let ended = self.ended.load(Ordering::Relaxed);
			match time::timeout(patience, permit.as_mut()).await {
				Ok(Ok(permit)) => return Ok(Slot { slots: self, _permit: permit }),
				Err(_) if self.ended.load(Ordering::Relaxed) != ended => {},
				Ok(Err(_)) | Err(_) => return Err(refusal(self.limit)),
			}
		}
	}
}

struct Slot {
	slots:   Arc<StageSlots>,
	_permit: OwnedSemaphorePermit,
}

impl Drop for Slot {
	fn drop(&mut self) {
		self.slots.ended.fetch_add(1, Ordering::Relaxed);
	}
}

/// The right to run one stage, for as long as it lives.
pub(crate) struct StageSlot {
	_session: Slot,
	_process: Slot,
}

/// The limits that hold for a shell. Its clones, the subshells, share them.
#[derive(Clone)]
pub(crate) struct StageLimits {
	session:  Arc<StageSlots>,
	process:  Arc<StageSlots>,
	/// How long to wait while nothing ends. `None` is for ever.
	patience: Option<Duration>,
	/// The error for a limit that is reached.
	refusal:  fn(usize) -> ErrorKind,
	/// Fires when the run that asks for a slot is cancelled.
	run:      Option<CancellationToken>,
	/// Which jobs run and wait, if these are the limits of jobs.
	jobs:     Option<Arc<JobQueue>>,
}

impl StageLimits {
	/// The limits of a new session.
	pub(crate) fn for_session() -> Self {
		Self::new(SESSION_LIMIT, Arc::clone(&PROCESS_SLOTS), PATIENCE)
	}

	pub(crate) fn new(session: usize, process: Arc<StageSlots>, patience: Duration) -> Self {
		Self {
			session: Arc::new(StageSlots::new(session)),
			process,
			patience: Some(patience),
			refusal: |limit| ErrorKind::TooManyStages { limit },
			run: None,
			jobs: None,
		}
	}

	/// The limits of a new session on its background jobs.
	pub(crate) fn for_jobs_of_session() -> Self {
		Self::new(SESSION_JOB_LIMIT, Arc::clone(&PROCESS_JOB_SLOTS), PATIENCE).of_jobs()
	}

	/// Makes these the limits of background jobs, which wait without end.
	pub(crate) fn of_jobs(mut self) -> Self {
		self.refusal = |limit| ErrorKind::TooManyJobs { limit };
		self.patience = None;
		self.jobs = Some(Arc::new(JobQueue::new(self.session.limit)));
		self
	}

	/// The same slots for what a command waits for, and so must not wait for
	/// ever itself.
	pub(crate) fn with_patience(mut self) -> Self {
		self.patience = Some(PATIENCE);
		self
	}

	pub(crate) const fn jobs(&self) -> Option<&Arc<JobQueue>> {
		self.jobs.as_ref()
	}

	/// Whether the wait for a slot has no end of its own.
	pub(crate) const fn is_patient(&self) -> bool {
		self.patience.is_none()
	}

	/// How many slots of the session are taken.
	#[cfg(test)]
	pub(crate) fn taken(&self) -> usize {
		self.session.limit - self.session.free.available_permits()
	}

	/// Asks for one run, whose stages do not start any more once `run` fires.
	pub(crate) fn until(mut self, run: Option<CancellationToken>) -> Self {
		self.run = run;
		self
	}

	/// Takes a slot, which may have to be waited for. The first poll takes a
	/// free one, or a place in the queue.
	pub(crate) async fn take(mut self) -> Result<StageSlot, ErrorKind> {
		let run = self.run.take();
		let cancelled = async {
			match &run {
				Some(run) => run.cancelled().await,
				None => future::pending().await,
			}
		};
		tokio::select! {
			biased;
			() = cancelled => Err(ErrorKind::Interrupted),
			slot = self.wait() => slot,
		}
	}

	async fn wait(self) -> Result<StageSlot, ErrorKind> {
		// The limit of the session comes first, so that what waits for it holds
		// nothing that another session could use.
		Ok(StageSlot {
			_session: self.session.take(self.patience, self.refusal).await?,
			_process: self.process.take(self.patience, self.refusal).await?,
		})
	}
}
