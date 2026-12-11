//! Proves that the Linux sandbox child argument reaches the child entry in this
//! crate's unit-test binary.
//!
//! The Linux backends confine a command by re-executing `current_exe()` with
//! `omp_sandbox::HIDDEN_CHILD_ARG`
//! (`crates/sandbox/src/backends/bubblewrap.rs`). In a libtest binary that
//! re-exec reaches libtest's option parser unless the binary dispatches the
//! child entry before libtest parses argv. The constructor below does that, as
//! the application's `main` does.

// Test-only: production binaries dispatch the child entry in their own `main`.
#[ctor::ctor]
fn hidden_child_entry() {
	if std::env::args_os()
		.nth(1)
		.is_some_and(|arg| arg == omp_sandbox::HIDDEN_CHILD_ARG)
	{
		match omp_sandbox::run_child_entry() {
			// A successful child entry execs and never returns.
			Ok(()) => std::process::exit(1),
			Err(error) => {
				eprintln!("driver test sandbox child: {}", omp_sandbox::ErrorChain(&error));
				std::process::exit(1);
			},
		}
	}
}

#[test]
fn the_hidden_child_argument_reaches_the_sandbox_child_entry() {
	let output = std::process::Command::new(std::env::current_exe().expect("test binary path"))
		.arg(omp_sandbox::HIDDEN_CHILD_ARG)
		.output()
		.expect("run the test binary as a sandbox child");
	let stderr = String::from_utf8_lossy(&output.stderr);
	assert!(
		!stderr.contains("Unrecognized option"),
		"libtest parsed the hidden child argument instead of the child entry: {stderr}"
	);
	assert_eq!(output.status.code(), Some(1), "stderr: {stderr}");
	assert!(
		stderr.contains("invalid hidden sandbox child arguments"),
		"the child entry did not run: {stderr}"
	);
}
