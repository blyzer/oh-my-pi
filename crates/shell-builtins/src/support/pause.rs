//! Moments at which a test can change the file system under a builtin.
//!
//! The write and read seams stop here right before each system call that
//! resolves a name. The module and every call of it exist in test builds only.

use std::{cell::RefCell, collections::BTreeSet, panic::Location};

use parking_lot::Mutex;

/// What a test runs at each point; it gets the name of the call that follows.
pub(crate) type Hook = Box<dyn FnMut(&'static str)>;

thread_local! {
	static HOOK: RefCell<Option<Hook>> = const { RefCell::new(None) };
}

/// The callers that reached a point, as file and line.
static SITES: Mutex<BTreeSet<(&'static str, u32)>> = Mutex::new(BTreeSet::new());

/// Stops before `call` and runs the hook of this thread, if it has one. A hook
/// that reaches a point itself is not run again for it.
#[track_caller]
pub(crate) fn at(call: &'static str) {
	let caller = Location::caller();
	SITES.lock().insert((caller.file(), caller.line()));
	let Some(mut hook) = HOOK.take() else {
		return;
	};
	hook(call);
	HOOK.set(Some(hook));
}

/// Runs `run` with `hook` at every point this thread reaches.
pub(crate) fn with<T>(hook: Hook, run: impl FnOnce() -> T) -> T {
	HOOK.set(Some(hook));
	let result = run();
	HOOK.set(None);
	result
}

/// Every caller that reached a point in this process so far.
pub(crate) fn sites() -> BTreeSet<(&'static str, u32)> {
	SITES.lock().clone()
}
