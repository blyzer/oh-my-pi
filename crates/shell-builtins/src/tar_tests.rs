use std::{
	fs::{self, File},
	os::unix::fs::{OpenOptionsExt, symlink},
	path::{Path, PathBuf},
	sync::Arc,
};

use omp_shell::{OpenError, OpenRequest, PathAccess, PathDenied, PathPolicy};

use super::*;
use crate::host::{Capture, run_util, run_util_with_policy};

fn run(argv: &[&str], cwd: &Path) -> (i32, Capture) {
	run_util::<Tar>(argv, "", cwd)
}

fn tree() -> tempfile::TempDir {
	let dir = tempfile::tempdir().expect("tree");
	fs::create_dir_all(dir.path().join("src/sub")).expect("dirs");
	fs::write(dir.path().join("src/a.txt"), "hello\n").expect("a");
	fs::write(dir.path().join("src/sub/b.txt"), "bee\n").expect("b");
	dir
}

/// Writes an archive whose member names are raw bytes, so refused names such as
/// the parent-directory form can be stored. Each member is (name, kind, mode,
/// data, link).
fn raw_archive(path: &Path, members: &[(&[u8], ::tar::EntryType, u32, &[u8], &[u8])]) {
	let mut builder = ::tar::Builder::new(Vec::new());
	for (name, kind, mode, data, link) in members {
		let mut header = ::tar::Header::new_gnu();
		header.as_old_mut().name[..name.len()].copy_from_slice(name);
		header.as_old_mut().linkname[..link.len()].copy_from_slice(link);
		header.set_entry_type(*kind);
		header.set_mode(*mode);
		header.set_size(data.len() as u64);
		header.set_cksum();
		builder.append(&header, *data).expect("member");
	}
	fs::write(path, builder.into_inner().expect("archive")).expect("write archive");
}

/// Admits everything but another name for one entry.
struct KeepsName(PathBuf);

impl PathPolicy for KeepsName {
	fn check_read(&self, _: &Path) -> Result<(), PathDenied> {
		Ok(())
	}

	fn check_write(&self, _: &Path) -> Result<(), PathDenied> {
		Ok(())
	}

	fn check_move(&self, path: &Path) -> Result<(), PathDenied> {
		if self.0.starts_with(path) {
			return Err(PathDenied { path: path.to_path_buf(), access: PathAccess::Write });
		}
		Ok(())
	}

	fn open(&self, path: &Path, request: OpenRequest) -> Result<File, OpenError> {
		WriteDeny(self.0.join("nothing")).open(path, request)
	}
}

/// A link member can name a file that was there before the archive.
#[test]
fn a_hard_link_member_gives_a_denied_file_no_other_name() {
	for denies in [true, false] {
		let dir = tempfile::tempdir().expect("tree");
		let root = dir.path().canonicalize().expect("canonical tree");
		fs::write(root.join("key"), "secret\n").expect("denied");
		raw_archive(&root.join("links.tar"), &[(b"new", ::tar::EntryType::Link, 0o644, b"", b"key")]);
		let denied = root.join(if denies { "key" } else { "another" });
		let (code, output) = run_util_with_policy::<Tar>(
			&["-xf", "links.tar"],
			"",
			root.clone(),
			Arc::new(KeepsName(denied)),
		);
		assert_eq!(code != 0, denies, "{}", output.err());
		assert_eq!(root.join("new").exists(), !denies);
	}
}

/// Denies every write beneath one directory; reads are admitted.
struct WriteDeny(PathBuf);

impl PathPolicy for WriteDeny {
	fn check_read(&self, _path: &Path) -> Result<(), PathDenied> {
		Ok(())
	}

	fn check_write(&self, path: &Path) -> Result<(), PathDenied> {
		if path.starts_with(&self.0) {
			Err(PathDenied { path: path.to_path_buf(), access: PathAccess::Write })
		} else {
			Ok(())
		}
	}

