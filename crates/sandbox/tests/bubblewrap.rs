//! Bubblewrap plan, preparation, and live confinement contracts.

use std::{
	fs,
	path::{Path, PathBuf},
	sync::LazyLock,
};

use omp_sandbox::{
	Backend, Capability, DegradationPolicy, FilesystemVirtualizationKind, NetworkMode,
	ResourceLimits, Runner, SandboxError, SandboxSpec, WriteMode,
};
use tempfile::tempdir;

// Linux confinement re-executes the current image as the sandbox child before
// entering the program. Dispatch that existing entry before libtest parses
// argv, exactly as the application does; no alternate sandbox host is
// introduced. The plain `.init_array` section runs after std has recorded argv.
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
					eprintln!("sandbox child: {error}");
					std::process::exit(1);
				},
			}
		}
	}
	entry
};

/// Where a plan puts the helper image inside the sandbox.
const HELPER: &str = "/dev/omp-sandbox-helper";

#[test]
fn broad_view_has_required_namespaces_and_runtime_mounts() {
	let plan = compile(SandboxSpec::new(executable()));
	let argv = plan.argv();
	assert_eq!(argv[1], "--die-with-parent");
	assert_eq!(argv[2], "--new-session");
	assert_eq!(argv[3], "--unshare-all");
	assert!(!argv.iter().any(|argument| argument == "--preserve-fds"));
	assert!(has_mount(argv, "--ro-bind", Path::new("/"), Path::new("/")));
	assert!(has_pair(argv, "--proc", Path::new("/proc")));
	assert!(has_pair(argv, "--dev", Path::new("/dev")));
	assert!(!argv.iter().any(|argument| argument == "--share-net"));
	assert!(plan.enforced().contains(Capability::NetDisable));
	assert!(plan.enforced().contains(Capability::FsReadHost));
	assert_enforced_subset(&plan);
}

#[test]
fn enabled_network_alone_shares_the_host_network_namespace() {
	let mut spec = SandboxSpec::new(executable());
	spec.set_network(NetworkMode::Enabled);
	spec.tolerate_missing(Capability::IpcRestrict);
	let plan = compile(spec);
	assert!(plan.argv().iter().any(|argument| argument == "--share-net"));
	assert!(plan.enforced().contains(Capability::NetEnable));
	assert!(!plan.enforced().contains(Capability::NetDisable));
	assert!(!plan.enforced().contains(Capability::IpcRestrict));
	assert_caveat(&plan, Capability::IpcRestrict);
	assert_enforced_subset(&plan);
}
#[test]
fn disabled_network_uses_hidden_seccomp_child_contract() {
	let target = executable();
	let plan = compile(SandboxSpec::new(target));
	let argv = plan.argv();
	let child = argv
		.iter()
		.position(|argument| argument == omp_sandbox::HIDDEN_CHILD_ARG)
		.expect("hidden sandbox child");
	assert_eq!(argv[child + 1], "disabled-strict");
	assert_eq!(argv[child + 2], "--");
	assert_eq!(Path::new(&argv[child + 3]), target);
	let helper = std::env::current_exe().expect("helper image");
	assert!(has_mount(argv, "--ro-bind", &helper, Path::new(HELPER)));
}

#[test]
fn bubblewrap_filter_is_installed_in_every_network_mode() {
	let target = executable();
	let helper = std::env::current_exe().expect("helper image");
	for (network, mode) in [
		(NetworkMode::Disabled, "disabled-strict"),
		(NetworkMode::Outbound, "outbound-unix-restricted"),
		(NetworkMode::Enabled, "enabled-pid-namespace"),
	] {
		for scoped in [false, true] {
			let mut spec = SandboxSpec::new(target);
			spec.set_network(network);
			spec.require_process_isolation();
			spec.require_tty_detach();
			if network == NetworkMode::Enabled {
				spec.tolerate_missing(Capability::IpcRestrict);
			}
			if scoped {
				spec.allow_read(target).expect("read scope");
			}
			let plan = compile(spec);
			let argv = plan.argv();
			let child = argv
				.iter()
				.position(|argument| argument == omp_sandbox::HIDDEN_CHILD_ARG)
				.unwrap_or_else(|| panic!("{network}: hidden sandbox child"));
			assert_eq!(argv[child - 2], "--");
			assert_eq!(argv[child - 1], HELPER);
			assert_eq!(argv[child + 1], mode);
			assert_eq!(argv[child + 2], "--");
			assert_eq!(Path::new(&argv[child + 3]), target);
			assert!(
				has_mount(argv, "--ro-bind", &helper, Path::new(HELPER)),
				"{network}: helper image"
			);
			assert!(plan.enforced().contains(Capability::ProcIsolate), "{network}");
			assert!(plan.enforced().contains(Capability::TtyDetach), "{network}");
			assert!(
				plan.caveats().iter().any(|caveat| {
					caveat.capability.is_none() && caveat.message.as_str().contains("ptrace")
				}),
				"{network}: the denial is reported"
			);
			assert_enforced_subset(&plan);
		}
	}
}

/// Denying the directory of the omp binary masks it, and the helper image is
/// bound after the mask at a path the mask does not cover.
#[test]
fn a_read_denial_of_the_helper_directory_keeps_the_helper_reachable() {
	let helper = std::env::current_exe().expect("helper image");
	let helper = fs::canonicalize(helper).expect("canonical helper image");
	let directory = helper.parent().expect("helper directory");
	let mut spec = SandboxSpec::new(executable());
	spec.deny_read(directory).expect("read denial");
	let plan = compile(spec);
	let argv = plan.argv();
	let target_index = |target: &Path| {
		argv
			.windows(3)
			.position(|mount| mount[0] == "--ro-bind" && Path::new(&mount[2]) == target)
			.expect("mount target")
	};
	assert_eq!(mount_source(argv, "--ro-bind", directory), Path::new("@omp-bwrap-directory-mask@"));
	assert!(target_index(directory) < target_index(Path::new(HELPER)));
	assert!(
		!has_mount(&argv[target_index(directory)..], "--ro-bind", &helper, &helper),
		"the denied path itself stays masked"
	);
	assert!(plan.enforced().contains(Capability::FsReadDeny));
}

#[test]
fn plan_without_proc_isolate_reports_unresolved() {
	assert_unresolved_without(Capability::ProcIsolate, SandboxSpec::require_process_isolation);
}

#[test]
fn plan_without_tty_detach_reports_unresolved() {
	assert_unresolved_without(Capability::TtyDetach, SandboxSpec::require_tty_detach);
}

#[test]
fn tty_detach_masks_the_console_only_when_required() {
	let null = Path::new("/dev/null");
	let console = Path::new("/dev/console");
	let plain = compile(SandboxSpec::new(executable()));
	assert!(
		!plain
			.argv()
			.iter()
			.any(|argument| argument == "/dev/console")
	);

	let mut spec = SandboxSpec::new(executable());
	spec.require_tty_detach();
	let plan = compile(spec);
	let argv = plan.argv();
	let device_view = mount_pair_index(argv, "--dev", Path::new("/dev"));
	assert!(has_mount(&argv[device_view..], "--dev-bind", null, console));
	assert!(plan.enforced().contains(Capability::TtyDetach));
}

#[cfg(unix)]
#[test]
fn a_writable_filesystem_root_drops_process_and_terminal_isolation() {
	assert_exposure_drops_isolation(|spec| allow_scoped_write(spec, "/"));
}

#[cfg(target_os = "linux")]
#[test]
fn a_writable_proc_drops_process_and_terminal_isolation() {
	assert_exposure_drops_isolation(|spec| allow_scoped_write(spec, "/proc"));
	assert_exposure_drops_isolation(|spec| allow_scoped_write(spec, "/proc/self"));
}

#[cfg(unix)]
#[test]
fn a_writable_dev_drops_process_and_terminal_isolation() {
	assert_exposure_drops_isolation(|spec| allow_scoped_write(spec, "/dev"));
	assert_exposure_drops_isolation(|spec| allow_scoped_write(spec, "/dev/null"));
}

/// Hiding an absent path never puts the host's `/proc` or `/dev` back: below
/// either, the private mount hides it already, and `/` is never replaced by a
/// snapshot.
#[cfg(unix)]
#[test]
fn an_absent_read_deny_keeps_the_private_proc_and_dev() {
	for (denied, hidden) in [
		("/proc/omp-absent-read-deny", true),
		("/dev/omp-absent-read-deny", true),
		("/omp-absent-read-deny", false),
	] {
		let mut spec = SandboxSpec::new(executable());
		spec.deny_read(denied).expect("absent read denial");
		spec.require_process_isolation();
		spec.require_tty_detach();
		if !hidden {
			spec.tolerate_missing(Capability::FsReadDeny);
		}
		let plan = compile(spec);
		assert_eq!(plan.enforced().contains(Capability::FsReadDeny), hidden, "{denied}");
		assert!(plan.enforced().contains(Capability::ProcIsolate), "{denied}");
		assert!(plan.enforced().contains(Capability::TtyDetach), "{denied}");

		let argv = plan.argv();
		let private = mount_pair_index(argv, "--dev", Path::new("/dev"));
		for view in ["/", "/proc", "/dev"].map(Path::new) {
			assert!(!has_pair(&argv[private..], "--tmpfs", view), "{denied}: {view:?} is replaced");
		}
		assert!(
			!argv[private..]
				.windows(3)
				.any(|mount| (mount[0] == "--bind" || mount[0] == "--ro-bind")
					&& mount[1] == mount[2]
					&& ["/proc", "/dev"]
						.iter()
						.any(|view| Path::new(&mount[2]).starts_with(view))),
			"{denied}: a host entry is bound"
		);
	}
}

