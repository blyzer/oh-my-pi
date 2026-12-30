//! Who waits for the work of a task: the extension callbacks behind a nested
//! callback.
//!
//! An extension runs one callback at a time. A callback that asks the host for
//! something waits for the answer, and the host can need another callback of
//! the same extension to give it: the guard that judges the device call that
//! the first one makes. That nested callback must run while the first one
//! waits.

use std::{
	future::Future,
	sync::{
		Arc,
		atomic::{AtomicUsize, Ordering},
	},
};

tokio::task_local! {
	static CURRENT: Callers;
}

/// The extension callbacks that wait for the current task, innermost first.
///
/// Work that nobody waits for has none, and so has a new task: whoever hands
/// work over and waits for it hands these over too.
#[derive(Clone, Debug, Default)]
pub struct Callers(Option<Arc<Caller>>);

#[derive(Debug)]
struct Caller {
	up:    Callers,
	depth: usize,
	/// The nested callbacks that it waits for now.
	waits: AtomicUsize,
}

/// Marks callbacks as waiting until it drops.
#[derive(Debug)]
pub struct CallersWait(Callers);

impl Callers {
	/// The callbacks that wait for this task.
	#[must_use]
	pub fn current() -> Self {
		CURRENT.try_with(Clone::clone).unwrap_or_default()
	}

	/// Runs `work`, for which these callbacks wait.
	pub async fn scope<F: Future>(self, work: F) -> F::Output {
		CURRENT.scope(self, work).await
	}

	/// These callbacks and a new one that they wait for.
	#[must_use]
	pub fn enter(&self) -> Self {
		Self(Some(Arc::new(Caller {
			up:    self.clone(),
			depth: self.depth() + 1,
			waits: AtomicUsize::new(0),
		})))
	}

	/// How many callbacks these are.
	#[must_use]
	pub fn depth(&self) -> usize {
		self.0.as_ref().map_or(0, |caller| caller.depth)
	}

	/// Marks each of these callbacks as waiting for a nested one.
	#[must_use = "they stop waiting when it drops"]
	pub fn wait(&self) -> CallersWait {
		self.each(|caller| {
			caller.waits.fetch_add(1, Ordering::Relaxed);
		});
		CallersWait(self.clone())
	}

	/// Whether the innermost of these callbacks waits for a nested one.
	#[must_use]
	pub fn waits(&self) -> bool {
		self
			.0
			.as_ref()
			.is_some_and(|caller| caller.waits.load(Ordering::Relaxed) > 0)
	}

	fn each(&self, visit: impl Fn(&Caller)) {
		let mut next = self.0.as_ref();
		while let Some(caller) = next {
			visit(caller);
			next = caller.up.0.as_ref();
		}
	}
}

impl Drop for CallersWait {
	fn drop(&mut self) {
		self.0.each(|caller| {
			caller.waits.fetch_sub(1, Ordering::Relaxed);
		});
	}
}
