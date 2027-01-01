//! `omp-exec-local` drives envd's concrete `ExecHost` through the `omp-exec`
//! contract (ADR 0049 D3.1). The local backend crate does not depend on envd;
//! these tests are the in-process proof that the implementor satisfies it. They
//! live in this crate because only it may say that the user turned the sandbox
//! off.

use std::{path::Path, sync::Arc, time::Duration};

use omp_adw::{ApprovalScope, NetworkScope, Posture, PostureError, Requirement, WriteScope};
use omp_core::Str;
use omp_exec::{
	BackendId, Eligibility, Enforcer, ExecutionBackend as _, ExecutionError, ExecutionEvent,
	ExecutionId, ExecutionRequest, ExecutionRun as _, Intent, MissingCapability, NeedSet, Outcome,
	OutputSpec, Platform, PlatformRequirement, Refusal, Rejection, ResourceRequirements,
	ToolchainId, Unplaceable,
};
use omp_exec_local::{Config, LocalBackend};

use crate::{
	exec::ExecHost as EnvironmentHost,
	exec_settings::{ExecSandboxMode, SandboxSettings},
};

/// A host whose user turned the sandbox off.
fn off_by_user(root: &Path) -> EnvironmentHost {
	let host = EnvironmentHost::new();
	host.configure_sandbox(
		&SandboxSettings {
			mode: ExecSandboxMode::Off,
			explicit: true,
			off_by_user: true,
			..SandboxSettings::default()
		},
		root,
	);
	host
}

/// A backend over `host`, whose configured posture says that it confines.
fn backend(root: &Path, host: EnvironmentHost) -> LocalBackend<EnvironmentHost> {
	LocalBackend::new(Config {
		id: BackendId::new_static("local"),
		root: root.to_path_buf(),
		host,
		platform: Platform::LINUX_X86_64,
		enforced: Posture {
			write:    WriteScope::WorkspaceWrite,
			network:  NetworkScope::Disabled,
			approval: ApprovalScope::Yolo,
		},
	})
}

fn request(argv: &[&'static str], requirement: Requirement) -> ExecutionRequest {
	ExecutionRequest {
		id: ExecutionId::new_static("local-test"),
		intent: Intent::Test,
		argv: argv.iter().copied().map(Str::new_static).collect(),
		cwd: Str::empty(),
		env: Arc::new([]),
		inputs: None,
		outputs: OutputSpec::Logs,
		toolchain: ToolchainId::new_static("local"),
		caches: Arc::new([]),
		platform: PlatformRequirement {
			os:            Platform::LINUX_X86_64.os,
			arch:          Platform::LINUX_X86_64.arch,
			needs_network: false,
			needs:         NeedSet::new(),
		},
		requirement,
		resources: ResourceRequirements::default(),
		eligibility: Eligibility::LocalPreferred,
		timeout: Duration::from_secs(10),
	}
}

#[tokio::test]
async fn exec_host_run_maps_output_and_exit() {
	let root = tempfile::tempdir().expect("temporary root");
	let request = request(&["printf", "local-ok"], Requirement::default());
	let mut run = backend(root.path(), off_by_user(root.path()))
		.start(request)
		.await
		.expect("local start");
	let mut output = Vec::new();
	loop {
		match run.next_event().await.expect("local event") {
			ExecutionEvent::Output(frame) => output.extend_from_slice(&frame.bytes),
			ExecutionEvent::Settled(Ok(result)) => {
				assert_eq!(result.outcome, Outcome::Exited { code: 0 });
				break;
			},
			ExecutionEvent::Settled(Err(error)) => panic!("local execution failed: {error}"),
			_ => {},
		}
	}
	assert_eq!(output, b"local-ok");
}

/// The requirement is checked against the host that runs the command, not
/// against the posture the settings describe.
#[tokio::test]
async fn a_host_without_a_sandbox_refuses_a_write_or_network_requirement() {
	let root = tempfile::tempdir().expect("temporary root");
	let backend = backend(root.path(), off_by_user(root.path()));
	for requirement in [
		Requirement::default().writing(WriteScope::WorkspaceWrite),
		Requirement::default().networking(NetworkScope::Scoped),
	] {
		let refused = backend
			.start(request(&["touch", "started"], requirement))
			.await
			.err()
			.expect("a requirement that the host does not meet");
		let ExecutionError::Unplaceable { need: Unplaceable::NoBackend { rejections } } = &refused
		else {
			panic!("{refused:?}");
		};
		let expected = if requirement.write.is_some() {
			matches!(&**rejections, [Rejection::Posture {
				error: PostureError::Write { resolved: WriteScope::Unconfined, .. },
			}])
		} else {
			matches!(&**rejections, [Rejection::Posture {
				error: PostureError::Network { resolved: NetworkScope::Unrestricted, .. },
			}])
		};
		assert!(expected, "{refused:?}");
	}
	assert!(!root.path().join("started").exists(), "no command started");
}

/// Only the user may let a command run without a sandbox: a host without
/// sandbox settings starts none, and neither does one where something other
/// than the user's settings turned the sandbox off.
#[tokio::test]
async fn a_host_whose_user_did_not_turn_the_sandbox_off_starts_no_command() {
	let root = tempfile::tempdir().expect("temporary root");
	let off_by_another = EnvironmentHost::new();
	off_by_another.configure_sandbox(
		&SandboxSettings { mode: ExecSandboxMode::Off, explicit: true, ..SandboxSettings::default() },
		root.path(),
	);
	for host in [EnvironmentHost::new(), off_by_another] {
		let refused = backend(root.path(), host)
			.start(request(&["touch", "started"], Requirement::default()))
			.await
			.err()
			.expect("no sandbox and no decision of the user");
		assert!(
			matches!(&refused, ExecutionError::Refused {
				refusal: Refusal {
					missing:     MissingCapability::Sandbox { .. },
					enforced_by: Enforcer::Host,
				},
			}),
			"{refused:?}"
		);
	}
	assert!(!root.path().join("started").exists(), "no command started");
}
