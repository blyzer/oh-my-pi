//! Keeps traversal, and the files its callers open, out of the directories
//! procfs keeps for each process.

use std::{
	fs::{self, File},
	io,
	path::{Path, PathBuf},
};

use omp_core::process_files::{self, ProcessFileRefused};

/// Refuses a path the caller named when, links followed, it is or lies in a
/// process's directory of procfs. Any other path passes, a missing one
/// included, and so does every path off Linux.
pub fn refuse_process_path(path: &Path) -> io::Result<()> {
	if !cfg!(target_os = "linux") {
		return Ok(());
	}
	match resolve(path) {
		Err(error) if process_refusal(&error).is_some() => Err(error),
		_ => Ok(()),
	}
}

/// Opens `path` for reading, refusing what [`refuse_process_path`] refuses
/// both before the open and, by its descriptor, after it.
pub fn open_file(path: &Path) -> io::Result<File> {
	if cfg!(target_os = "linux") {
		process_files::open_file(&resolve(path)?)
	} else {
		File::open(path)
	}
}

/// The refusal `error` carries when a process's file caused it.
pub fn process_refusal(error: &io::Error) -> Option<&ProcessFileRefused> {
	error.get_ref()?.downcast_ref()
}

/// Whether a walk leaves out the entry at `path`. Only a followed link and a
/// directory can lead into a process's directory; the walker judges every
/// directory it opens again by its descriptor.
pub(crate) fn leaves_out(path: &Path, followed_link: bool, is_dir: bool) -> bool {
	(followed_link && refuse_process_path(path).is_err())
		|| (is_dir && process_files::names_process(path))
}

