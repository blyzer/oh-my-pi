//! What [`open_file`] returns when the path changes between its look at the
//! name and its open: every function here, with every swap, at that moment.

use std::{
	cell::RefCell,
	fs,
	os::unix::fs::symlink,
	path::Path,
	process::{Child, Command, Stdio},
	thread,
	time::{Duration, Instant},
};

use super::*;

thread_local! {
	static HOOK: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
}

/// The moment between the look and the open; runs the swap of this thread.
pub(super) fn pause() {
	if let Some(swap) = HOOK.take() {
		swap();
	}
}

const MARKER: &str = "OMP_SWAP_HOLE=marker";

/// A child with only a marker in its environment, for its procfs files.
struct Marked(Child);

impl Marked {
	fn spawn() -> Self {
		let child = Command::new("/bin/sh")
			.args(["-c", "read line"])
			.env_clear()
			.env("OMP_SWAP_HOLE", "marker")
			.stdin(Stdio::piped())
			.spawn()
			.expect("marked child");
		let marked = Self(child);
		let deadline = Instant::now() + Duration::from_secs(10);
		while !fs::read_to_string(marked.directory().join("environ"))
			.expect("child environment")
			.contains(MARKER)
		{
			assert!(Instant::now() < deadline, "the marker must be there to be found");
			thread::sleep(Duration::from_millis(1));
		}
		marked
	}

	fn directory(&self) -> PathBuf {
		PathBuf::from(format!("/proc/{}", self.0.id()))
	}
}

impl Drop for Marked {
	fn drop(&mut self) {
		let _ = self.0.kill();
		let _ = self.0.wait();
	}
}

/// The marker cannot come back, and only a real process file is refused.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum End {
	Refused,
	Failed,
	Read,
}

type Swap = fn(&Path, &Path);

/// Each swap gets the file and the directory of the marked process.
const SWAPS: &[(&str, End, Swap)] = &[
	("the file by a link to a process file", End::Refused, |file, process| {
		fs::remove_file(file).expect("old file");
		symlink(process.join("environ"), file).expect("link");
	}),
	("the file by a link to a process directory", End::Refused, |file, process| {
		fs::remove_file(file).expect("old file");
		symlink(process, file).expect("link");
	}),
	("the file by a chain of links", End::Refused, |file, process| {
		fs::remove_file(file).expect("old file");
		let middle = file.with_file_name("middle");
		symlink(process, &middle).expect("first link");
		symlink(middle.join("environ"), file).expect("second link");
	}),
	("the directory by a link to a process", End::Refused, |file, process| {
		let parent = file.parent().expect("directory");
		fs::rename(parent, parent.with_file_name("aside")).expect("old directory");
		symlink(process, parent).expect("link");
	}),
	("the file by a harmless procfs file", End::Read, |file, _| {
		fs::remove_file(file).expect("old file");
		symlink("/proc/version", file).expect("link");
	}),
	("the file by another file", End::Read, |file, _| {
		fs::remove_file(file).expect("old file");
		fs::write(file, "other").expect("other file");
	}),
	("the file by a directory", End::Failed, |file, _| {
		fs::remove_file(file).expect("old file");
		fs::create_dir(file).expect("directory");
	}),
	("the directory moved away", End::Failed, |file, _| {
		let parent = file.parent().expect("directory");
		fs::rename(parent, parent.with_file_name("aside")).expect("old directory");
	}),
];

type Reader = fn(&Path) -> io::Result<Vec<u8>>;

/// Every function of the module that returns or copies contents.
const READERS: &[(&str, Reader)] = &[
	("open_file", |path| {
		let mut bytes = Vec::new();
		open_file(path)?.read_to_end(&mut bytes)?;
		Ok(bytes)
	}),
	("read", read),
	("read_to_string", |path| read_to_string(path).map(String::into_bytes)),
	("copy", |path| {
		let to = tempfile::NamedTempFile::new()?;
		copy(path, to.path())?;
		fs::read(to.path())
	}),
];

/// Reads through `reader` while `swap` happens between the look and the open.
fn read_during(reader: Reader, swap: Swap) -> io::Result<Vec<u8>> {
	let process = Marked::spawn();
	let scratch = tempfile::tempdir().expect("directory");
	let root = scratch.path().canonicalize().expect("canonical directory");
	// Named like a file of a process, so a swapped directory has one too.
	let file = root.join("d/environ");
	fs::create_dir(root.join("d")).expect("directory");
	fs::write(&file, "plain").expect("file");
	let (at, directory) = (file.clone(), process.directory());
	HOOK.set(Some(Box::new(move || swap(&at, &directory))));
	let result = reader(&file);
	assert!(HOOK.take().is_none(), "the swap happened");
	result
}

#[test]
fn a_swap_before_the_open_returns_no_process_file() {
	for (reader_name, reader) in READERS {
		for (swap_name, end, swap) in SWAPS {
			let result = read_during(*reader, *swap);
			let cell = format!("{reader_name}, {swap_name}: {result:?}");
			let found = match &result {
				Ok(bytes) => {
					assert!(!String::from_utf8_lossy(bytes).contains("marker"), "{cell}");
					End::Read
				},
				Err(error)
					if error
						.get_ref()
						.is_some_and(|source| source.is::<ProcessFileRefused>()) =>
				{
					End::Refused
				},
				Err(_) => End::Failed,
			};
			// `copy` takes regular files only, and those of procfs are regular.
			assert_eq!(found, *end, "{cell}");
		}
	}
}

/// The control: the swap does lead an open by name to the marker.
#[test]
fn an_open_by_name_after_the_swap_finds_the_marker() {
	let by_name: Reader = |path| {
		pause();
		fs::read(path)
	};
	for (name, end, swap) in SWAPS.iter().filter(|(.., end, _)| *end == End::Refused) {
		if *name == "the file by a link to a process directory" {
			continue; // A directory has no contents to find.
		}
		let bytes = read_during(by_name, *swap).expect("readable");
		assert!(String::from_utf8_lossy(&bytes).contains(MARKER), "{name}: {end:?}");
	}
}

/// A function added to the module gets a place in [`READERS`].
#[test]
fn every_function_that_opens_has_a_row() {
	let source = include_str!("process_files.rs");
	let production = source
		.split("#[cfg(all(test, target_os = \"linux\"))]\nmod ")
		.next();
	let opens: std::collections::BTreeSet<&str> = production
		.expect("source")
		.lines()
		.filter_map(|line| line.strip_prefix("pub fn "))
		.filter(|line| line.contains("io::Result<"))
		.filter_map(|line| line.split('(').next())
		.collect();
	let rows = READERS.iter().map(|(name, _)| *name).collect();
	assert_eq!(opens, rows);
}
