//! Named pipes of the host, as a shell session meets them.
//! The names start with `live_bubblewrap`, so `just remote-live-bubblewrap`
//! runs these on a kernel without Landlock and `just linux-vm` on one with it.

use std::{
	fs::OpenOptions,
	io::{ErrorKind, Read as _},
	os::unix::fs::OpenOptionsExt as _,
	time::Duration,
};

use omp_proto::env::v1::{self, ProcessSpec, StartProcess};
use omp_sandbox::PipeGuard;
use url::Url;

use super::{
	rename_tests::Tree,
	tests::{live_bubblewrap_available, run_with_diags},
};

#[tokio::test]
async fn live_bubblewrap_a_session_blocks_a_visible_named_pipe_or_says_that_it_does_not() {
	if !live_bubblewrap_available() {
		return;
	}
	let blocks = PipeGuard::detect().blocks();
	let folder = tempfile::tempdir_in("/var/tmp").expect("a folder in view");
	let pipe = folder.path().join("pipe");
	nix::unistd::mkfifo(&pipe, nix::sys::stat::Mode::S_IRWXU).expect("mkfifo");
	let mut reader = OpenOptions::new()
		.read(true)
		.write(true)
		.custom_flags(nix::libc::O_NONBLOCK)
		.open(&pipe)
		.expect("open the pipe");
	let script = format!("/bin/sh -c 'printf arrived > {}'; echo ended", pipe.display());
	let mut buffer = [0; 16];

	let control = std::process::Command::new("/bin/sh")
		.args(["-c", &script])
		.status()
		.expect("control");
	assert!(control.success());
	assert_eq!(
		reader
			.read(&mut buffer)
			.expect("without a sandbox it arrives"),
		7
	);

	let tree = Tree::new(&["key"], &[]);
	let host = crate::exec::ExecHost::new();
	host.configure_sandbox(tree.settings(), tree.workspace());
	let (_, output, said) =
		run_with_diags(&host, tree.workspace(), &script, Duration::from_secs(30)).await;
	assert!(output.contains("ended"), "{output}");
	match reader.read(&mut buffer) {
		Ok(length) => assert!(!blocks && length == 7, "{length} bytes: {output}"),
		Err(error) => assert!(blocks && error.kind() == ErrorKind::WouldBlock, "{error}: {output}"),
	}
	let admitted = said
		.matches("named pipes in visible folders are not blocked")
		.count();
	assert_eq!(admitted, usize::from(!blocks), "{said}");
	assert_eq!(said.matches("cannot mount file systems").count(), usize::from(blocks), "{said}");
}

/// The policy lets the shell wait for the other end of a pipe without a thread
/// for it, so the script reaches the command that opens this end.
#[tokio::test]
async fn live_bubblewrap_both_ends_of_a_named_pipe_meet_in_one_session() {
	if !live_bubblewrap_available() {
		return;
	}
	let tree = Tree::new(&["key"], &[]);
	let pipe = tree.workspace().join("pipe");
	nix::unistd::mkfifo(&pipe, nix::sys::stat::Mode::S_IRWXU).expect("mkfifo");
	let host = crate::exec::ExecHost::new();
	host.configure_sandbox(tree.settings(), tree.workspace());
	for script in [
		"/bin/cat <pipe & echo fed >pipe; wait; echo ended",
		"{ cat <pipe; } & echo fed >pipe; wait; echo ended",
		"echo fed >pipe & cat <pipe; wait; echo ended",
	] {
		let (_, output, said) =
			run_with_diags(&host, tree.workspace(), script, Duration::from_secs(30)).await;
		assert!(output.contains("fed") && output.contains("ended"), "{script}: {output}{said}");
	}
}

/// A program that needs a mount is told why it failed, and that nothing can be
/// set. One that only prints such a text is not.
#[tokio::test]
async fn live_bubblewrap_a_refused_mount_is_explained() {
	const EXPLAINED: &str = "could not mount a file system";

	if !live_bubblewrap_available() {
		return;
	}
	let blocks = PipeGuard::detect().blocks();
	let tree = Tree::new(&["key"], &[]);
	for script in [
		"bwrap --ro-bind / / /bin/true",
		"/usr/bin/unshare -Urm /bin/true",
		"/usr/bin/unshare -Ur /bin/mount -t tmpfs none /mnt",
	] {
		let (output, said) = tree.run_told(script).await;
		assert_eq!(said.matches(EXPLAINED).count(), usize::from(blocks), "{script}: {said}{output}");
		if blocks {
			for part in ["Landlock refuses every mount", "There is no setting for this"] {
				assert!(said.contains(part), "{part}: {said}");
			}
		}
	}
	std::fs::write(
		tree.workspace().join("log"),
		"bwrap: Failed to make / slave: Operation not permitted usable\n",
	)
	.expect("log");
	for script in [
		"/bin/grep usable log >&2",
		"/usr/bin/unshare -Urm /bin/true; echo usable",
		"echo usable; /bin/false",
	] {
		let (output, said) = tree.run_told(script).await;
		assert!(output.contains("usable"), "{script}: {output}");
		assert!(!said.contains(EXPLAINED), "{script}: {said}");
	}
}

/// A detached process has no session note: its log says what its sandbox cannot
/// hold on this kernel, before anything the process prints.
#[tokio::test]
async fn live_bubblewrap_a_detached_process_log_admits_the_gap() {
	if !live_bubblewrap_available() {
		return;
	}
	let tree = Tree::new(&["key"], &[]);
	let host = crate::exec::ExecHost::new();
	host.configure_sandbox(tree.settings(), tree.workspace());
	let name = "pipe-gap-note";
	host
		.start_process(
			StartProcess {
				name: name.to_owned(),
				spec: Some(ProcessSpec {
					source: Some(v1::Script { text: "echo ran".to_owned(), ..Default::default() }),
					cwd_uri: Url::from_directory_path(tree.workspace())
						.expect("cwd uri")
						.to_string(),
					detached: true,
					..Default::default()
				}),
				..Default::default()
			},
			None,
		)
		.await
		.expect("start");
	let log = std::env::temp_dir()
		.join(format!("omp-processes-{}", std::process::id()))
		.join(name)
		.join("output.log");
	// Written before the start. The program itself is this test image again,
	// which runs no script, so what it prints does not matter.
	let written = std::fs::read_to_string(&log).expect("the log of the process");
	let admitted = written
		.matches("named pipes in visible folders are not blocked")
		.count();
	assert_eq!(admitted, usize::from(!PipeGuard::detect().blocks()), "{written}");
	assert!(admitted == 0 || written.starts_with("sandbox: "), "{written}");
}