	fn open(&self, path: &Path, request: OpenRequest) -> Result<File, OpenError> {
		if request.access != PathAccess::Read {
			self.check_write(path)?;
		}
		let mut options = File::options();
		match request.access {
			PathAccess::Read => options.read(true),
			PathAccess::CreateNew => options.write(true).create_new(true),
			PathAccess::Truncate => options.write(true).create(true).truncate(true),
			PathAccess::Append => options.append(true).create(true),
			PathAccess::ReadWrite => options.read(true).write(true).create(true),
			PathAccess::Write => options.write(true).create(true),
		};
		options
			.custom_flags(libc::O_NOFOLLOW)
			.mode(request.create_mode);
		options.open(path).map_err(OpenError::from)
	}
}

/// Creates src with the compression flag (if any), then lists and extracts it
/// with no flag, so the codec is found from the stream's magic bytes.
fn round_trip(flag: Option<&str>, archive: &str) {
	let tree = tree();
	let mut create = vec!["-c"];
	create.extend(flag);
	create.extend(["-f", archive, "src"]);
	let (code, capture) = run(&create, tree.path());
	assert_eq!((code, capture.err()), (0, String::new()), "{archive}");
	let (code, capture) = run(&["-t", "-f", archive], tree.path());
	assert_eq!(code, 0, "{archive}: {}", capture.err());
	assert!(capture.out().contains("src/sub/b.txt"), "{archive}: {}", capture.out());
	fs::create_dir(tree.path().join("out")).expect("out");
	let (code, capture) = run(&["-x", "-f", archive, "-C", "out"], tree.path());
	assert_eq!((code, capture.err()), (0, String::new()), "{archive}");
	assert_eq!(fs::read_to_string(tree.path().join("out/src/sub/b.txt")).expect("b"), "bee\n");
}

#[test]
fn plain_tar_round_trips() {
	round_trip(None, "a.tar");
}

#[test]
fn gzip_round_trips() {
	round_trip(Some("-z"), "a.tgz");
}

#[test]
fn bzip2_round_trips() {
	round_trip(Some("-j"), "a.tbz");
}

#[test]
fn xz_round_trips() {
	round_trip(Some("-J"), "a.txz");
}

#[test]
fn zstd_round_trips() {
	round_trip(Some("--zstd"), "a.tzst");
}

#[test]
fn members_with_dot_dot_are_refused() {
	let tree = tree();
	raw_archive(&tree.path().join("a.tar"), &[(
		b"src/../../x",
		::tar::EntryType::Regular,
		0o644,
		b"no",
		b"",
	)]);
	fs::create_dir(tree.path().join("out")).expect("out");
	let (code, capture) = run(&["-x", "-f", "a.tar", "-C", "out"], tree.path());
	assert_eq!(code, 2, "{}", capture.err());
	assert!(capture.err().contains("'..'"), "{}", capture.err());
	assert!(!tree.path().join("x").exists());
}

#[test]
fn absolute_members_are_refused() {
	let tree = tree();
	let marker = tree.path().join("abs-marker");
	let name = marker.display().to_string();
	raw_archive(&tree.path().join("a.tar"), &[(
		name.as_bytes(),
		::tar::EntryType::Regular,
		0o644,
		b"no",
		b"",
	)]);
	fs::create_dir(tree.path().join("out")).expect("out");
	let (code, _) = run(&["-x", "-f", "a.tar", "-C", "out"], tree.path());
	assert_eq!(code, 2);
	assert!(!marker.exists());
}

