//! Moments at which a test can change the file system between the policy's
//! check and the use of what it judged.
//!
//! The module and every call of it exist in test builds only. It has the shape
//! of `support::pause` in `omp-shell-builtins`, which does the same for the
//! builtins.

use std::cell::RefCell;

/// What a test runs at each point; it gets the name of the point.
pub(super) type Hook = Box<dyn FnMut(&'static str)>;

thread_local! {
	static HOOK: RefCell<Option<Hook>> = const { RefCell::new(None) };
}

/// Stops at `point` and runs the hook of this thread, if it has one. A hook
/// that reaches a point itself is not run again for it.
pub(super) fn at(point: &'static str) {
	let Some(mut hook) = HOOK.take() else {
		return;
	};
	hook(point);
	HOOK.set(Some(hook));
}

/// Runs `run` with `hook` at every point this thread reaches.
pub(super) fn with<T>(hook: Hook, run: impl FnOnce() -> T) -> T {
	HOOK.set(Some(hook));
	let result = run();
	HOOK.set(None);
	result
}
