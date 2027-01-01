//! The entry point of every program that is omp: the `omp` binary and the
//! host that the end-to-end tests start in its place.
//!
//! omp starts itself again for its helper roles (the sandbox helper, eval, the
//! detached shell, workers and the extension host), so a program that stands in
//! for it must know them all. A copy of this file would fall behind.

use std::{env, panic, process::ExitCode};

use omp_core::self_protect::{self, Inspection, ProtectError};
use tokio::runtime;
#[cfg(windows)]
use windows_sys::Win32::System::Console;

use crate::{
	exit_diagnostics::SignalExit,
	ext_cli::{ExtensionCliFailure, ExtensionInterrupt},
	jobs_cmd::JobsInterrupted,
	print_mode::PrintFailure,
	startup_notice,
	usage_error::CliUsageError,
};

fn process_bootstrap() {
	omp_http::install_tls_provider();
	// Safety: `main` calls this before it builds the runtime, so no other thread
	// can concurrently read env.
	unsafe {
		env::remove_var("MallocStackLogging");
		env::remove_var("MallocStackLoggingNoCompact");
	}
	set_process_title();
}

#[cfg(any(target_os = "macos", target_os = "ios", target_os = "freebsd"))]
fn set_process_title() {
	// Safety: `c\"omp\"` is static, NUL terminated, and valid for setprogname.
	unsafe { libc::setprogname(c"omp".as_ptr()) };
}

#[cfg(target_os = "linux")]
fn set_process_title() {
	// Safety: PR_SET_NAME reads at most sixteen bytes from this static C string.
	unsafe {
		libc::prctl(libc::PR_SET_NAME, c"omp".as_ptr());
	}
}

#[cfg(windows)]
fn set_process_title() {
	let title = "omp\0".encode_utf16().collect::<Vec<_>>();
	// Safety: `title` is NUL terminated and remains alive for the call.
	unsafe {
		Console::SetConsoleTitleW(title.as_ptr());
	}
}

#[cfg(not(any(
	target_os = "macos",
	target_os = "ios",
	target_os = "freebsd",
	target_os = "linux",
	windows
)))]
fn set_process_title() {}

fn install_panic_hook() {
	panic::set_hook(Box::new(|info| {
		tracing::error!(target: "omp", panic = %info, "panic");
		eprintln!("\x1b[31momp internal error:\x1b[0m {info}");
	}));
}

/// Whether the user's other processes may inspect the role this process has.
///
/// The sandbox helper and the detached shell run the user's program with the
/// environment they were given, so there is nothing to hide from it. The
/// project daemon identifies a detached run by its `/proc/<pid>/exe` and stops
/// one that it cannot identify.
fn inspection() -> Inspection {
	let runs_user_program = env::args_os().nth(1).is_some_and(|arg| {
		arg == omp_sandbox::HIDDEN_CHILD_ARG || arg == omp_envd::shell_child::SHELL_CHILD_ARG
	});
	if runs_user_program {
		Inspection::Allowed
	} else {
		Inspection::Refused
	}
}

/// Runs omp with the arguments of this process.
///
/// Call it as the first statement of `main`: it must run before anything
/// starts a thread or reads the environment.
#[must_use]
pub fn main() -> ExitCode {
	// `#[tokio::main]` would start the runtime's threads before this statement.
	// SAFETY: nothing has started a thread or read the environment yet.
	let protection = unsafe { self_protect::protect_process(inspection()) };
	process_bootstrap();
	runtime::Builder::new_multi_thread()
		.enable_all()
		.build()
		.expect("Failed building the Runtime")
		.block_on(run(protection))
}

async fn run(protection: Result<(), ProtectError>) -> ExitCode {
	omp_observability::logging::init();
	install_panic_hook();
	if let Err(error) = protection {
		tracing::warn!(target: "omp", ?error, "other processes may read omp's startup environment");
	}
	if env::args_os()
		.nth(1)
		.is_some_and(|arg| arg == omp_sandbox::HIDDEN_CHILD_ARG)
	{
		return match omp_sandbox::run_child_entry() {
			Ok(()) => ExitCode::SUCCESS,
			Err(error) => {
				eprintln!("omp sandbox child: {}", omp_sandbox::ErrorChain(&error));
				ExitCode::FAILURE
			},
		};
	}
	if env::args_os()
		.nth(1)
		.is_some_and(|arg| arg == omp_envd::EVAL_CHILD_ARG)
	{
		return match omp_envd::run_eval_child_entry().await {
			Ok(()) => ExitCode::SUCCESS,
			Err(error) => {
				eprint!("omp eval child: {error}");
				let mut source = std::error::Error::source(&error);
				while let Some(cause) = source {
					eprint!(": {cause}");
					source = cause.source();
				}
				eprintln!();
				ExitCode::FAILURE
			},
		};
	}
	if env::args_os()
		.nth(1)
		.is_some_and(|arg| arg == omp_envd::shell_child::SHELL_CHILD_ARG)
	{
		return match omp_envd::shell_child::run_shell_child_entry().await {
			Ok(code) => code,
			Err(error) => {
				eprintln!("omp shell child: {error}");
				ExitCode::FAILURE
			},
		};
	}
	if env::args_os()
		.nth(1)
		.is_some_and(|arg| arg == omp_envd::worker_child::PY_WORKER_ARG)
	{
		return match omp_envd::worker_child::run_worker_child_entry() {
			Ok(()) => ExitCode::SUCCESS,
			Err(error) => {
				eprintln!("omp worker child: {error}");
				ExitCode::FAILURE
			},
		};
	}
	if env::args_os()
		.nth(1)
		.is_some_and(|arg| arg == omp_envd::exthost::EXT_HOST_ARG)
	{
		return match omp_envd::exthost::run_ext_host_entry() {
			Ok(()) => ExitCode::SUCCESS,
			Err(error) => {
				eprintln!("omp extension host: {error}");
				ExitCode::FAILURE
			},
		};
	}
	omp_observability::export::init();
	startup_notice::start_watchdog();
	let result = crate::run().await;
	startup_notice::stop_watchdog();
	omp_observability::export::shutdown();
	match result {
		Ok(()) => ExitCode::SUCCESS,
		Err(error) => {
			// A signal already committed its durable exit diagnostic. Preserve
			// the shell status without printing a second, misleading failure.
			// Usage diagnostics are stack-free and carry their explicit status.
			if let Some(signal) = error.downcast_ref::<SignalExit>() {
				ExitCode::from(signal.exit_code())
			} else if error.downcast_ref::<PrintFailure>().is_some() {
				ExitCode::FAILURE
			} else if let Some(usage) = error.downcast_ref::<CliUsageError>() {
				if usage.lowercase() {
					eprintln!("error: {usage}");
				} else {
					eprintln!("Error: {usage}");
				}
				ExitCode::from(usage.exit_code())
			} else if let Some(extension) = error.downcast_ref::<ExtensionCliFailure>() {
				eprintln!("{error:?}");
				ExitCode::from(extension.exit_code())
			} else if let Some(interrupt) = error.downcast_ref::<ExtensionInterrupt>() {
				ExitCode::from(interrupt.exit_code())
			} else if let Some(interrupt) = error.downcast_ref::<JobsInterrupted>() {
				ExitCode::from(interrupt.exit_code())
			} else {
				eprintln!("{error:?}");
				ExitCode::FAILURE
			}
		},
	}
}