#[test]
fn scoped_view_binds_loader_reads_and_writable_overrides() {
	let root = tempdir().expect("temporary paths");
	let readable = root.path().join("readable");
	let writable = root.path().join("writable");
	fs::create_dir(&readable).expect("readable directory");
	fs::create_dir(&writable).expect("writable directory");
	let readable = fs::canonicalize(readable).expect("canonical readable directory");
	let writable = fs::canonicalize(writable).expect("canonical writable directory");

	let mut spec = SandboxSpec::new(executable());
	spec.allow_read(&readable).expect("read scope");
	spec.set_write(WriteMode::Scoped);
	spec.allow_write(&writable).expect("write scope");
	spec.set_allow_temp(true);
	let plan = compile(spec);

	assert!(has_pair(plan.argv(), "--tmpfs", Path::new("/")));
	assert!(has_mount(plan.argv(), "--ro-bind", &readable, &readable));
	assert!(has_mount(plan.argv(), "--bind", &writable, &writable));
	let canonical_temp =
		fs::canonicalize(std::env::temp_dir()).expect("canonical temporary directory");
	assert!(has_mount(plan.argv(), "--bind", &canonical_temp, &canonical_temp));
	assert!(has_mount(plan.argv(), "--bind", Path::new("/tmp"), Path::new("/tmp")));
	assert!(!has_pair(plan.argv(), "--tmpfs", Path::new("/tmp")));
	let resolved_program = fs::canonicalize(executable()).expect("resolved executable");
	assert!(has_mount(plan.argv(), "--ro-bind", &resolved_program, &resolved_program,));
	assert!(plan.enforced().contains(Capability::FsReadScope));
	assert!(plan.enforced().contains(Capability::FsWriteScope));
	assert_enforced_subset(&plan);
}

#[test]
fn scoped_read_scaffolding_is_sealed_after_writable_child_binds() {
	let root = tempdir().expect("temporary scopes");
	let readable = root.path().join("source");
	let writable = root.path().join("output");
	fs::create_dir(&readable).expect("source");
	fs::create_dir(&writable).expect("output");
	let readable = fs::canonicalize(readable).expect("canonical source");
	let writable = fs::canonicalize(writable).expect("canonical output");
	for mode in [WriteMode::Deny, WriteMode::Scoped] {
		let mut spec = SandboxSpec::new(executable());
		spec.allow_read(&readable).expect("read scope");
		spec.set_write(mode);
		if mode == WriteMode::Scoped {
			spec.allow_write(&writable).expect("write scope");
		}
		let plan = compile(spec);
		let seal = plan
			.argv()
			.iter()
			.position(|arg| arg == "--remount-ro")
			.expect("sealed root");
		assert_eq!(plan.argv()[seal + 1], "/");
		assert!(mount_index(plan.argv(), "--ro-bind", &readable) < seal);
		if mode == WriteMode::Scoped {
			assert!(mount_index(plan.argv(), "--bind", &writable) < seal);
		}
		assert_eq!(plan.argv()[seal + 2], "--", "seal follows all mount setup");
	}
}

#[test]
fn write_denies_remount_subtrees_read_only_after_writable_bind() {
	let root = tempdir().expect("writable scope");
	let denied = root.path().join("denied");
	fs::create_dir(&denied).expect("denied directory");
	let root = fs::canonicalize(root.path()).expect("canonical root");
	let denied = fs::canonicalize(denied).expect("canonical denied");

	let mut spec = SandboxSpec::new(executable());
	spec.set_write(WriteMode::Scoped);
	spec.allow_write(&root).expect("write scope");
	spec.deny_write(&denied).expect("write denial");
	let plan = compile(spec);
	let writable_index = mount_index(plan.argv(), "--bind", &root);
	let denied_index = mount_index(plan.argv(), "--ro-bind", &denied);
	assert!(writable_index < denied_index, "read-only carve-out must shadow writable bind");
	assert!(plan.enforced().contains(Capability::FsWriteDeny));
}

#[test]
fn denied_ancestor_covers_future_descendants_without_nested_mounts() {
	let root = tempdir().expect("writable scope");
	let root = fs::canonicalize(root.path()).expect("canonical root");
	let denied = root.join("source");
	fs::create_dir(&denied).expect("denied source");
	let future = denied.join(".agents");
	let mut spec = SandboxSpec::new(executable());
	spec.set_write(WriteMode::Scoped);
	spec.allow_write(&root).expect("write scope");
	// Reverse insertion order also proves this does not depend on callers
	// listing a parent before its nested protection.
	spec.deny_write(&future).expect("future protection");
	spec.deny_write(&denied).expect("ancestor protection");
	let plan = compile(spec);
	assert!(has_mount(plan.argv(), "--ro-bind", &denied, &denied));
	assert!(
		!plan
			.argv()
			.windows(3)
			.any(|args| { args[0] == "--ro-bind" && Path::new(&args[2]) == future })
	);
	assert!(!future.exists(), "compilation must not create the denied destination");
	assert!(plan.enforced().contains(Capability::FsWriteDeny));
}

#[test]
fn future_write_denies_bind_an_owned_read_only_synthetic_target() {
	let root = tempdir().expect("writable scope");
	let root = fs::canonicalize(root.path()).expect("canonical root");
	let future = root.join("not-created");

	let mut spec = SandboxSpec::new(executable());
	spec.set_write(WriteMode::Scoped);
	spec.allow_write(&root).expect("write scope");
	spec.deny_write(&future).expect("future write denial");
	let plan = compile(spec);

	assert_eq!(
		mount_source(plan.argv(), "--ro-bind", &future).to_str(),
		Some("@omp-bwrap-directory-mask@"),
	);
	assert!(plan.enforced().contains(Capability::FsWriteDeny));
	assert!(
		!plan
			.caveats()
			.iter()
			.any(|caveat| caveat.capability == Some(Capability::FsWriteDeny))
	);
}

#[test]
fn temporary_and_overlay_write_denies_accept_every_effective_writable_region() {
	let temporary_root = tempdir().expect("temporary write scope");
	let temporary = fs::canonicalize(temporary_root.path())
		.expect("canonical temporary scope")
		.join("future-deny");
	let mut scoped = SandboxSpec::new(executable());
	scoped.set_write(WriteMode::Scoped).set_allow_temp(true);
	scoped
		.deny_write(&temporary)
		.expect("temporary write denial");
	let scoped = compile(scoped);
	assert_eq!(
		mount_source(scoped.argv(), "--ro-bind", &temporary).to_str(),
		Some("@omp-bwrap-directory-mask@"),
	);

	let root = tempdir().expect("overlay paths");
	let writable = root.path().join("writable");
	let outside = root.path().join("outside");
	fs::create_dir(&writable).expect("writable directory");
	fs::create_dir(&outside).expect("outside directory");
	let mut overlay = SandboxSpec::new(executable());
	overlay
		.set_write(WriteMode::Overlay)
		.set_degradation(DegradationPolicy::AllowCaveats);
	overlay.allow_write(&writable).expect("overlay write scope");
	overlay
		.deny_write(&outside)
		.expect("overlay-wide write denial");
	let overlay = compile(overlay);
	assert!(overlay.enforced().contains(Capability::FsWriteDeny));
	assert!(
		!overlay
			.argv()
			.windows(3)
			.any(|window| window[0] == "--ro-bind" && Path::new(&window[2]) == outside),
		"the already-read-only Bubblewrap root needs no redundant carve-out",
	);
}

#[cfg(unix)]
#[test]
fn write_deny_rejects_symlinked_protected_paths() {
	use std::os::unix::fs::symlink;

	let root_dir = tempdir().expect("writable root");
	let root = root_dir
		.path()
		.canonicalize()
		.expect("canonical writable root");
	let target = root.join("target");
	fs::create_dir(&target).expect("target directory");

	let git = root.join(".git");
	symlink(&target, &git).expect("direct symlink");
	let mut direct = SandboxSpec::new(executable());
	direct.set_write(WriteMode::Scoped);
	direct.allow_write(&root).expect("write root");
	direct
		.deny_write(&git)
		.expect("direct symlink write denial");
	let error = Runner::for_backend(Backend::Bubblewrap)
		.compile(&direct)
		.expect_err("direct symlinked carve-out must fail");
	assert!(
		matches!(
			error,
			SandboxError::ProtectedWriteDenySymlink { ref writable_root, ref path, ref symlink }
				if writable_root == &root && path == &git && symlink == &git
		),
		"unexpected error: {error:?}"
	);

	let intermediate = root.join("linked");
	symlink(&target, &intermediate).expect("intermediate symlink");
	let protected = intermediate.join("private").join("secret");
	let mut nested = SandboxSpec::new(executable());
	nested.set_write(WriteMode::Scoped);
	nested.allow_write(&root).expect("write root");
	nested
		.deny_write(&protected)
		.expect("intermediate symlink write denial");
	let error = Runner::for_backend(Backend::Bubblewrap)
		.compile(&nested)
		.expect_err("intermediate symlinked carve-out must fail");
	assert!(matches!(
		error,
		SandboxError::ProtectedWriteDenySymlink { writable_root, path, symlink }
			if writable_root == root && path == protected && symlink == intermediate
	));
}