fn resolve(path: &Path) -> io::Result<PathBuf> {
	let refused = || {
		io::Error::new(io::ErrorKind::PermissionDenied, ProcessFileRefused {
			path: path.to_path_buf(),
		})
	};
	match fs::canonicalize(path) {
		Ok(resolved) if process_files::names_process(&resolved) => Err(refused()),
		Ok(resolved) => Ok(resolved),
		// Only a link procfs keeps for an open descriptor opens without resolving.
		Err(_) if fs::metadata(path).is_ok() => Err(refused()),
		Err(error) => Err(error),
	}
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
	use std::{
		env,
		os::{fd::AsRawFd as _, unix::fs::symlink},
		process::{Child, Command, Stdio},
		time::{SystemTime, UNIX_EPOCH},
	};

	use super::*;
	use crate::{
		FileCandidateRef, FollowLinks, ParallelWalkControl, ReadDirControl, WalkDetail, WalkError,
		WalkRequest, platform,
	};

	struct Fixture {
		root:  PathBuf,
		child: Child,
	}

	impl Fixture {
		/// A tree with an ordinary file and links to a child process's files.
		fn new(name: &str) -> Self {
			let unique = SystemTime::now()
				.duration_since(UNIX_EPOCH)
				.expect("clock after the epoch")
				.as_nanos();
			let root = env::temp_dir().join(format!("omp-walker-process-{name}-{unique}"));
			fs::create_dir_all(&root).expect("tree");
			let child = Command::new("sleep")
				.arg("60")
				.env_clear()
				.env("OMP_READ_HOLE_MARKER", "marker")
				.env("PATH", "/usr/bin:/bin")
				.stdin(Stdio::null())
				.spawn()
				.expect("child");
			fs::write(root.join("plain.txt"), "plain").expect("plain file");
			let process = PathBuf::from(format!("/proc/{}", child.id()));
			symlink(&process, root.join("process")).expect("directory link");
			symlink(process.join("environ"), root.join("environ.txt")).expect("file link");
			symlink("/proc/self", root.join("own")).expect("own link");
			Self { root, child }
		}
	}

	impl Drop for Fixture {
		fn drop(&mut self) {
			let _ = self.child.kill();
			let _ = self.child.wait();
			let _ = fs::remove_dir_all(&self.root);
		}
	}

	#[test]
	fn named_process_paths_are_refused_and_other_files_open() {
		let fixture = Fixture::new("named");
		let process = PathBuf::from(format!("/proc/{}", fixture.child.id()));
		let (_reader, writer) = io::pipe().expect("pipe");
		let pipe = PathBuf::from(format!("/dev/fd/{}", writer.as_raw_fd()));
		for path in [
			process.join("environ"),
			process.join("../self/environ"),
			PathBuf::from("/proc/thread-self/environ"),
			fixture.root.join("environ.txt"),
			fixture.root.join("own/environ"),
			pipe,
		] {
			let error = open_file(&path).expect_err("process file");
			assert_eq!(error.kind(), io::ErrorKind::PermissionDenied, "{}", path.display());
			let refusal = process_refusal(&error).expect("typed refusal");
			assert_eq!(refusal.path, path);
			assert!(refuse_process_path(&path).is_err(), "{}", path.display());
		}
		for path in [Path::new("/proc/meminfo"), fixture.root.join("plain.txt").as_path()] {
			assert!(open_file(path).is_ok(), "{}", path.display());
			assert!(refuse_process_path(path).is_ok(), "{}", path.display());
		}
		let missing = open_file(&fixture.root.join("missing")).expect_err("missing file");
		assert_eq!(missing.kind(), io::ErrorKind::NotFound);
	}

	#[test]
	fn walks_leave_out_links_into_a_process() {
		let fixture = Fixture::new("links");
		let entries = WalkRequest::new(&fixture.root)
			.hidden(true)
			.follow_links(FollowLinks::Always)
			.emit_root(false)
			.cache(false)
			.collect()
			.expect("walk")
			.entries;
		let paths = entries
			.iter()
			.map(|entry| entry.path.as_str())
			.collect::<Vec<_>>();
		assert_eq!(paths, ["plain.txt"]);
	}

	#[test]
	fn walks_of_procfs_leave_out_process_directories() {
		let fixture = Fixture::new("procfs");
		let process = fixture.child.id().to_string();
		let request = WalkRequest::new("/proc")
			.hidden(true)
			.gitignore(false)
			.follow_links(FollowLinks::Never)
			.emit_root(false)
			.depth(1, 1)
			.cache(false);
		let entries = request.collect().expect("serial walk").entries;
		assert!(entries.iter().any(|entry| entry.path == "meminfo"));
		assert!(!entries.iter().any(|entry| entry.path == process));

		let seen = parking_lot::Mutex::new(Vec::new());
		request
			.depth(1, 2)
			.for_each_file_candidate_parallel(
				|candidate: FileCandidateRef<'_>| {
					seen.lock().push(candidate.relative.to_owned());
					Ok::<_, io::Error>(ParallelWalkControl::Continue)
				},
				|| Ok(()),
			)
			.expect("parallel walk");
		let seen = seen.into_inner();
		assert!(seen.iter().any(|path| path == "meminfo"));
		assert!(
			!seen
				.iter()
				.any(|path| path.split('/').next() == Some(process.as_str()))
		);
	}

	/// What holds when a directory is swapped for a link into procfs after its
	/// path has been judged.
	#[test]
	fn an_opened_process_directory_lists_nothing() {
		let mut listed = 0;
		let listing = platform::read_dir_entries::<_, io::Error>(
			Path::new("/proc/self"),
			WalkDetail::Minimal,
			false,
			&mut Vec::new(),
			|_| {
				listed += 1;
				Ok(ReadDirControl::Continue)
			},
		);
		assert!(listing.is_ok());
		assert_eq!(listed, 0);
	}

	#[test]
	fn a_walk_told_to_enters_processes_and_leaves_no_cached_listing() {
		let fixture = Fixture::new("enter");
		let process = PathBuf::from(format!("/proc/{}", fixture.child.id()));
		let request = WalkRequest::new(&process).depth(1, 1).cache(true);
		let entering = request.clone().enter_processes(true);
		let entries = entering.collect().expect("entering walk").entries;
		assert!(entries.iter().any(|entry| entry.path == "status"));
		assert!(request.collect().is_err());

		let seen = parking_lot::Mutex::new(false);
		entering
			.for_each_file_candidate_parallel(
				|candidate: FileCandidateRef<'_>| {
					*seen.lock() |= candidate.relative == "status";
					Ok::<_, io::Error>(ParallelWalkControl::Continue)
				},
				|| Ok(()),
			)
			.expect("entering parallel walk");
		assert!(seen.into_inner());
	}

	#[test]
	fn a_named_process_root_fails_the_walk() {
		let fixture = Fixture::new("root");
		for root in [fixture.root.join("process"), PathBuf::from("/proc/self")] {
			let walk = WalkRequest::new(&root).cache(false).collect();
			let Err(WalkError::InvalidData { source: Some(source), .. }) = walk else {
				panic!("{} was walked", root.display());
			};
			assert!(process_refusal(&source).is_some());
		}
	}
}
