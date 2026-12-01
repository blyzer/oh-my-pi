use std::{fs, os::unix::fs::symlink};

use super::*;
use crate::host::{Capture, run_util};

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
/// `../x` can be stored. Each member is `(name, kind, mode, data, link)`.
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

#[test]
fn every_codec_round_trips_create_list_and_extract() {
	for (flag, archive) in
		[("", "a.tar"), ("-z", "a.tgz"), ("-j", "a.tbz"), ("-J", "a.txz"), ("--zstd", "a.tzst")]
	{
		let tree = tree();
		let mut create = vec!["-c"];
		if !flag.is_empty() {
			create.push(flag);
		}
		create.extend(["-f", archive, "src"]);
		let (code, capture) = run(&create, tree.path());
		assert_eq!((code, capture.err()), (0, String::new()), "{flag}");
		let (code, capture) = run(&["-t", "-f", archive], tree.path());
		assert_eq!(code, 0, "{flag}: {}", capture.err());
		assert!(capture.out().contains("src/sub/b.txt"), "{flag}: {}", capture.out());
		fs::create_dir(tree.path().join("out")).expect("out");
		let mut extract = vec!["-x"];
		if !flag.is_empty() {
			extract.push(flag);
		}
		extract.extend(["-f", archive, "-C", "out"]);
		let (code, capture) = run(&extract, tree.path());
		assert_eq!((code, capture.err()), (0, String::new()), "{flag}");
		assert_eq!(fs::read_to_string(tree.path().join("out/src/sub/b.txt")).expect("b"), "bee\n");
	}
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