#[test]
fn existing_read_denies_compile_to_typed_mask_mounts() {
	let root = tempdir().expect("temporary paths");
	let denied_file = root.path().join("secret");
	let denied_directory = root.path().join("private");
	fs::write(&denied_file, "secret").expect("denied file");
	fs::create_dir(&denied_directory).expect("denied directory");
	let denied_file = fs::canonicalize(denied_file).expect("canonical denied file");
	let denied_directory = fs::canonicalize(denied_directory).expect("canonical denied directory");

	let mut spec = SandboxSpec::new(executable());
	spec.deny_read(&denied_file).expect("file deny");
	spec.deny_read(&denied_directory).expect("directory deny");
	let plan = compile(spec);

	let file_source = mount_source(plan.argv(), "--ro-bind", &denied_file);
	let directory_source = mount_source(plan.argv(), "--ro-bind", &denied_directory);
	assert_eq!(file_source.to_str(), Some("@omp-bwrap-file-mask@"));
	assert_eq!(directory_source.to_str(), Some("@omp-bwrap-directory-mask@"));
	assert!(plan.enforced().contains(Capability::FsReadDeny));
	assert_enforced_subset(&plan);
}

#[test]
fn a_future_read_deny_no_snapshot_can_cover_rejects_or_drops_the_guarantee() {
	// Its nearest existing ancestor is `/`, and replacing `/` would hide the whole
	// view, so no directory snapshot can stand in for the mask.
	let future = Path::new("/omp-sandbox-test-no-such-top-level-directory/secret");
	let mut strict = SandboxSpec::new(executable());
	strict.deny_read(future).expect("future deny");
	let error = Runner::for_backend(Backend::Bubblewrap)
		.compile(&strict)
		.expect_err("future target cannot be overmounted");
	assert!(matches!(
		error,
		SandboxError::BackendCapabilities { backend: Backend::Bubblewrap, missing }
			if missing.contains(Capability::FsReadDeny)
	));

	strict.set_degradation(DegradationPolicy::AllowCaveats);
	let plan = compile(strict);
	assert!(!plan.enforced().contains(Capability::FsReadDeny));
	assert!(
		plan
			.caveats()
			.iter()
			.any(|caveat| caveat.capability == Some(Capability::FsReadDeny))
	);
	assert_enforced_subset(&plan);
}

#[test]
fn an_absent_read_deny_is_hidden_by_a_directory_snapshot() {
	let root = tempdir().expect("temporary paths");
	let directory = fs::canonicalize(root.path()).expect("canonical directory");
	fs::write(directory.join("kept"), "kept").expect("kept file");
	fs::write(directory.join("denied-now"), "secret").expect("present denied file");
	let absent = directory.join("not-created");
	let mut spec = SandboxSpec::new(executable());
	spec.deny_read(&absent).expect("future deny");
	spec
		.deny_read(directory.join("denied-now"))
		.expect("present deny");

	let plan = compile(spec);
	assert!(plan.enforced().contains(Capability::FsReadDeny));
	assert_enforced_subset(&plan);
	let argv = plan.argv();
	let snapshot = mount_pair_index(argv, "--tmpfs", &directory);
	assert!(has_mount(argv, "--ro-bind", &directory.join("kept"), &directory.join("kept")));
	assert!(
		!argv.iter().any(|argument| Path::new(argument) == absent),
		"the absent name is never mounted"
	);
	assert!(
		!has_mount(argv, "--ro-bind", &directory.join("denied-now"), &directory.join("denied-now")),
		"a denied name that exists is not re-bound from the host"
	);
	assert_eq!(
		mount_source(argv, "--ro-bind", &directory.join("denied-now")).to_str(),
		Some("@omp-bwrap-file-mask@"),
		"it is masked as before"
	);
	let remount = mount_pair_index(argv, "--remount-ro", &directory);
	assert!(snapshot < remount, "the snapshot is sealed after its masks exist");
	assert!(
		plan
			.caveats()
			.iter()
			.any(|caveat| caveat.capability.is_none() && caveat.message.contains("snapshot")),
		"the snapshot's visibility consequence is reported"
	);
}

#[cfg(unix)]
#[test]
fn a_snapshot_never_binds_a_symlink_target_outside_the_readable_roots() {
	use std::os::unix::fs::symlink;

	let root = tempdir().expect("temporary paths");
	let root = fs::canonicalize(root.path()).expect("canonical root");
	let workspace = root.join("workspace");
	let outside = root.join("outside");
	fs::create_dir_all(workspace.join("a")).expect("workspace directory");
	fs::create_dir(&outside).expect("outside directory");
	fs::write(outside.join("private"), "private").expect("outside file");
	let mut spec = SandboxSpec::new(executable());
	spec.allow_read(&workspace).expect("read scope");
	spec
		.deny_read(workspace.join("a/link/secret"))
		.expect("future deny");
	// The deny path was recorded before `link` existed. A symlink planted there
	// afterwards moves its nearest existing ancestor out of the readable roots.
	symlink(&outside, workspace.join("a/link")).expect("symlink out of the workspace");

	assert_missing(&spec, Capability::FsReadDeny);
	spec.set_degradation(DegradationPolicy::AllowCaveats);
	let plan = compile(spec);
	assert!(
		!plan
			.argv()
			.iter()
			.any(|argument| Path::new(argument).starts_with(&outside)),
		"nothing under the symlink target is mounted into the scoped view"
	);
	assert!(!plan.enforced().contains(Capability::FsReadDeny));
	assert_caveat(&plan, Capability::FsReadDeny);
}

#[cfg(unix)]
#[test]
fn a_writable_root_reached_through_a_symlink_is_not_replaced_by_a_snapshot() {
	let root = tempdir().expect("temporary paths");
	let root = fs::canonicalize(root.path()).expect("canonical root");
	let granted = root.join("out");
	fs::create_dir(&granted).expect("writable root");
	let mut spec = SandboxSpec::new(executable());
	spec.set_write(WriteMode::Scoped);
	spec.allow_write(&granted).expect("write scope");
	spec.deny_read(granted.join("secret")).expect("future deny");
	let resolved = move_behind_a_symlink(&granted);

	// Replacing the root with a sealed snapshot would refuse every new entry in
	// it, so no snapshot can cover the path.
	assert_missing(&spec, Capability::FsReadDeny);
	spec.set_degradation(DegradationPolicy::AllowCaveats);
	let plan = compile(spec);
	assert!(!has_pair(plan.argv(), "--tmpfs", &resolved));
	assert!(!has_pair(plan.argv(), "--remount-ro", &resolved));
	assert_caveat(&plan, Capability::FsReadDeny);
}

#[cfg(unix)]
#[test]
fn a_snapshot_under_a_writable_root_reached_through_a_symlink_keeps_entries_writable() {
	let root = tempdir().expect("temporary paths");
	let root = fs::canonicalize(root.path()).expect("canonical root");
	let granted = root.join("out");
	fs::create_dir_all(granted.join("data")).expect("data directory");
	fs::write(granted.join("data/existing"), "before").expect("existing entry");
	let mut spec = SandboxSpec::new(executable());
	spec.set_write(WriteMode::Scoped);
	spec.allow_write(&granted).expect("write scope");
	spec
		.deny_read(granted.join("data/secret"))
		.expect("future deny");
	let data = move_behind_a_symlink(&granted).join("data");

	let plan = compile(spec);
	let argv = plan.argv();
	assert!(has_pair(argv, "--tmpfs", &data));
	assert!(
		has_mount(argv, "--bind", &data.join("existing"), &data.join("existing")),
		"an entry of the granted root stays writable under the snapshot"
	);
	assert!(!has_mount(argv, "--ro-bind", &data.join("existing"), &data.join("existing")));
}

#[test]
fn an_absent_read_deny_under_a_writable_root_of_a_scoped_view_is_hidden() {
	let root = tempdir().expect("temporary paths");
	let root = fs::canonicalize(root.path()).expect("canonical root");
	let readable = root.join("readable");
	let data = root.join("writable/data");
	fs::create_dir(&readable).expect("readable directory");
	fs::create_dir_all(&data).expect("data directory");
	fs::write(data.join("existing"), "before").expect("existing entry");
	let mut spec = SandboxSpec::new(executable());
	spec.allow_read(&readable).expect("read scope");
	spec.set_write(WriteMode::Scoped);
	spec
		.allow_write(root.join("writable"))
		.expect("write scope");
	// The scoped view binds the writable root as well as the readable ones, so a
	// file created there later is readable unless its name is hidden.
	spec.deny_read(data.join("secret")).expect("future deny");

	let plan = compile(spec);
	let argv = plan.argv();
	assert!(has_pair(argv, "--tmpfs", &data), "the directory is snapshotted");
	assert!(has_mount(argv, "--bind", &data.join("existing"), &data.join("existing")));
	assert!(plan.enforced().contains(Capability::FsReadDeny));
}

#[test]
fn an_absent_read_deny_directly_in_a_writable_root_of_a_scoped_view_is_not_claimed() {
	let root = tempdir().expect("temporary paths");
	let root = fs::canonicalize(root.path()).expect("canonical root");
	let readable = root.join("readable");
	let writable = root.join("writable");
	fs::create_dir(&readable).expect("readable directory");
	fs::create_dir(&writable).expect("writable directory");
	let mut spec = SandboxSpec::new(executable());
	spec.allow_read(&readable).expect("read scope");
	spec.set_write(WriteMode::Scoped);
	spec.allow_write(&writable).expect("write scope");
	spec
		.deny_read(writable.join("secret"))
		.expect("future deny");

	// Its parent is the writable root itself, which no snapshot may replace, and
	// the root is mounted, so the path is reachable: the guarantee is unavailable.
	assert_missing(&spec, Capability::FsReadDeny);
}