#[test]
fn a_file_through_a_symlink_the_archive_made_is_refused() {
	let tree = tree();
	let outside = tempfile::tempdir().expect("outside");
	let target = outside.path().as_os_str().as_encoded_bytes().to_vec();
	raw_archive(&tree.path().join("a.tar"), &[
		(b"link", ::tar::EntryType::Symlink, 0o777, b"", &target),
		(b"link/victim", ::tar::EntryType::Regular, 0o644, b"no", b""),
	]);
	fs::create_dir(tree.path().join("out")).expect("out");
	let (code, capture) = run(&["-x", "-f", "a.tar", "-C", "out"], tree.path());
	assert_eq!(code, 2, "{}", capture.err());
	assert!(!outside.path().join("victim").exists(), "nothing is written beyond the link");
}

/// A link swapped in over a directory mid-extract is refused; the later member
/// lands inside the root, never through the link.
#[test]
fn a_link_swapped_in_mid_extract_leaves_writes_inside_the_root() {
	let tree = tree();
	let outside = tempfile::tempdir().expect("outside");
	let target = outside.path().as_os_str().as_encoded_bytes().to_vec();
	raw_archive(&tree.path().join("a.tar"), &[
		(b"src", ::tar::EntryType::Directory, 0o755, b"", b""),
		(b"src/a.txt", ::tar::EntryType::Regular, 0o644, b"one", b""),
		(b"src", ::tar::EntryType::Symlink, 0o777, b"", &target),
		(b"src/victim", ::tar::EntryType::Regular, 0o644, b"two", b""),
	]);
	fs::create_dir(tree.path().join("out")).expect("out");
	let (code, capture) = run(&["-x", "-f", "a.tar", "-C", "out"], tree.path());
	assert_eq!(code, 2, "{}", capture.err());
	assert!(!outside.path().join("victim").exists(), "nothing is written through the swapped link");
	assert_eq!(fs::read_to_string(tree.path().join("out/src/victim")).expect("victim"), "two");
}

#[test]
fn hard_links_that_escape_the_root_are_refused() {
	let tree = tree();
	raw_archive(&tree.path().join("a.tar"), &[(
		b"h",
		::tar::EntryType::Link,
		0o644,
		b"",
		b"../src/a.txt",
	)]);
	fs::create_dir(tree.path().join("out")).expect("out");
	let (code, _) = run(&["-x", "-f", "a.tar", "-C", "out"], tree.path());
	assert_eq!(code, 2);
	assert!(!tree.path().join("out/h").exists());
}

#[test]
fn a_hard_link_to_an_absolute_target_is_refused() {
	let tree = tree();
	raw_archive(&tree.path().join("a.tar"), &[(
		b"h",
		::tar::EntryType::Link,
		0o644,
		b"",
		b"/etc/hosts",
	)]);
	fs::create_dir(tree.path().join("out")).expect("out");
	let (code, _) = run(&["-x", "-f", "a.tar", "-C", "out"], tree.path());
	assert_eq!(code, 2);
	assert!(!tree.path().join("out/h").exists());
}

#[test]
fn a_hard_link_inside_the_root_is_created() {
	let tree = tree();
	raw_archive(&tree.path().join("a.tar"), &[
		(b"src/a.txt", ::tar::EntryType::Regular, 0o644, b"hello\n", b""),
		(b"h", ::tar::EntryType::Link, 0o644, b"", b"src/a.txt"),
	]);
	fs::create_dir(tree.path().join("out")).expect("out");
	let (code, capture) = run(&["-x", "-f", "a.tar", "-C", "out"], tree.path());
	assert_eq!((code, capture.err()), (0, String::new()));
	assert_eq!(fs::read_to_string(tree.path().join("out/h")).expect("h"), "hello\n");
}

#[test]
fn setuid_members_are_refused() {
	let tree = tree();
	raw_archive(&tree.path().join("a.tar"), &[(
		b"suid",
		::tar::EntryType::Regular,
		0o4755,
		b"no",
		b"",
	)]);
	fs::create_dir(tree.path().join("out")).expect("out");
	let (code, _) = run(&["-x", "-f", "a.tar", "-C", "out"], tree.path());
	assert_eq!(code, 2);
	assert!(!tree.path().join("out/suid").exists());
}

