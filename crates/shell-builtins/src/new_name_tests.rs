//! Who may read nothing of a file may not give it another name either: a
//! rename, a backup or a hard link would put it where no rule names it.

use std::{
	fs::{self, File},
	path::{Path, PathBuf},
	sync::Arc,
};

use omp_shell::{OpenError, OpenRequest, PathAccess, PathDenied, PathPolicy};

use crate::{
	cp::Cp,
	host::{Capture, run_util_with_policy},
	ln::Ln,
	mv::Mv,
	sed::Sed,
};

/// Admits everything but another name for the entry it holds or one above it.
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
			return Err(PathDenied { path: self.0.clone(), access: PathAccess::Write });
		}
		Ok(())
	}

	fn open(&self, path: &Path, request: OpenRequest) -> Result<File, OpenError> {
		let mut options = File::options();
		match request.access {
			PathAccess::Read => options.read(true),
			PathAccess::CreateNew => options.write(true).create_new(true),
			PathAccess::Truncate => options.write(true).create(true).truncate(true),
			PathAccess::Append => options.append(true).create(true),
			PathAccess::ReadWrite => options.read(true).write(true).create(true).truncate(false),
			PathAccess::Write => options.write(true).create(true).truncate(false),
		};
		options.open(path).map_err(OpenError::Io)
	}
}

fn run(argv: &[&str], cwd: &Path, denied: &Path) -> (i32, Capture) {
	let policy = Arc::new(KeepsName(denied.to_path_buf()));
	match argv[0] {
		"cp" => run_util_with_policy::<Cp>(&argv[1..], "", cwd, policy),
		"ln" => run_util_with_policy::<Ln>(&argv[1..], "", cwd, policy),
		"mv" => run_util_with_policy::<Mv>(&argv[1..], "", cwd, policy),
		"sed" => run_util_with_policy::<Sed>(&argv[1..], "", cwd, policy),
		name => panic!("no runner for {name}"),
	}
}

/// Every operand that would get another name is asked about, and nothing falls
/// back to a copy after the refusal. The control: the same command on a file
/// that is not denied.
#[test]
fn no_builtin_gives_a_denied_entry_another_name() {
	for argv in [
		&["mv", "dir/key", "new"][..],
		&["mv", "dir", "new"],
		&["mv", "dir/key", "dir/new"],
		&["mv", "-b", "plain", "dir/key"],
		&["cp", "-b", "plain", "dir/key"],
		&["ln", "-b", "plain", "dir/key"],
		&["ln", "-sb", "plain", "dir/key"],
		&["ln", "dir/key", "new"],
		&["sed", "-i.bak", "s/secret/x/", "dir/key"],
	] {
		for denies in [true, false] {
			let tree = tempfile::tempdir().expect("tree");
			let cwd = tree.path().canonicalize().expect("canonical tree");
			fs::create_dir(cwd.join("dir")).expect("directory");
			fs::write(cwd.join("dir/key"), "secret\n").expect("denied");
			fs::write(cwd.join("plain"), "plain\n").expect("file");
			let denied = cwd.join(if denies { "dir/key" } else { "another" });
			let (code, output) = run(argv, &cwd, &denied);
			let kept = fs::read(cwd.join("dir/key")).is_ok_and(|content| content == b"secret\n");
			assert_eq!(code != 0, denies, "{argv:?}: {}", output.err());
			if denies {
				assert!(kept, "{argv:?} changed the denied file");
				assert!(output.err().contains("has to keep its name"), "{argv:?}: {}", output.err());
				let entries = fs::read_dir(&cwd).expect("list").count()
					+ fs::read_dir(cwd.join("dir")).expect("list").count();
				assert_eq!(entries, 3, "{argv:?} left something behind");
			}
		}
	}
}