#[test]
fn an_absent_read_deny_beside_an_oversized_directory_drops_the_guarantee_not_the_launch() {
	let root = tempdir().expect("temporary paths");
	let directory = fs::canonicalize(root.path()).expect("canonical directory");
	for index in 0..=2048 {
		fs::write(directory.join(format!("entry-{index}")), "x").expect("entry");
	}
	let mut spec = SandboxSpec::new(executable());
	spec
		.deny_read(directory.join("not-created"))
		.expect("future deny");

	assert_missing(&spec, Capability::FsReadDeny);
	spec.set_degradation(DegradationPolicy::AllowCaveats);
	let plan = compile(spec);
	assert!(!plan.enforced().contains(Capability::FsReadDeny));
	assert_caveat(&plan, Capability::FsReadDeny);
}

#[test]
fn existing_read_deny_entries_do_not_count_toward_the_snapshot_cap() {
	let root = tempdir().expect("temporary paths");
	let directory = fs::canonicalize(root.path()).expect("canonical directory");
	for index in 0..2048 {
		fs::write(directory.join(format!("entry-{index}")), "x").expect("entry");
	}
	let masked = directory.join("masked");
	fs::write(&masked, "x").expect("existing denied entry");
	let mut spec = SandboxSpec::new(executable());
	spec.deny_read(masked).expect("existing deny");
	spec
		.deny_read(directory.join("not-created"))
		.expect("future deny");

	assert!(compile(spec).enforced().contains(Capability::FsReadDeny));
}

/// Moves `granted` aside and leaves a symlink to it at the old path, as when a
/// root recorded by its canonical path is later reached through a link. Returns
/// the path the kernel now resolves it to.
#[cfg(unix)]
fn move_behind_a_symlink(granted: &Path) -> PathBuf {
	let resolved = granted.with_file_name("out-resolved");
	fs::rename(granted, &resolved).expect("move the root aside");
	std::os::unix::fs::symlink(&resolved, granted).expect("symlink at the granted path");
	resolved
}

#[test]
fn unsupported_modes_reject_or_narrow_authoritative_enforcement() {
	let mut outbound = SandboxSpec::new(executable());
	outbound.set_network(NetworkMode::Outbound);
	let plan = compile(outbound);
	assert!(plan.enforced().contains(Capability::NetOutbound));
	assert_eq!(
		plan.enforced().contains(Capability::IpcRestrict),
		omp_sandbox::PipeGuard::detect().blocks()
	);
	assert!(!plan.enforced().contains(Capability::NetDisable));
	assert!(plan.argv().iter().any(|argument| argument == "--share-net"));
	assert!(
		plan
			.argv()
			.iter()
			.any(|argument| argument == omp_sandbox::HIDDEN_CHILD_ARG)
	);
	assert_enforced_subset(&plan);

	let mut ephemeral = SandboxSpec::new(executable());
	ephemeral.set_write(WriteMode::Ephemeral);
	assert_missing(&ephemeral, Capability::FsWriteEphemeral);
	ephemeral.set_degradation(DegradationPolicy::AllowCaveats);
	let plan = compile(ephemeral);
	assert!(plan.enforced().contains(Capability::FsWriteDeny));
	assert!(!plan.enforced().contains(Capability::FsWriteEphemeral));
	assert_caveat(&plan, Capability::FsWriteEphemeral);
	assert_enforced_subset(&plan);

	let root = tempdir().expect("temporary paths");
	let writable = root.path().join("writable");
	fs::create_dir(&writable).expect("writable directory");
	let writable = fs::canonicalize(writable).expect("canonical writable directory");
	let mut overlay = SandboxSpec::new(executable());
	overlay.set_write(WriteMode::Overlay);
	overlay.allow_write(&writable).expect("write scope");
	assert_missing(&overlay, Capability::FsWriteEphemeral);
	overlay.set_degradation(DegradationPolicy::AllowCaveats);
	let plan = compile(overlay);
	assert!(plan.enforced().contains(Capability::FsWriteScope));
	assert!(!plan.enforced().contains(Capability::FsWriteEphemeral));
	assert_eq!(plan.filesystem_virtualization(), Some(FilesystemVirtualizationKind::ScopedDeny),);
	assert!(has_mount(plan.argv(), "--bind", &writable, &writable));
	assert_caveat(&plan, Capability::FsWriteEphemeral);
	assert_enforced_subset(&plan);
}

#[test]
fn unsupervised_plans_omit_die_with_parent() {
	let mut spec = SandboxSpec::new(executable());
	spec.set_supervised(false);
	let plan = compile(spec);
	assert!(
		!plan
			.argv()
			.iter()
			.any(|argument| argument == "--die-with-parent")
	);
	assert!(
		plan
			.argv()
			.iter()
			.any(|argument| argument == "--new-session")
	);
}

#[test]
fn no_exec_and_resources_are_never_advertised() {
	let mut spec = SandboxSpec::new(executable());
	spec.set_no_exec(true);
	spec.set_resource_limits(
		ResourceLimits::new(Some(0.5), Some(1024), Some(2)).expect("resource limits"),
	);
	let error = Runner::for_backend(Backend::Bubblewrap)
		.compile(&spec)
		.expect_err("unsupported hard guarantees");
	let SandboxError::BackendCapabilities { backend, missing } = error else {
		panic!("unexpected error: {error:?}");
	};
	assert_eq!(backend, Backend::Bubblewrap);
	for capability in
		[Capability::ProcNoExec, Capability::ResCpu, Capability::ResMemory, Capability::ResPids]
	{
		assert!(missing.contains(capability));
	}

	spec.set_degradation(DegradationPolicy::AllowCaveats);
	let plan = compile(spec);
	for capability in
		[Capability::ProcNoExec, Capability::ResCpu, Capability::ResMemory, Capability::ResPids]
	{
		assert!(!plan.enforced().contains(capability));
		assert!(
			plan
				.caveats()
				.iter()
				.any(|caveat| caveat.capability == Some(capability))
		);
	}
	assert_enforced_subset(&plan);
}

#[cfg(unix)]
#[test]
fn explicit_unix_socket_fails_closed_when_exact_enforcement_is_unavailable() {
	use std::os::unix::net::UnixListener;

	let root = tempdir().expect("temporary paths");
	let socket = root.path().join("service.sock");
	let _listener = UnixListener::bind(&socket).expect("Unix listener");
	let mut spec = SandboxSpec::new(executable());
	spec.allow_read(executable()).expect("scoped executable");
	spec.set_network(NetworkMode::Outbound);
	spec.allow_unix_socket(&socket).expect("socket grant");
	let error = Runner::for_backend(Backend::Bubblewrap)
		.compile(&spec)
		.expect_err("exact Unix-socket grant must fail closed");
	assert!(matches!(error, SandboxError::EnforcementUnavailable {
		backend:   Backend::Bubblewrap,
		authority: "Unix-domain socket path grants",
	}));
}

#[cfg(target_os = "linux")]
#[test]
fn wrapper_prefix_executes_and_filters_environment_names() {
	use std::process::Command;

	if !omp_sandbox::backend_status(Backend::Bubblewrap).is_available() {
		return;
	}
	let mut spec = SandboxSpec::new("");
	spec.deny_env("*TOKEN*").expect("deny environment glob");
	spec
		.set_network(NetworkMode::Outbound)
		.set_degradation(DegradationPolicy::AllowCaveats);
	let wrapper = Runner::for_backend(Backend::Bubblewrap)
		.wrap_template(&spec)
		.expect("compile wrapper");
	assert!(wrapper.env_allowed("PATH"));
	assert!(!wrapper.env_allowed("API_TOKEN"));
	assert_eq!(wrapper.prefix_args().last().and_then(|arg| arg.to_str()), Some("--"));
	let output = Command::new(wrapper.launcher().expect("kernel launcher"))
		.args(wrapper.prefix_args())
		.arg("/bin/echo")
		.arg("wrapped")
		.output()
		.expect("run wrapped echo");
	assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
	assert_eq!(output.stdout, b"wrapped\n");
}

#[cfg(target_os = "linux")]
#[test]
fn prepared_future_write_deny_uses_an_owned_directory_mask() {
	use std::os::unix::fs::PermissionsExt as _;

	if !omp_sandbox::backend_status(Backend::Bubblewrap).is_available() {
		return;
	}
	let root = tempdir().expect("writable scope");
	let future = root.path().join("not-created");
	let mut spec = SandboxSpec::new(executable());
	spec.set_write(WriteMode::Scoped);
	spec.allow_write(root.path()).expect("write scope");
	spec.deny_write(&future).expect("future write denial");
	let runner = Runner::for_backend(Backend::Bubblewrap);
	let plan = runner.compile(&spec).expect("Bubblewrap plan");
	let prepared = runner.prepare(plan, &spec).expect("prepared mask");
	let source = mount_source(prepared.args(), "--ro-bind", &future).to_path_buf();
	assert!(source.is_dir());
	assert_eq!(
		fs::metadata(&source)
			.expect("directory mask")
			.permissions()
			.mode()
			& 0o777,
		0o700,
	);
	drop(prepared);
	assert!(!source.exists());
}

