//! Landlock fallback plan and honest-degradation contracts.

use std::{
	path::{Path, PathBuf},
	sync::LazyLock,
};

use omp_sandbox::{
	Backend, Capability, DegradationPolicy, NetworkMode, Runner, SandboxError, SandboxSpec,
	WriteMode,
};
use tempfile::tempdir;

// The Landlock helper is this image again, as in `tests/bubblewrap.rs`.
#[cfg(target_os = "linux")]
#[used]
#[unsafe(link_section = ".init_array")]
static SANDBOX_CHILD_ENTRY: extern "C" fn() = {
	extern "C" fn entry() {
		if std::env::args_os()
			.nth(1)
			.is_some_and(|arg| arg == omp_sandbox::HIDDEN_CHILD_ARG)
		{
			match omp_sandbox::run_child_entry() {
				Ok(()) => std::process::exit(0),
				Err(error) => {
					eprintln!("sandbox child: {}", omp_sandbox::ErrorChain(&error));
					std::process::exit(1);
				},
			}
		}
	}
	entry
};

/// The policy travels in the helper's arguments, so a command that may write
/// the temporary directory finds no policy file there to widen the next launch.
/// Skips on a kernel without the required Landlock version, except in a run
/// that sets `OMP_REQUIRE_LIVE_LANDLOCK`.
#[cfg(target_os = "linux")]
#[test]
fn live_landlock_carries_its_policy_in_the_arguments_and_refuses_an_altered_one() {
	use std::{
		ffi::OsString,
		os::unix::ffi::{OsStrExt as _, OsStringExt as _},
		process::Command,
	};

	if !omp_sandbox::backend_status(Backend::Landlock).is_available() {
		assert!(
			std::env::var_os("OMP_REQUIRE_LIVE_LANDLOCK").is_none(),
			"OMP_REQUIRE_LIVE_LANDLOCK is set but Landlock is unavailable"
		);
		eprintln!("skipped: Landlock is unavailable");
		return;
	}
	let inside = tempdir().expect("writable temporary directory");
	let outside = tempfile::tempdir_in("/var/tmp").expect("directory outside the policy");
	let mut spec = SandboxSpec::new("/bin/sh");
	spec.args(["-c", "echo x > \"$1\" && ! (echo x > \"$2\") && echo confined", "sh"]);
	spec.arg(inside.path().join("allowed"));
	spec.arg(outside.path().join("refused"));
	spec.set_write(WriteMode::Scoped).set_allow_temp(true);
	spec.tolerate_missing(Capability::IpcRestrict);
	let runner = Runner::for_backend(Backend::Landlock);
	let plan = runner.compile(&spec).expect("Landlock plan");
	let prepared = runner.prepare(plan, &spec).expect("prepared Landlock");
	assert_eq!(prepared.args()[2], "--landlock");
	let policy = &prepared.args()[3];
	assert!(policy.as_bytes().starts_with(b"omp-landlock-"), "not a path: {policy:?}");

	for launch in ["first", "second"] {
		let output = prepared
			.command()
			.expect("prepared command")
			.output()
			.expect("launch Landlock probe");
		assert!(
			output.status.success(),
			"{launch} launch: {}",
			String::from_utf8_lossy(&output.stderr)
		);
		assert_eq!(output.stdout, b"confined\n", "{launch} launch");
	}
	assert!(!outside.path().join("refused").exists());

	let mut altered = policy.as_bytes().to_vec();
	altered.extend_from_slice(b"w1:/");
	let mut args = prepared.args().to_vec();
	args[3] = OsString::from_vec(altered);
	let output = Command::new(prepared.program().expect("helper"))
		.args(args)
		.output()
		.expect("launch with an altered policy");
	assert!(!output.status.success());
	assert_eq!(output.stdout, b"", "the command must not start");
	let stderr = String::from_utf8_lossy(&output.stderr);
	assert!(stderr.contains("altered Landlock policy"), "{stderr}");
}

/// Needs no Landlock: the helper refuses before it asks the kernel for
/// anything.
#[cfg(target_os = "linux")]
#[test]
fn the_helper_starts_nothing_without_an_intact_policy() {
	let root = tempdir().expect("policy directory");
	let file = root.path().join("policy");
	std::fs::write(&file, "omp-landlock-v2:").expect("policy file");
	let output = std::process::Command::new(std::env::current_exe().expect("test executable"))
		.args([omp_sandbox::HIDDEN_CHILD_ARG, "enabled", "--landlock"])
		.arg(&file)
		.args(["--", "/bin/echo", "started"])
		.output()
		.expect("launch the helper");
	assert!(!output.status.success());
	assert_eq!(output.stdout, b"", "the command must not start");
	let stderr = String::from_utf8_lossy(&output.stderr);
	assert!(stderr.contains("altered Landlock policy"), "{stderr}");
}

#[test]
fn helper_argv_contract_carries_owned_policy_artifacts() {
	let target = executable();
	let mut spec = SandboxSpec::new(target);
	spec.tolerate_missing(Capability::IpcRestrict);
	let plan = Runner::for_backend(Backend::Landlock)
		.compile(&spec)
		.expect("Landlock plan");
	let argv = plan.argv();
	assert_eq!(argv[1], omp_sandbox::HIDDEN_CHILD_ARG);
	assert_eq!(argv[2], "disabled-strict");
	assert_eq!(argv[3], "--landlock");
	assert_eq!(argv[4], "@omp-sandbox-landlock-policy@");
	assert_eq!(argv[5], "--");
	assert_eq!(Path::new(&argv[6]), target);
	assert!(plan.enforced().contains(Capability::NetDisable));
	assert!(plan.enforced().contains(Capability::FsWriteDeny));
	assert!(!plan.enforced().contains(Capability::IpcRestrict));
	assert!(
		plan.caveats().iter().any(|caveat| {
			caveat.capability.is_none() && caveat.message.as_str().contains("/proc")
		})
	);
}