#[test]
fn setgid_members_are_refused() {
	let tree = tree();
	raw_archive(&tree.path().join("a.tar"), &[(
		b"sgid",
		::tar::EntryType::Regular,
		0o2755,
		b"no",
		b"",
	)]);
	fs::create_dir(tree.path().join("out")).expect("out");
	let (code, _) = run(&["-x", "-f", "a.tar", "-C", "out"], tree.path());
	assert_eq!(code, 2);
	assert!(!tree.path().join("out/sgid").exists());
}

#[test]
fn device_and_fifo_members_are_refused_and_not_created() {
	let tree = tree();
	raw_archive(&tree.path().join("a.tar"), &[
		(b"chr", ::tar::EntryType::Char, 0o666, b"", b""),
		(b"blk", ::tar::EntryType::Block, 0o666, b"", b""),
		(b"fifo", ::tar::EntryType::Fifo, 0o666, b"", b""),
	]);
	fs::create_dir(tree.path().join("out")).expect("out");
	let (code, capture) = run(&["-x", "-f", "a.tar", "-C", "out"], tree.path());
	assert_eq!(code, 2, "{}", capture.err());
	for name in ["chr", "blk", "fifo"] {
		assert!(
			fs::symlink_metadata(tree.path().join("out").join(name)).is_err(),
			"{name} is not created"
		);
	}
}

/// Write-deny counterpart of sed_r_files_honour_the_read_policy: extraction
/// into a directory the policy denies is refused, creates nothing and leaves
/// no temporary file. The root is canonical so the policy sees the same path.
#[test]
fn tar_extraction_honours_the_write_policy() {
	let tree = tree();
	let root = fs::canonicalize(tree.path()).expect("root");
	raw_archive(&root.join("a.tar"), &[(
		b"hidden/new",
		::tar::EntryType::Regular,
		0o644,
		b"new",
		b"",
	)]);
	fs::create_dir_all(root.join("out/hidden")).expect("hidden");
	let policy = Arc::new(WriteDeny(root.join("out/hidden")));
	let (code, capture) =
		run_util_with_policy::<Tar>(&["-x", "-f", "a.tar", "-C", "out"], "", &root, policy);
	assert_eq!(code, 2, "{}", capture.err());
	assert!(capture.err().contains("sandbox denied"), "{}", capture.err());
	assert!(!root.join("out/hidden/new").exists());
	assert_eq!(
		fs::read_dir(root.join("out/hidden"))
			.expect("hidden")
			.count(),
		0,
		"no temporary file is left"
	);
}

#[test]
fn an_existing_symlink_is_replaced_not_followed() {
	let tree = tree();
	let outside = tempfile::tempdir().expect("outside");
	fs::write(outside.path().join("keep"), "kept").expect("keep");
	fs::create_dir_all(tree.path().join("out/src")).expect("src");
	symlink(outside.path().join("keep"), tree.path().join("out/src/a.txt"))
		.expect("preexisting link");
	raw_archive(&tree.path().join("a.tar"), &[(
		b"src/a.txt",
		::tar::EntryType::Regular,
		0o644,
		b"new",
		b"",
	)]);
	let (code, capture) = run(&["-x", "-f", "a.tar", "-C", "out"], tree.path());
	assert_eq!((code, capture.err()), (0, String::new()));
	assert_eq!(fs::read_to_string(outside.path().join("keep")).expect("keep"), "kept");
}

/// A create from `.` archives the tree; the archive is written outside it.
#[test]
fn creating_from_dot_archives_the_tree() {
	let tree = tree();
	let (code, capture) = run(&["-c", "-f", "../a.tar", "."], &tree.path().join("src"));
	assert_eq!((code, capture.err()), (0, String::new()));
	let (code, capture) = run(&["-t", "-f", "a.tar"], tree.path());
	assert_eq!(code, 0, "{}", capture.err());
	assert!(capture.out().contains("sub/b.txt"), "{}", capture.out());
	assert!(capture.out().contains("a.txt"), "{}", capture.out());
}