#[cfg(target_os = "linux")]
#[test]
fn prepared_masks_are_private_owned_and_removed_on_drop() {
	use std::os::unix::fs::PermissionsExt as _;

	if !omp_sandbox::backend_status(Backend::Bubblewrap).is_available() {
		return;
	}
	let root = tempdir().expect("temporary paths");
	let denied_file = root.path().join("secret");
	let denied_directory = root.path().join("private");
	fs::write(&denied_file, "secret").expect("denied file");
	fs::create_dir(&denied_directory).expect("denied directory");
	let mut spec = SandboxSpec::new(executable());
	spec.arg("@omp-bwrap-file-mask@");
	spec.deny_read(&denied_file).expect("file deny");
	spec.deny_read(&denied_directory).expect("directory deny");
	let runner = Runner::for_backend(Backend::Bubblewrap);
	let plan = runner.compile(&spec).expect("Bubblewrap plan");
	let prepared = runner.prepare(plan, &spec).expect("prepared masks");
	let file_mask = mount_source(prepared.args(), "--ro-bind", &denied_file).to_path_buf();
	let directory_mask = mount_source(prepared.args(), "--ro-bind", &denied_directory).to_path_buf();
	assert_eq!(
		prepared
			.args()
			.last()
			.and_then(|argument| argument.to_str()),
		Some("@omp-bwrap-file-mask@"),
	);
	assert_eq!(
		fs::metadata(&file_mask)
			.expect("file mask")
			.permissions()
			.mode()
			& 0o777,
		0o600
	);
	assert_eq!(
		fs::metadata(&directory_mask)
			.expect("directory mask")
			.permissions()
			.mode()
			& 0o777,
		0o700,
	);
	drop(prepared);
	assert!(!file_mask.exists());
	assert!(!directory_mask.exists());
}

#[cfg(target_os = "linux")]
#[test]
fn live_bubblewrap_confines_reads_and_writes_and_preserves_inherited_descriptors() {
	use std::{
		os::{
			fd::AsRawFd as _,
			unix::{net::UnixStream, process::CommandExt as _},
		},
		process::Stdio,
	};

	if !live_bubblewrap_available() {
		return;
	}
	let root = tempdir().expect("temporary paths");
	let readable = root.path().join("readable");
	let denied = root.path().join("denied");
	let writable_directory = root.path().join("writable");
	let writable = writable_directory.join("created");
	let future_denied = writable_directory.join("blocked");
	let outside = root.path().join("outside");
	fs::write(&readable, "readable").expect("readable file");
	fs::write(&denied, "denied-secret").expect("denied file");
	fs::create_dir(&writable_directory).expect("writable directory");

	let script = r#"
import os, sys
readable, denied, writable, future_denied, outside = sys.argv[1:]
assert open(readable).read() == "readable"
try:
    denied_value = open(denied).read()
except OSError:
    denied_value = ""
assert denied_value != "denied-secret"
with open(writable, "w") as stream:
    stream.write("persisted")
try:
    with open(future_denied, "w") as stream:
        stream.write("blocked")
except OSError:
    pass
else:
    raise AssertionError("future write-deny creation succeeded")
try:
    with open(outside, "w") as stream:
        stream.write("escaped")
except OSError:
    pass
else:
    raise AssertionError("outside write succeeded")
# Descriptors the parent placed before launch must survive the seccomp helper.
os.fstat(63)
os.fstat(4)
print("ok")
"#;
	let mut spec = SandboxSpec::new("python3");
	spec
		.arg("-c")
		.arg(script)
		.arg(&readable)
		.arg(&denied)
		.arg(&writable)
		.arg(&future_denied)
		.arg(&outside);
	spec.set_write(WriteMode::Scoped);
	spec.allow_write(&writable_directory).expect("write scope");
	spec.deny_write(&future_denied).expect("future write deny");
	spec.deny_read(&denied).expect("read deny");

	let runner = Runner::for_backend(Backend::Bubblewrap);
	let plan = runner.compile(&spec).expect("Bubblewrap plan");
	let prepared = runner.prepare(plan, &spec).expect("prepared Bubblewrap");
	let (inherited_child, _inherited_parent) =
		UnixStream::pair().expect("inherited descriptor pair");
	let inherited_fd = inherited_child.as_raw_fd();
	let mut command = prepared.command().expect("prepared command");
	command.stdout(Stdio::piped()).stderr(Stdio::piped());
	// SAFETY: the closure performs only async-signal-safe dup2 and error lookup
	// between fork and exec; the source descriptor remains owned until output().
	unsafe {
		command.pre_exec(move || {
			// The pair may already own number 4, and duplicating a descriptor
			// onto itself keeps its close-on-exec flag, so clear it.
			if libc::dup2(inherited_fd, 63) == -1
				|| libc::dup2(inherited_fd, 4) == -1
				|| libc::fcntl(4, libc::F_SETFD, 0) == -1
			{
				return Err(std::io::Error::last_os_error());
			}
			Ok(())
		});
	}
	let output = command.output().expect("launch Bubblewrap probe");
	assert!(
		output.status.success(),
		"sandbox probe failed: {}",
		String::from_utf8_lossy(&output.stderr),
	);
	assert_eq!(output.stdout, b"ok\n");
	assert_eq!(fs::read_to_string(&writable).expect("persistent write"), "persisted");
	assert!(!outside.exists());
	assert_eq!(fs::read_to_string(&denied).expect("host denied file"), "denied-secret");
}

/// Live tests need a working Bubblewrap. They skip where it is absent, except
/// in a run that sets `OMP_REQUIRE_LIVE_BUBBLEWRAP`, where its absence fails
/// the test so that a green run proves the live path ran.
#[cfg(target_os = "linux")]
fn live_bubblewrap_available() -> bool {
	if omp_sandbox::backend_status(Backend::Bubblewrap).is_available() {
		return true;
	}
	assert!(
		std::env::var_os("OMP_REQUIRE_LIVE_BUBBLEWRAP").is_none(),
		"OMP_REQUIRE_LIVE_BUBBLEWRAP is set but Bubblewrap is unavailable"
	);
	false
}

/// A Bubblewrap that cannot refuse user namespaces gets the mounts in view,
/// which hold as well, and says so. One that can do neither starts nothing.
#[cfg(target_os = "linux")]
#[test]
fn live_bubblewrap_older_launchers_hold_the_directories_or_refuse() {
	use std::os::unix::fs::PermissionsExt as _;

	const CASE: &str = "OMP_TEST_PIN_CASE";
	const NAME: &str = "live_bubblewrap_older_launchers_hold_the_directories_or_refuse";

	if !live_bubblewrap_available() {
		return;
	}
	let tree = tempdir().expect("tree");
	let root = fs::canonicalize(tree.path()).expect("canonical tree");
	let Some(case) = std::env::var_os(CASE) else {
		// The launcher is chosen once per process, so each case gets its own.
		for (case, unknown) in [("visible", "--disable-userns"), ("none", "--*-userns|--bind-try")] {
			let launcher = root.join(case);
			let script = format!(
				"#!/bin/sh\nfor word; do case $word in {unknown}) echo \"bwrap: Unknown option \
				 $word\" >&2; exit 1;; --) break;; esac; done\nexec bwrap \"$@\"\n"
			);
			fs::write(&launcher, script).expect("launcher");
			fs::set_permissions(&launcher, fs::Permissions::from_mode(0o755)).expect("mode");
			let output = std::process::Command::new(std::env::current_exe().expect("test binary"))
				.args([NAME, "--exact", "--nocapture"])
				.env(CASE, case)
				.env("OMP_SANDBOX_BWRAP", &launcher)
				.output()
				.expect("the case runs");
			let text = String::from_utf8_lossy(&output.stdout);
			assert!(
				output.status.success() && text.contains("1 passed"),
				"{case}: {text}{}",
				String::from_utf8_lossy(&output.stderr)
			);
		}
		return;
	};

	let denied = root.join("above/key");
	fs::create_dir(root.join("above")).expect("directory");
	fs::write(&denied, "secret").expect("file");
	let mut spec = SandboxSpec::new("/bin/sh");
	spec.set_write(WriteMode::Scoped);
	spec.allow_write(&root).expect("writable");
	spec.deny_read(&denied).expect("denied");
	spec.set_dir(&root);
	spec
		.arg("-c")
		.arg("mv above moved && echo MOVED; cat above/key; echo done");
	let runner = Runner::for_backend(Backend::Bubblewrap);
	let plan = runner.compile(&spec);
	if case == "none" {
		assert!(matches!(plan, Err(SandboxError::EnforcementUnavailable { .. })), "{plan:?}");
		// Without a directory to hold, the same launcher still serves.
		let mut flat = SandboxSpec::new("/bin/true");
		flat.set_write(WriteMode::Scoped);
		flat.allow_write(&root).expect("writable");
		runner.compile(&flat).expect("a plan without pins");
		return;
	}
	let plan = plan.expect("a plan with visible pins");
	assert!(plan.namespace_bars().is_empty());
	assert!(
		plan
			.caveats()
			.iter()
			.any(|caveat| caveat.message.contains("are mounts of their own")),
		"{:?}",
		plan.caveats()
	);
	let prepared = runner.prepare(plan, &spec).expect("prepared Bubblewrap");
	let output = prepared
		.command()
		.expect("command")
		.output()
		.expect("launch");
	let text = String::from_utf8_lossy(&output.stdout);
	assert!(text.contains("done") && !text.contains("MOVED") && !text.contains("secret"), "{text}");
	assert!(denied.exists());
}

/// Runs `script` under Bubblewrap with `args`; returns its stdout.
#[cfg(target_os = "linux")]
fn run_live_python(mut spec: SandboxSpec, script: &str, args: &[&Path]) -> String {
	spec.arg("-c").arg(script);
	for argument in args {
		spec.arg(argument);
	}
	let runner = Runner::for_backend(Backend::Bubblewrap);
	let plan = runner.compile(&spec).expect("Bubblewrap plan");
	let prepared = runner.prepare(plan, &spec).expect("prepared Bubblewrap");
	let output = prepared
		.command()
		.expect("prepared command")
		.output()
		.expect("launch Bubblewrap probe");
	assert!(
		output.status.success(),
		"sandbox probe failed: {}",
		String::from_utf8_lossy(&output.stderr),
	);
	String::from_utf8(output.stdout).expect("probe output")
}