/// Without a process namespace an open network keeps the filter that denies
/// signals.
#[test]
fn open_network_keeps_the_signal_denying_filter() {
	let mut spec = SandboxSpec::new(executable());
	spec.set_network(NetworkMode::Enabled);
	spec.tolerate_missing(Capability::IpcRestrict);
	let plan = Runner::for_backend(Backend::Landlock)
		.compile(&spec)
		.expect("Landlock plan");
	assert_eq!(plan.argv()[2], "enabled");
}

#[test]
fn backend_never_claims_namespace_guarantees() {
	let capabilities = Backend::Landlock.capabilities();
	assert!(!capabilities.contains(Capability::IpcRestrict));
	assert!(!capabilities.contains(Capability::KernelIsolation));
}

#[cfg(unix)]
#[test]
fn pathname_socket_allowance_fails_closed_without_exact_enforcement() {
	use std::os::unix::net::UnixListener;

	let root = tempdir().expect("socket root");
	let socket = root.path().join("service.sock");
	let _listener = UnixListener::bind(&socket).expect("Unix listener");
	let mut spec = SandboxSpec::new(executable());
	spec.allow_unix_socket(&socket).expect("socket allowance");
	spec.set_degradation(DegradationPolicy::AllowCaveats);
	let error = Runner::for_backend(Backend::Landlock)
		.compile(&spec)
		.expect_err("exact Unix-socket grant must fail closed");
	assert!(matches!(error, omp_sandbox::SandboxError::EnforcementUnavailable {
		backend:   Backend::Landlock,
		authority: "Unix-domain socket path grants",
	}));
}

/// Landlock has no private network to put a relay in, so a command could go
/// around the proxy. Dropping the endpoint would hand it an open network.
#[test]
fn a_scoped_proxy_endpoint_is_refused_rather_than_ignored() {
	let mut spec = SandboxSpec::new(executable());
	spec.set_network(NetworkMode::Outbound);
	spec
		.set_proxy_endpoint(18443, Some(Path::new("/run/omp-test/broker.sock")))
		.expect("proxy endpoint");
	spec.set_degradation(DegradationPolicy::AllowCaveats);
	let error = Runner::for_backend(Backend::Landlock)
		.compile(&spec)
		.expect_err("an endpoint that cannot be enforced must fail closed");
	assert!(matches!(error, SandboxError::EnforcementUnavailable {
		backend:   Backend::Landlock,
		authority: "scoped proxy endpoint",
	}));
}

#[test]
fn nested_write_deny_is_rejected_or_reported_without_false_claim() {
	let root = tempdir().expect("write root");
	let denied = root.path().join("denied");
	std::fs::create_dir(&denied).expect("denied directory");
	let mut spec = SandboxSpec::new(executable());
	spec.set_write(WriteMode::Scoped);
	spec.allow_write(root.path()).expect("write root");
	spec.deny_write(&denied).expect("nested write denial");
	let error = Runner::for_backend(Backend::Landlock)
		.compile(&spec)
		.expect_err("additive Landlock rules cannot subtract a child");
	assert!(matches!(
		error,
		SandboxError::BackendCapabilities { backend: Backend::Landlock, missing }
			if missing.contains(Capability::FsWriteDeny)
	));

	spec.set_degradation(DegradationPolicy::AllowCaveats);
	let plan = Runner::for_backend(Backend::Landlock)
		.compile(&spec)
		.expect("degraded write plan");
	assert!(!plan.enforced().contains(Capability::FsWriteDeny));
	assert!(plan.enforced().contains(Capability::FsWriteScope));
}

#[test]
fn outbound_mode_is_seccomp_backed_without_namespace_claims() {
	let mut spec = SandboxSpec::new(executable());
	spec.set_network(NetworkMode::Outbound);
	spec.tolerate_missing(Capability::IpcRestrict);
	let plan = Runner::for_backend(Backend::Landlock)
		.compile(&spec)
		.expect("outbound Landlock plan");
	assert!(plan.enforced().contains(Capability::NetOutbound));
	assert!(!plan.enforced().contains(Capability::IpcRestrict));
}

#[cfg(not(target_os = "linux"))]
#[test]
fn abi_probe_is_absent_off_linux() {
	assert_eq!(omp_sandbox::landlock_abi(), None);
	assert!(!omp_sandbox::backend_status(Backend::Landlock).is_available());
}

/// The probe binary, canonicalized the way `SandboxSpec` canonicalizes the
/// program path.
///
/// usr-merged distributions make `/bin` a symlink to `/usr/bin`, so the
/// compiled plan carries `/usr/bin/echo` while a literal `/bin/echo` does not
/// match it. Canonicalizing here keeps the expectation equal to whatever the
/// host actually resolves, on merged and unmerged layouts alike.
fn executable() -> &'static Path {
	static PATH: LazyLock<PathBuf> = LazyLock::new(|| {
		let literal = if cfg!(windows) {
			Path::new("C:\\Windows\\System32\\cmd.exe")
		} else {
			Path::new("/bin/echo")
		};
		literal
			.canonicalize()
			.unwrap_or_else(|_| literal.to_path_buf())
	});
	&PATH
}
