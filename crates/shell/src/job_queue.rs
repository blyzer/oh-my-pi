//! The background jobs of a session that need a thread: which of them run, and
//! which wait until another one ends.
//!
//! They wait without end (see [`crate::stages`]), so this tells when to say so,
//! and when the wait would never end because the jobs that run wait for those
//! that do not.

use std::{
	collections::{HashMap, HashSet},
	sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use tokio::{sync::Semaphore, task};

use crate::ErrorKind;

/// The most redirections of one session that wait for the other end of a named
/// pipe.
const PIPE_WAIT_LIMIT: usize = 256;

tokio::task_local! {
	/// The job whose own code runs here. Its pipeline stages and what else has a
	/// thread of its own do not have it.
	static THIS_JOB: Option<Place>;
}

pub(crate) struct JobQueue {
	/// The most jobs that run at once.
	limit:      usize,
	state:      Mutex<State>,
	/// Room for redirections that wait for the other end of a named pipe. Their
	/// jobs may need no thread, and so no slot.
	pipe_waits: Arc<Semaphore>,
}

#[derive(Default)]
struct State {
	jobs:    HashMap<u64, Entry>,
	/// The number that the last job got.
	last:    u64,
	/// Whether the user knows that jobs wait. Holds until none does.
	is_told: bool,
}

#[derive(Default)]
struct Entry {
	/// The task that stands for the job, once that has begun.
	task:      Option<task::Id>,
	runs:      bool,
	/// The task of the job that this one waits for, and cannot end before.
	waits_for: Option<task::Id>,
}

/// One job in the queue.
#[derive(Clone)]
struct Place {
	queue:  Arc<JobQueue>,
	number: u64,
}

/// The place of a job, from its start in the queue to its end.
pub(crate) struct Ticket(Place);

/// What there is to do about a job that waits for long.
pub(crate) enum Late {
	/// The user should know.
	Tell { running: usize, waiting: usize },
	/// The user has been told.
	Known,
	/// It would wait for ever. It is no longer in the queue.
	Stuck(ErrorKind),
}

impl JobQueue {
	pub(crate) fn new(limit: usize) -> Self {
		Self { limit, state: Mutex::default(), pipe_waits: Arc::new(Semaphore::new(PIPE_WAIT_LIMIT)) }
	}

	pub(crate) const fn pipe_waits(&self) -> &Arc<Semaphore> {
		&self.pipe_waits
	}

	fn state(&self) -> MutexGuard<'_, State> {
		self.state.lock().unwrap_or_else(PoisonError::into_inner)
	}

	/// How many jobs have a slot or wait for one.
	#[cfg(test)]
	pub(crate) fn len(&self) -> usize {
		self.state().jobs.len()
	}

	pub(crate) fn enter(self: &Arc<Self>) -> Ticket {
		let mut state = self.state();
		state.last += 1;
		let number = state.last;
		state.jobs.insert(number, Entry::default());
		Ticket(Place { queue: Arc::clone(self), number })
	}
}

impl State {
	fn waiting(&self) -> usize {
		self.jobs.values().filter(|job| !job.runs).count()
	}

	fn note_end_of_queue(&mut self) {
		if self.waiting() == 0 {
			self.is_told = false;
		}
	}

	/// Whether every one of `limit` jobs waits for a job that waits in turn, or
	/// is in the queue. None of them can end then. If in doubt, it is not so: a
	/// job that waits for a program, or for any of several jobs, may go on.
	fn is_stuck(&self, limit: usize) -> bool {
		let tasks: HashSet<task::Id> = self.jobs.values().filter_map(|job| job.task).collect();
		let mut running = 0;
		for job in self.jobs.values().filter(|job| job.runs) {
			if !job.waits_for.is_some_and(|task| tasks.contains(&task)) {
				return false;
			}
			running += 1;
		}
		running >= limit
	}
}

impl Place {
	fn update(&self, change: impl FnOnce(&mut Entry)) {
		if let Some(job) = self.queue.state().jobs.get_mut(&self.number) {
			change(job);
		}
	}
}

impl Ticket {
	/// To be called in the task that others wait for.
	pub(crate) fn is_of_this_task(&self) {
		self.0.update(|job| job.task = task::try_id());
	}

	/// The job has a slot.
	pub(crate) fn runs(&self) {
		self.0.update(|job| job.runs = true);
		self.0.queue.state().note_end_of_queue();
	}

	/// To be asked now and then while the job waits for a slot.
	pub(crate) fn is_late(&self) -> Late {
		let Place { queue, number } = &self.0;
		let mut state = queue.state();
		let task = state.jobs.get(number).and_then(|job| job.task);
		let is_awaited = task.is_some()
			&& state
				.jobs
				.values()
				.any(|job| job.runs && job.waits_for == task);
		if is_awaited && state.is_stuck(queue.limit) {
			// Under the same lock, so that the others see that one of them can go on.
			state.jobs.remove(number);
			state.note_end_of_queue();
			return Late::Stuck(ErrorKind::TooManyJobs { limit: queue.limit });
		}
		if state.is_told {
			return Late::Known;
		}
		state.is_told = true;
		let waiting = state.waiting();
		Late::Tell { running: state.jobs.len() - waiting, waiting }
	}
}

impl Drop for Ticket {
	fn drop(&mut self) {
		let mut state = self.0.queue.state();
		state.jobs.remove(&self.0.number);
		state.note_end_of_queue();
	}
}

/// Runs `body` as the job with `ticket`, or as no job.
pub(crate) fn run_as<Body: Future>(
	ticket: Option<&Ticket>,
	body: Body,
) -> impl Future<Output = Body::Output> + use<Body> {
	THIS_JOB.scope(ticket.map(|ticket| ticket.0.clone()), body)
}

/// Records, until it is dropped, that the job whose code runs here waits for
/// `task`.
pub(crate) fn waits_for(task: task::Id) -> impl Drop + Send {
	let place = THIS_JOB.try_with(Clone::clone).ok().flatten();
	if let Some(place) = &place {
		place.update(|job| job.waits_for = Some(task));
	}
	Waits(place)
}

struct Waits(Option<Place>);

impl Drop for Waits {
	fn drop(&mut self) {
		if let Some(place) = &self.0 {
			place.update(|job| job.waits_for = None);
		}
	}
}