/// An absent read-deny path stays absent, the directory around it is a
/// read-only snapshot, and a writable root nested inside it survives.
#[cfg(target_os = "linux")]
#[test]
fn live_bubblewrap_hides_an_absent_read_deny_path_and_writes_nothing_to_the_host() {
	if !live_bubblewrap_available() {
		return;
	}
	let root = tempdir().expect("temporary paths");
	let directory = fs::canonicalize(root.path()).expect("canonical directory");
	let nested = directory.join("dir").join("w");
	fs::create_dir_all(&nested).expect("nested writable root");
	fs::write(directory.join("present"), "visible").expect("present file");
	let absent = directory.join("secret");

	let script = r#"
import os, sys
directory, nested = sys.argv[1:]
assert open(directory + "/present").read() == "visible"
assert sorted(os.listdir(directory)) == ["dir", "present"], os.listdir(directory)
assert not os.path.exists(directory + "/secret")
for name in ("secret", "other"):
    try:
        open(directory + "/" + name, "w").write("x")
    except OSError:
        pass
    else:
        raise AssertionError("created " + name + " beside the snapshot")
open(nested + "/made", "w").write("kept")
print("ok")
"#;
	let mut spec = SandboxSpec::new("python3");
	spec.set_write(WriteMode::Scoped);
	spec.allow_write(&nested).expect("nested write scope");
	spec.deny_read(&absent).expect("absent read deny");
	assert_eq!(run_live_python(spec, script, &[&directory, &nested]), "ok\n");

	assert!(!absent.exists(), "nothing created the denied name on the host");
	assert!(!directory.join("other").exists());
	assert_eq!(fs::read_to_string(nested.join("made")).expect("nested write"), "kept");
	let mut names: Vec<_> = fs::read_dir(&directory)
		.expect("host directory")
		.map(|entry| entry.expect("entry").file_name())
		.collect();
	names.sort();
	assert_eq!(names, ["dir", "present"], "the host directory holds only what it held");
}

/// A command starts although the directory of the omp binary is denied, and
/// still cannot list that directory.
#[cfg(target_os = "linux")]
#[test]
fn live_bubblewrap_starts_the_helper_from_a_denied_directory() {
	if !live_bubblewrap_available() {
		return;
	}
	let helper = std::env::current_exe().expect("helper image");
	let helper = fs::canonicalize(helper).expect("canonical helper image");
	let directory = helper.parent().expect("helper directory");
	let script = r#"
import os, sys
directory, helper = sys.argv[1:]
assert not os.path.exists(helper), "the denied image is visible"
try:
    assert os.listdir(directory) == [], "the denied directory is visible"
except PermissionError:
    pass
try:
    open("/dev/omp-sandbox-helper", "r+b")
except OSError:
    pass
else:
    raise AssertionError("the helper image is writable")
print("ok")
"#;
	for network in [NetworkMode::Disabled, NetworkMode::Outbound, NetworkMode::Enabled] {
		let mut spec = SandboxSpec::new("python3");
		spec.set_network(network);
		spec.tolerate_missing(Capability::IpcRestrict);
		spec.deny_read(directory).expect("read denial");
		assert_eq!(run_live_python(spec, script, &[directory, &helper]), "ok\n", "{network}");
	}
}

/// Absent read-deny paths below `/proc` and `/dev` leave both mounts private:
/// no host process is visible, and the device nodes are the sandbox's own.
#[cfg(target_os = "linux")]
#[test]
fn live_bubblewrap_absent_read_denies_keep_proc_and_dev_private() {
	use std::process::{Command, Stdio};

	if !live_bubblewrap_available() {
		return;
	}
	// A host process to look for. It ends when its input closes, so a failed
	// assertion leaves none behind.
	let marker = format!("omp-host-marker-{}", std::process::id());
	let mut host = Command::new("python3")
		.args(["-c", "import sys; sys.stdin.read()", &marker])
		.stdin(Stdio::piped())
		.spawn()
		.expect("host process");
	// Reversed: the sandbox's own command lines must not hold the marker.
	let reversed: String = marker.chars().rev().collect();

	let script = r#"
import os, sys
marker = sys.argv[1][::-1].encode()
assert os.readlink("/proc/self") == str(os.getpid()), "/proc is of another namespace"
for name in filter(str.isdigit, os.listdir("/proc")):
    try:
        command = open("/proc/" + name + "/cmdline", "rb").read()
    except OSError:
        continue
    assert marker not in command, "host process visible as " + name
assert set(os.listdir("/dev/pts")) <= {"ptmx"}, os.listdir("/dev/pts")
assert os.stat("/dev/console").st_rdev == os.stat("/dev/null").st_rdev
with open("/dev/null", "w") as stream:
    stream.write("x")
for path in ("/proc/omp-absent-read-deny", "/dev/omp-absent-read-deny"):
    assert not os.path.exists(path), path
assert os.listdir("/usr"), "other root entries stay readable"
print("ok")
"#;
	let mut spec = SandboxSpec::new("python3");
	spec
		.deny_read("/proc/omp-absent-read-deny")
		.expect("absent process entry");
	spec
		.deny_read("/dev/omp-absent-read-deny")
		.expect("absent device");
	spec.require_process_isolation();
	spec.require_tty_detach();
	assert_eq!(
		run_live_python(spec, script, &[Path::new(&reversed)]),
		"ok
"
	);

	drop(host.stdin.take());
	host.wait().expect("reap host process");
}

/// A denied name that exists when the sandbox starts is still unreadable under
/// the snapshot, and the host file is untouched.
#[cfg(target_os = "linux")]
#[test]
fn live_bubblewrap_keeps_a_present_denied_name_unreadable_under_the_snapshot() {
	if !live_bubblewrap_available() {
		return;
	}
	let root = tempdir().expect("temporary paths");
	let directory = fs::canonicalize(root.path()).expect("canonical directory");
	fs::write(directory.join("present"), "visible").expect("present file");
	fs::write(directory.join("secret"), "denied-secret").expect("denied file");

	let script = r#"
import os, sys
directory, = sys.argv[1:]
assert open(directory + "/present").read() == "visible"
try:
    value = open(directory + "/secret").read()
except OSError:
    value = ""
assert value != "denied-secret", "the denied file was readable"
assert not os.path.exists(directory + "/absent")
print("ok")
"#;
	let mut spec = SandboxSpec::new("python3");
	spec
		.deny_read(directory.join("secret"))
		.expect("present read deny");
	spec
		.deny_read(directory.join("absent"))
		.expect("absent read deny");
	assert_eq!(run_live_python(spec, script, &[&directory]), "ok\n");
	assert_eq!(
		fs::read_to_string(directory.join("secret")).expect("host denied file"),
		"denied-secret"
	);
	assert!(!directory.join("absent").exists());
}

/// A snapshot inside a writable root keeps the existing entries writable, hides
/// the denied name, and leaves the rest of the writable root alone.
#[cfg(target_os = "linux")]
#[test]
fn live_bubblewrap_snapshot_inside_a_writable_root_keeps_existing_entries_writable() {
	if !live_bubblewrap_available() {
		return;
	}
	let root = tempdir().expect("temporary paths");
	let writable = fs::canonicalize(root.path()).expect("canonical directory");
	let data = writable.join("data");
	fs::create_dir(&data).expect("data directory");
	fs::write(data.join("existing"), "before").expect("existing entry");

	let script = r#"
import os, sys
root, = sys.argv[1:]
data = root + "/data"
open(data + "/existing", "w").write("after")
open(root + "/sibling", "w").write("made")
for name in ("secret", "new"):
    try:
        open(data + "/" + name, "w").write("x")
    except OSError:
        pass
    else:
        raise AssertionError("created " + name + " in the snapshot")
assert not os.path.exists(data + "/secret")
print("ok")
"#;
	let mut spec = SandboxSpec::new("python3");
	spec.set_write(WriteMode::Scoped);
	spec.allow_write(&writable).expect("write scope");
	spec
		.deny_read(data.join("secret"))
		.expect("absent read deny");
	assert_eq!(run_live_python(spec, script, &[&writable]), "ok\n");
	assert_eq!(fs::read_to_string(data.join("existing")).expect("existing entry"), "after");
	assert_eq!(fs::read_to_string(writable.join("sibling")).expect("sibling"), "made");
	assert!(!data.join("secret").exists());
	assert!(!data.join("new").exists());
}

/// The strict no-network filter keeps a connected `send` working and still
/// denies a `sendto` that names a destination. glibc's `send` is
/// `sendto(fd, buf, len, flags, NULL, 0)`; asyncio wakes its loop from a worker
/// thread with exactly that call on a socketpair.
#[cfg(target_os = "linux")]
#[test]
fn live_bubblewrap_strict_network_allows_a_connected_send_and_denies_an_addressed_sendto() {
	if !live_bubblewrap_available() {
		return;
	}
	let script = r#"
import ctypes, errno, socket
a, b = socket.socketpair()
a.send(b"\0")
assert b.recv(1) == b"\0", "the connected send was not delivered"
try:
    a.sendto(b"x", "/tmp/omp-no-such-peer")
except PermissionError as error:
    assert error.errno == errno.EPERM, error
else:
    raise AssertionError("an addressed sendto was not denied")
libc = ctypes.CDLL(None, use_errno=True)
sent = libc.sendto(a.fileno(), b"x", 1, 0, None, 16)
assert sent == -1 and ctypes.get_errno() == errno.EPERM, (sent, ctypes.get_errno())
print("ok")
"#;
	let mut spec = SandboxSpec::new("python3");
	spec.set_network(NetworkMode::Disabled);
	assert_eq!(run_live_python(spec, script, &[]), "ok\n");
}