/// An operand with no normal component is reported, never skipped silently.
#[test]
fn creating_from_a_root_operand_is_reported_not_skipped() {
	let tree = tree();
	let (code, capture) = run(&["-c", "-f", "a.tar", "/"], tree.path());
	assert_eq!(code, 2, "{}", capture.err());
	assert!(capture.err().contains("Cannot add"), "{}", capture.err());
}

#[test]
fn a_hard_link_through_a_symlink_the_archive_made_is_refused() {
	let tree = tree();
	raw_archive(&tree.path().join("a.tar"), &[
		(b"link", ::tar::EntryType::Symlink, 0o777, b"", b".."),
		(b"h", ::tar::EntryType::Link, 0o644, b"", b"link/src/a.txt"),
	]);
	fs::create_dir(tree.path().join("out")).expect("out");
	let (code, capture) = run(&["-x", "-f", "a.tar", "-C", "out"], tree.path());
	assert_eq!(code, 2, "{}", capture.err());
	assert!(!tree.path().join("out/h").exists());
	let outside = fs::metadata(tree.path().join("src/a.txt")).expect("outside file");
	assert_eq!(std::os::unix::fs::MetadataExt::nlink(&outside), 1);
}

#[test]
fn a_hard_link_through_an_existing_symlink_that_leaves_the_root_is_refused() {
	let tree = tree();
	fs::create_dir(tree.path().join("out")).expect("out");
	symlink(tree.path().join("src"), tree.path().join("out/ln")).expect("link");
	raw_archive(&tree.path().join("a.tar"), &[(
		b"h",
		::tar::EntryType::Link,
		0o644,
		b"",
		b"ln/a.txt",
	)]);
	let (code, capture) = run(&["-x", "-f", "a.tar", "-C", "out"], tree.path());
	assert_eq!(code, 2, "{}", capture.err());
	assert!(!tree.path().join("out/h").exists());
	let outside = fs::metadata(tree.path().join("src/a.txt")).expect("outside file");
	assert_eq!(std::os::unix::fs::MetadataExt::nlink(&outside), 1);
}

/// Member names are bytes: a name that is not UTF-8 extracts under those bytes.
#[cfg(target_os = "linux")]
#[test]
fn non_utf8_member_names_extract_under_their_own_bytes() {
	use std::os::unix::ffi::OsStrExt;
	let tree = tree();
	raw_archive(&tree.path().join("a.tar"), &[(
		b"caf\xe9.txt",
		::tar::EntryType::Regular,
		0o644,
		b"x",
		b"",
	)]);
	fs::create_dir(tree.path().join("out")).expect("out");
	let (code, capture) = run(&["-x", "-f", "a.tar", "-C", "out"], tree.path());
	assert_eq!(code, 0, "{}", capture.err());
	let name = std::ffi::OsStr::from_bytes(b"caf\xe9.txt");
	assert!(tree.path().join("out").join(name).is_file());
}

/// A shell whose cwd is a symlink still archives the directory it names.
#[test]
fn creating_from_dot_walks_a_cwd_that_is_a_symlink() {
	let tree = tree();
	let link = tree.path().join("cwd-link");
	symlink(tree.path().join("src"), &link).expect("cwd link");
	let archive = tree.path().join("out.tar");
	let archive = archive.to_str().expect("utf-8 path");
	let (code, capture) = run(&["-c", "-f", archive, "."], &link);
	assert_eq!((code, capture.err()), (0, String::new()));
	let (code, capture) = run(&["-t", "-f", "out.tar"], tree.path());
	assert_eq!(code, 0, "{}", capture.err());
	assert!(capture.out().contains("sub/b.txt"), "{}", capture.out());
	assert!(capture.out().contains("a.txt"), "{}", capture.out());
}
