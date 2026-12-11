//! Proves that the Linux sandbox child argument reaches the child entry in this
//! harness.
//!
//! The Linux sandbox confines a command by re-executing `current_exe()` with
//! `omp_sandbox::HIDDEN_CHILD_ARG`. This harness is a libtest binary, which
//! would reject that argument, so the child entry is dispatched before libtest
//! parses argv, as `omp`'s `main` does. The plain `.init_array` section runs
//! after std has recorded argv.

#[used]
#[unsafe(link_section = ".init_array")]
static SANDBOX_CHILD_ENTRY: extern "C" fn() = {
	extern "C" fn entry() {
		if std::env::args_os()
			.nth(1)
			.is_some_and(|arg| arg == omp_sandbox::HIDDEN_CHILD_ARG)
		{
			match omp_sandbox::run_child_entry() {
				// A successful child entry execs and never returns.
				Ok(()) => std::process::exit(1),
				Err(error) => {
					eprintln!("app test sandbox child: {}", omp_sandbox::ErrorChain(&error));
					std::process::exit(1);
				},
			}
		}
	}
	entry
};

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