/// Tries to reach each named host socket in every way a Unix socket can, and
/// prints whether each kind of datagram socket could be created. `sendmsg`
/// hides the name from the filter, and a type wider than 32 bits checks that
/// the filter reads as much of it as the kernel does.
#[cfg(target_os = "linux")]
const REACH_HOST_SOCKETS: &str = r#"
import ctypes, errno, socket, sys
socketpair_number, abstract, *directories = sys.argv[1:]
UNIX, STREAM, DGRAM = socket.AF_UNIX, socket.SOCK_STREAM, socket.SOCK_DGRAM
RAW, SEQPACKET = socket.SOCK_RAW, socket.SOCK_SEQPACKET
libc = ctypes.CDLL(None, use_errno=True)
long = ctypes.c_long

def wide_pair():
    pair = (ctypes.c_int * 2)()
    wide = long(1 << 32 | DGRAM)
    if libc.syscall(long(int(socketpair_number)), long(UNIX), wide, long(0), pair) == -1:
        raise OSError(ctypes.get_errno(), "socketpair")
    return [socket.socket(UNIX, DGRAM, 0, end) for end in pair]

def orphan(kind):
    ends = socket.socketpair(UNIX, kind)
    ends[1].close()
    return ends

datagrams = {
    "socket-datagram": lambda: [socket.socket(UNIX, DGRAM)],
    "socket-raw": lambda: [socket.socket(UNIX, RAW)],
    "pair-datagram": lambda: socket.socketpair(UNIX, DGRAM),
    "pair-raw": lambda: socket.socketpair(UNIX, RAW),
    "pair-wide": wide_pair,
}
connections = {
    "socket-stream": lambda: [socket.socket(UNIX, STREAM)],
    "socket-seqpacket": lambda: [socket.socket(UNIX, SEQPACKET)],
    "pair-stream": lambda: socket.socketpair(UNIX, STREAM),
    "pair-seqpacket": lambda: socket.socketpair(UNIX, SEQPACKET),
    "orphan-stream": lambda: orphan(STREAM),
    "orphan-seqpacket": lambda: orphan(SEQPACKET),
}

def connect(end, label, name):
    end.connect(name)
    end.send(label)

methods = {
    "sendto": lambda end, label, name: end.sendto(label, name),
    "sendmsg": lambda end, label, name: end.sendmsg([label], [], 0, name),
    "connect": connect,
}
places = {"abstract": "\0" + abstract}
places.update((f"directory{index}", path) for index, path in enumerate(directories))
for kind, create in {**datagrams, **connections}.items():
    for place, base in places.items():
        for method, reach in methods.items():
            for listener in ("/datagram", "/stream"):
                try:
                    ends = create()
                    reach(ends[0], f"{place} {kind} {method}".encode(), base + listener)
                except OSError:
                    pass
for kind in (STREAM, SEQPACKET):
    one, other = socket.socketpair(UNIX, kind | socket.SOCK_NONBLOCK)
    one.sendmsg([b"private"])
    assert other.recv(16) == b"private", kind
for kind, create in datagrams.items():
    try:
        create()
        print(kind, "created")
    except OSError as error:
        print(kind, errno.errorcode[error.errno])
"#;

/// A datagram and a stream listener of the test for each base address. Each
/// message arrives on the channel.
#[cfg(target_os = "linux")]
struct HostListeners {
	addresses: Vec<[std::os::unix::net::SocketAddr; 2]>,
	messages:  std::sync::mpsc::Receiver<String>,
}

#[cfg(target_os = "linux")]
impl HostListeners {
	const END: &str = "end";

	fn start(abstract_name: &str, directories: &[&Path]) -> Self {
		use std::{
			io::Read as _,
			os::{
				linux::net::SocketAddrExt as _,
				unix::net::{SocketAddr, UnixDatagram, UnixListener},
			},
			thread,
		};

		let kinds = ["datagram", "stream"];
		let in_namespace = kinds.map(|kind| {
			SocketAddr::from_abstract_name(format!("{abstract_name}/{kind}")).expect("abstract name")
		});
		let addresses: Vec<_> = std::iter::once(in_namespace)
			.chain(directories.iter().map(|directory| {
				kinds.map(|kind| SocketAddr::from_pathname(directory.join(kind)).expect("socket path"))
			}))
			.collect();
		let (sender, messages) = std::sync::mpsc::channel();
		for [datagram, stream] in &addresses {
			let datagram = UnixDatagram::bind_addr(datagram).expect("datagram listener");
			let stream = UnixListener::bind_addr(stream).expect("stream listener");
			let datagrams = sender.clone();
			thread::spawn(move || {
				let mut message = [0; 128];
				loop {
					let length = datagram.recv(&mut message).expect("datagram");
					let text = String::from_utf8_lossy(&message[..length]).into_owned();
					if datagrams.send(text).is_err() {
						return;
					}
				}
			});
			let connections = sender.clone();
			thread::spawn(move || {
				for connection in stream.incoming() {
					let mut text = String::new();
					let mut connection = connection.expect("connection");
					connection.read_to_string(&mut text).expect("message");
					if connections.send(text).is_err() {
						return;
					}
				}
			});
		}
		Self { addresses, messages }
	}

	/// What arrived since the last call. Every listener answers in order, so its
	/// own `END` shows that nothing is still on the way.
	fn received(&self) -> std::collections::BTreeSet<String> {
		use std::{
			io::Write as _,
			os::unix::net::{UnixDatagram, UnixStream},
			time::Duration,
		};

		for [datagram, stream] in &self.addresses {
			UnixDatagram::unbound()
				.and_then(|socket| socket.send_to_addr(Self::END.as_bytes(), datagram))
				.expect("end of datagrams");
			UnixStream::connect_addr(stream)
				.and_then(|mut socket| socket.write_all(Self::END.as_bytes()))
				.expect("end of connections");
		}
		let mut open = self.addresses.len() * 2;
		let mut received = std::collections::BTreeSet::new();
		while open > 0 {
			let message = self
				.messages
				.recv_timeout(Duration::from_secs(30))
				.expect("every listener answers");
			if message == Self::END {
				open -= 1;
			} else {
				received.insert(message);
			}
		}
		received
	}
}

/// A command without network, or with an outbound one, reaches no Unix socket
/// of the host: not in a directory it may write, not in one it may only read,
/// and no abstract one, although the outbound launch here shares the host's
/// network namespace. The same script without the sandbox reaches all of them.
#[cfg(target_os = "linux")]
#[test]
fn live_bubblewrap_reaches_no_host_unix_socket() {
	if !live_bubblewrap_available() {
		return;
	}
	let writable = tempdir().expect("writable directory");
	let read_only = tempdir().expect("read-only directory");
	let directories = [writable.path(), read_only.path()];
	let abstract_name = format!("omp-sandbox-test{}", writable.path().display());
	let listeners = HostListeners::start(&abstract_name, &directories);
	let socketpair_number = libc::SYS_socketpair.to_string();
	let arguments =
		[Path::new(&socketpair_number), Path::new(&abstract_name), directories[0], directories[1]];

	let datagram_kinds = ["socket-datagram", "socket-raw", "pair-datagram", "pair-raw", "pair-wide"];
	let creations = |outcome: &str| {
		datagram_kinds
			.map(|kind| format!("{kind} {outcome}\n"))
			.concat()
	};
	let control = std::process::Command::new("python3")
		.arg("-c")
		.arg(REACH_HOST_SOCKETS)
		.args(arguments)
		.output()
		.expect("start the control");
	assert!(control.status.success(), "control: {}", String::from_utf8_lossy(&control.stderr));
	assert_eq!(String::from_utf8_lossy(&control.stdout), creations("created"));
	let mut reachable = std::collections::BTreeSet::new();
	for place in ["abstract", "directory0", "directory1"] {
		reachable.insert(format!("{place} socket-stream connect"));
		for kind in datagram_kinds {
			for method in ["sendto", "sendmsg", "connect"] {
				reachable.insert(format!("{place} {kind} {method}"));
			}
		}
	}
	assert_eq!(listeners.received(), reachable, "without the sandbox");

	for network in [NetworkMode::Disabled, NetworkMode::Outbound] {
		let mut spec = SandboxSpec::new("python3");
		spec.set_network(network).set_write(WriteMode::Scoped);
		spec.allow_write(writable.path()).expect("write scope");
		let plan = Runner::for_backend(Backend::Bubblewrap)
			.compile(&spec)
			.expect("Bubblewrap plan");
		assert_eq!(
			plan.enforced().contains(Capability::IpcRestrict),
			omp_sandbox::PipeGuard::detect().blocks(),
			"network {network}"
		);
		let created = run_live_python(spec, REACH_HOST_SOCKETS, &arguments);
		assert_eq!(listeners.received(), std::collections::BTreeSet::new(), "network {network}");
		assert_eq!(created, creations("EPERM"), "network {network}");
	}
}

