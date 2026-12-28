//! How many pipeline stages and command substitutions may run at the same time.
//!
//! Each has a thread of its own (see [`crate::commands::spawn_stage`]), and the
//! system's own limit on threads is no substitute for one here: where a script
//! reaches that, the runtime cannot start its threads either, and panics.
//!
//! A stage above a limit waits in a queue. It is refused only when no stage has
//! ended for a while: the running ones may all wait for the one in the queue,
//! as the levels of a deep recursion do. Bash does much the same when it cannot
//! fork: it tries again for 15 seconds, then gives up.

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

use crate::ErrorKind;

/// The most stages of one session, which a shell and all its subshells are.
/// Half of what the process allows, so that no session can take it all.
pub(crate) const SESSION_LIMIT: usize = 512;
/// The most stages in this process. macOS allows a process 2048 or 4096
/// threads, and the runtime needs some of them.
pub(crate) const PROCESS_LIMIT: usize = 1024;
/// How long a stage waits while no other one ends.
const PATIENCE: Duration = Duration::from_secs(15);

static PROCESS_SLOTS: LazyLock<Arc<StageSlots>> =
	LazyLock::new(|| Arc::new(StageSlots::new(PROCESS_LIMIT)));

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

	async fn take(self: Arc<Self>, patience: Duration) -> Result<Slot, ErrorKind> {
		let refused = ErrorKind::TooManyStages { limit: self.limit };
		if let Ok(permit) = Arc::clone(&self.free).try_acquire_owned() {
			return Ok(Slot { slots: self, _permit: permit });
		}
		// One future for the whole wait, because it holds the place in the queue.
		let mut permit = Box::pin(Arc::clone(&self.free).acquire_owned());
		loop {
			let ended = self.ended.load(Ordering::Relaxed);
			match time::timeout(patience, permit.as_mut()).await {
				Ok(Ok(permit)) => return Ok(Slot { slots: self, _permit: permit }),
				Err(_) if self.ended.load(Ordering::Relaxed) != ended => {},
				Ok(Err(_)) | Err(_) => return Err(refused),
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
	patience: Duration,
	/// Fires when the run that asks for a slot is cancelled.
	run:      Option<CancellationToken>,
}

impl StageLimits {
	/// The limits of a new session.
	pub(crate) fn for_session() -> Self {
		Self::new(SESSION_LIMIT, Arc::clone(&PROCESS_SLOTS), PATIENCE)
	}

	pub(crate) fn new(session: usize, process: Arc<StageSlots>, patience: Duration) -> Self {
		Self { session: Arc::new(StageSlots::new(session)), process, patience, run: None }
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
			_session: self.session.take(self.patience).await?,
			_process: self.process.take(self.patience).await?,
		})
	}
}