/// A prepared sandbox starts many commands. One that may write the temporary
/// directory must not plant content that the next one sees at a denied path.
#[cfg(target_os = "linux")]
#[test]
fn live_bubblewrap_masks_stay_empty_across_launches_of_one_prepared_sandbox() {
	if !live_bubblewrap_available() {
		return;
	}
	let root = tempdir().expect("temporary paths");
	let denied_file = root.path().join("secret");
	let denied_directory = root.path().join("private");
	fs::write(&denied_file, "secret").expect("denied file");
	fs::create_dir(&denied_directory).expect("denied directory");
	fs::write(denied_directory.join("inner"), "secret").expect("file in denied directory");
	let script = r#"
import os, sys
temporary, denied_file, denied_directory = sys.argv[1:]
def write(path):
    with open(path, "w") as out:
        out.write("planted")
write(temporary + "/allowed")
# A write may land in the private /dev/shm; the host masks decide the test.
for path in (os.environ["FILE_MASK"], os.environ["DIRECTORY_MASK"] + "/planted"):
    try:
        write(path)
    except OSError:
        pass
assert open(denied_file).read() == "", "content at the denied file"
assert os.listdir(denied_directory) == [], "content in the denied directory"
print("ok")
"#;
	let mut spec = SandboxSpec::new("python3");
	spec.set_write(WriteMode::Scoped).set_allow_temp(true);
	spec.deny_read(&denied_file).expect("file deny");
	spec.deny_read(&denied_directory).expect("directory deny");
	spec.arg("-c").arg(script);
	for path in [root.path(), &denied_file, &denied_directory] {
		spec.arg(path);
	}
	let runner = Runner::for_backend(Backend::Bubblewrap);
	let plan = runner.compile(&spec).expect("Bubblewrap plan");
	let prepared = runner.prepare(plan, &spec).expect("prepared Bubblewrap");
	let file_mask = mount_source(prepared.args(), "--ro-bind", &denied_file).to_path_buf();
	let directory_mask = mount_source(prepared.args(), "--ro-bind", &denied_directory).to_path_buf();
	for launch in ["first", "second"] {
		let output = prepared
			.command()
			.expect("prepared command")
			.env("FILE_MASK", &file_mask)
			.env("DIRECTORY_MASK", &directory_mask)
			.output()
			.expect("launch Bubblewrap probe");
		assert!(
			output.status.success(),
			"{launch} launch: {}",
			String::from_utf8_lossy(&output.stderr)
		);
		assert_eq!(output.stdout, b"ok\n", "{launch} launch");
		assert_eq!(fs::read(&file_mask).expect("file mask"), b"", "{launch} launch");
		let planted = fs::read_dir(&directory_mask)
			.expect("directory mask")
			.count();
		assert_eq!(planted, 0, "{launch} launch");
	}
}

/// An unfiltered kernel answers an x32 `getpid` with the process id, or with
/// `ENOSYS` when it is built without x32, so `EPERM` can only be the filter.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
fn live_bubblewrap_refuses_x32_system_calls() {
	if !live_bubblewrap_available() {
		return;
	}
	let script = r#"
import ctypes, errno, os
libc = ctypes.CDLL(None, use_errno=True)
libc.syscall.restype = ctypes.c_long
assert libc.syscall(ctypes.c_long(39)) == os.getpid(), "the native call works"
result = libc.syscall(ctypes.c_long(0x40000000 | 39))
assert result == -1 and ctypes.get_errno() == errno.EPERM, (result, ctypes.get_errno())
print("ok")
"#;
	for network in [NetworkMode::Disabled, NetworkMode::Outbound, NetworkMode::Enabled] {
		let mut spec = SandboxSpec::new("python3");
		spec.set_network(network);
		spec.set_degradation(DegradationPolicy::AllowCaveats);
		assert_eq!(run_live_python(spec, script, &[]), "ok\n", "network {network}");
	}
}

fn compile(spec: SandboxSpec) -> omp_sandbox::Plan {
	Runner::for_backend(Backend::Bubblewrap)
		.compile(&spec)
		.expect("Bubblewrap plan")
}

fn assert_missing(spec: &SandboxSpec, capability: Capability) {
	let error = Runner::for_backend(Backend::Bubblewrap)
		.compile(spec)
		.expect_err("strict unsupported capability");
	assert!(matches!(
		error,
		SandboxError::BackendCapabilities { backend: Backend::Bubblewrap, missing }
			if missing.contains(capability)
	));
}

#[cfg(unix)]
fn allow_scoped_write(spec: &mut SandboxSpec, path: &str) {
	spec.set_write(WriteMode::Scoped);
	spec.allow_write(path).expect("write scope");
}

/// A specification that puts the host's `/proc` or `/dev` back still compiles,
/// but a plan that requires isolation is refused, or names both guarantees as
/// unresolved.
#[cfg(unix)]
fn assert_exposure_drops_isolation(expose: impl Fn(&mut SandboxSpec)) {
	let mut spec = SandboxSpec::new(executable());
	expose(&mut spec);
	compile(spec.clone());

	spec.require_process_isolation();
	spec.require_tty_detach();
	let error = Runner::for_backend(Backend::Bubblewrap)
		.compile(&spec)
		.expect_err("isolation over an exposed host view");
	let SandboxError::BackendCapabilities { backend, missing } = error else {
		panic!("unexpected error: {error:?}");
	};
	assert_eq!(backend, Backend::Bubblewrap);
	assert_eq!(missing.iter().collect::<Vec<_>>(), [Capability::ProcIsolate, Capability::TtyDetach]);

	spec.set_degradation(DegradationPolicy::AllowCaveats);
	let plan = compile(spec);
	for capability in [Capability::ProcIsolate, Capability::TtyDetach] {
		assert!(plan.requested().contains(capability));
		assert!(!plan.enforced().contains(capability));
		assert_caveat(&plan, capability);
	}
}

/// Only Bubblewrap supports `capability`. Landlock stands for the backends that
/// lack it: a strict plan is rejected for exactly that capability, and a plan
/// with caveats names it instead of claiming it.
fn assert_unresolved_without(
	capability: Capability,
	require: fn(&mut SandboxSpec) -> &mut SandboxSpec,
) {
	for backend in Backend::all() {
		assert_eq!(
			backend.capabilities().contains(capability),
			backend == Backend::Bubblewrap,
			"{backend}"
		);
	}
	let mut spec = SandboxSpec::new(executable());
	spec.tolerate_missing(Capability::IpcRestrict);
	require(&mut spec);
	let runner = Runner::for_backend(Backend::Landlock);
	let error = runner
		.compile(&spec)
		.expect_err("a missing required capability");
	let SandboxError::BackendCapabilities { backend, missing } = error else {
		panic!("unexpected error: {error:?}");
	};
	assert_eq!(backend, Backend::Landlock);
	assert_eq!(missing.iter().collect::<Vec<_>>(), [capability]);

	spec.set_degradation(DegradationPolicy::AllowCaveats);
	let plan = runner.compile(&spec).expect("plan with caveats");
	assert!(plan.requested().contains(capability));
	assert!(!plan.enforced().contains(capability));
	assert_caveat(&plan, capability);
}

fn assert_caveat(plan: &omp_sandbox::Plan, capability: Capability) {
	assert!(
		plan
			.caveats()
			.iter()
			.any(|caveat| caveat.capability == Some(capability))
	);
}

fn assert_enforced_subset(plan: &omp_sandbox::Plan) {
	assert!(
		plan
			.enforced()
			.difference(Backend::Bubblewrap.capabilities())
			.is_empty()
	);
}

fn has_pair(argv: &[std::ffi::OsString], option: &str, value: &Path) -> bool {
	argv
		.windows(2)
		.any(|window| window[0] == option && Path::new(&window[1]) == value)
}

fn has_mount(argv: &[std::ffi::OsString], option: &str, source: &Path, target: &Path) -> bool {
	argv.windows(3).any(|window| {
		window[0] == option && Path::new(&window[1]) == source && Path::new(&window[2]) == target
	})
}

fn mount_pair_index(argv: &[std::ffi::OsString], option: &str, value: &Path) -> usize {
	argv
		.windows(2)
		.position(|window| window[0] == option && Path::new(&window[1]) == value)
		.expect("option and value")
}

fn mount_index(argv: &[std::ffi::OsString], option: &str, target: &Path) -> usize {
	argv
		.windows(3)
		.position(|window| {
			window[0] == option && Path::new(&window[1]) == target && Path::new(&window[2]) == target
		})
		.expect("mount target")
}

fn mount_source<'a>(argv: &'a [std::ffi::OsString], option: &str, target: &Path) -> &'a Path {
	argv
		.windows(3)
		.find(|window| window[0] == option && Path::new(&window[2]) == target)
		.map(|window| Path::new(&window[1]))
		.expect("mount target")
}

/// The probe binary, canonicalized the way `SandboxSpec` canonicalizes the
/// program path.
///
/// usr-merged distributions make `/bin` a symlink to `/usr/bin`, so the
/// compiled plan carries `/usr/bin/true` while a literal `/bin/true` does not
/// match it. Canonicalizing here keeps the expectation equal to whatever the
/// host actually resolves, on merged and unmerged layouts alike.
fn executable() -> &'static Path {
	static PATH: LazyLock<PathBuf> = LazyLock::new(|| {
		#[cfg(target_os = "macos")]
		let literal = Path::new("/usr/bin/true");
		#[cfg(windows)]
		let literal = Path::new(r"C:\Windows\System32\cmd.exe");
		#[cfg(not(any(target_os = "macos", windows)))]
		let literal = Path::new("/bin/true");
		literal
			.canonicalize()
			.unwrap_or_else(|_| literal.to_path_buf())
	});
	&PATH
}
