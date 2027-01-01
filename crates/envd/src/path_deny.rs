//! Matches a path against a denied location as the volume would.
//!
//! A deny names one entry, but a volume can open that entry under other names.
//! macOS and Windows ignore case, macOS also ignores Unicode normalization, and
//! macOS shows its data volume under `/System/Volumes/Data` as well as under
//! `/`. On Linux a single directory can ignore case (`chattr +F` on ext4, f2fs
//! and tmpfs), and whole volumes from elsewhere do (vfat, exfat, network
//! shares). A deny that only compares spellings lets those names through:
//! `.GIT/hooks/pre-commit` writes the protected `.git` hook.
//!
//! So a deny is judged twice: on the path as given and on the path
//! [`on_disk`], both with [`lies_within`]. Use this for denials only. An allow
//! rule compares spellings exactly, because there a wrong match grants access.

use std::{
	borrow::Cow,
	ffi::OsStr,
	fs,
	path::{Path, PathBuf},
};

use xutf::{IntoUnicodeNormalized as _, ToUnicodeNormalized as _};

/// Whether `path` is the denied `root` or lies under it.
///
/// On macOS and Windows names match without regard to case and normalization,
/// also where nothing exists yet: the entry can still be created under either
/// name.
///
/// On Linux they do so in a directory that says it ignores case, and wherever
/// both names open one existing entry.
pub(crate) fn lies_within(path: &Path, root: &Path) -> bool {
	if path.starts_with(root) {
		return true;
	}
	#[cfg(target_os = "linux")]
	{
		folded_within_where(path, root, ignores_case)
	}
	#[cfg(not(target_os = "linux"))]
	{
		cfg!(any(target_os = "macos", windows)) && folded_within(path, root)
	}
}

#[cfg(any(test, not(target_os = "linux")))]
fn folded_within(path: &Path, root: &Path) -> bool {
	folded_within_where(path, root, |_| true)
}

/// Whether `path` lies in `root` when the directories for which `folds` holds
/// ignore case and the others do not.
fn folded_within_where(path: &Path, root: &Path, folds: impl Fn(&Path) -> bool) -> bool {
	let mut names = path.components();
	let matches = root.components().all(|wanted| {
		names
			.next()
			.is_some_and(|name| same_name(name.as_os_str(), wanted.as_os_str()))
	});
	if !matches {
		return false;
	}
	// A volume can also be case-sensitive. There, `.git` and `.GIT` can both
	// exist, and only one of them is denied.
	let mut at_path = PathBuf::new();
	let mut at_root = PathBuf::new();
	path
		.components()
		.zip(root.components())
		.all(|(name, wanted)| {
			let folded = name != wanted && folds(&at_root);
			at_path.push(name);
			at_root.push(wanted);
			name == wanted
				|| are_one_entry(&at_path, &at_root)
				|| (folded && !are_two_entries(&at_path, &at_root))
		})
}

/// Whether names in `directory`, or in its nearest existing ancestor, from
/// which a new directory inherits this, ignore case.
///
/// A directory that cannot be asked counts as one that does; only a denial is
/// judged by the answer.
#[cfg(target_os = "linux")]
fn ignores_case(directory: &Path) -> bool {
	use rustix::{
		fs::{IFlags, Mode, OFlags},
		io::Errno,
	};

	/// `FS_CASEFOLD_FL` in `linux/fs.h`.
	const CASEFOLD: IFlags = IFlags::from_bits_retain(0x4000_0000);

	for existing in directory.ancestors() {
		let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NONBLOCK | OFlags::CLOEXEC;
		match rustix::fs::open(existing, flags, Mode::empty()) {
			// Of the others, one without these flags has no such directories.
			Ok(directory) => {
				if rustix::fs::fstatfs(&directory)
					.is_ok_and(|system| u32::try_from(system.f_type).is_ok_and(may_ignore_case))
				{
					return true;
				}
				return rustix::fs::ioctl_getflags(&directory)
					.is_ok_and(|flags| flags.contains(CASEFOLD));
			},
			Err(Errno::NOENT) => {},
			Err(error) => return error != Errno::NOTDIR,
		}
	}
	false
}

/// Whether a file system of this type (`statfs(2)`) ignores case, or may do so
/// without saying it: a network share, or one that a program or a host serves.
#[cfg(target_os = "linux")]
const fn may_ignore_case(magic: u32) -> bool {
	const MSDOS: u32 = 0x4d44;
	const EXFAT: u32 = 0x2011_bab0;
	const SMB: u32 = 0x517b;
	const CIFS: u32 = 0xff53_4d42;
	const SMB2: u32 = 0xfe53_4d42;
	const NINE_P: u32 = 0x0102_1997;
	const FUSE: u32 = 0x6573_5546;
	matches!(magic, MSDOS | EXFAT | SMB | CIFS | SMB2 | NINE_P | FUSE)
}

fn same_name(one: &OsStr, other: &OsStr) -> bool {
	if one.eq_ignore_ascii_case(other) {
		return true;
	}
	if one.is_ascii() && other.is_ascii() {
		return false;
	}
	match (one.to_str(), other.to_str()) {
		(Some(one), Some(other)) => fold(one) == fold(other),
		_ => false,
	}
}

/// A key that is equal for names a case-insensitive volume takes for one.
///
/// APFS folds fully: `straße` is `STRASSE`. Going through upper case expands
/// such letters, and the lower case around it covers letters that have no
/// upper case of their own. The key equates a few names more than APFS does,
/// such as the dotless `ı` with `i`.
fn fold(name: &str) -> String {
	name
		.to_nfd()
		.chars()
		.filter(|letter| !(cfg!(target_os = "linux") && is_ignorable(*letter)))
		.flat_map(char::to_lowercase)
		.flat_map(char::to_uppercase)
		.flat_map(char::to_lowercase)
		.collect::<String>()
		.into_nfd()
}

/// Whether Unicode calls `letter` ignorable by default. The case folding of the
/// Linux kernel drops these: `.g\u{200d}it` opens `.git`.
const fn is_ignorable(letter: char) -> bool {
	matches!(letter,
		'\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}'..='\u{1160}' | '\u{17b4}'..='\u{17b5}'
		| '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
		| '\u{2060}'..='\u{206f}' | '\u{3164}' | '\u{fe00}'..='\u{fe0f}' | '\u{feff}' | '\u{ffa0}'
		| '\u{fff0}'..='\u{fff8}' | '\u{1bca0}'..='\u{1bca3}' | '\u{1d173}'..='\u{1d17a}'
		| '\u{e0000}'..='\u{e0fff}'
	)
}

/// Whether both paths exist and open one entry.
#[cfg(unix)]
fn are_one_entry(one: &Path, other: &Path) -> bool {
	use std::os::unix::fs::MetadataExt as _;

	let identity = |path| fs::symlink_metadata(path).map(|entry| (entry.dev(), entry.ino()));
	matches!((identity(one), identity(other)), (Ok(one), Ok(other)) if one == other)
}

/// See [`are_two_entries`] on Windows.
#[cfg(not(unix))]
const fn are_one_entry(_one: &Path, _other: &Path) -> bool {
	false
}

/// Whether both paths exist and are different entries.
#[cfg(unix)]
fn are_two_entries(one: &Path, other: &Path) -> bool {
	use std::os::unix::fs::MetadataExt as _;

	let identity = |path| fs::symlink_metadata(path).map(|entry| (entry.dev(), entry.ino()));
	matches!((identity(one), identity(other)), (Ok(one), Ok(other)) if one != other)
}

/// Windows has no cheap identity, so names that fold alike count as one entry.
#[cfg(not(unix))]
const fn are_two_entries(_one: &Path, _other: &Path) -> bool {
	false
}

/// `path` as the volume spells it.
///
/// The part that exists gets the names under which it is stored; the rest, and
/// a path that cannot be looked up, stays as given. On Linux this returns
/// `path`.
#[cfg(any(target_os = "macos", windows))]
pub(crate) fn on_disk(path: &Path) -> Cow<'_, Path> {
	for existing in path.ancestors() {
		let Some(stored) = stored_path(existing) else {
			continue;
		};
		let Ok(rest) = path.strip_prefix(existing) else {
			break;
		};
		let spelled = if rest.as_os_str().is_empty() {
			stored
		} else {
			stored.join(rest)
		};
		return if spelled == path {
			Cow::Borrowed(path)
		} else {
			Cow::Owned(spelled)
		};
	}
	Cow::Borrowed(path)
}

/// See the macOS and Windows version.
#[cfg(not(any(target_os = "macos", windows)))]
pub(crate) const fn on_disk(path: &Path) -> Cow<'_, Path> {
	Cow::Borrowed(path)
}

/// The stored spelling of an existing `path`; a final symlink stays itself.
///
/// `realpath` is not enough: it keeps `/System/Volumes/Data`. This call also
/// needs no permission to open the entry.
#[cfg(target_os = "macos")]
fn stored_path(path: &Path) -> Option<PathBuf> {
	use std::{
		ffi::{CStr, CString},
		os::unix::ffi::OsStrExt as _,
	};

	/// The reply starts with its length, then says where the path is: an offset
	/// from this second field, and a length.
	const REFERENCE: usize = size_of::<u32>();

	let path = CString::new(path.as_os_str().as_bytes()).ok()?;
	let mut request = libc::attrlist {
		bitmapcount: libc::ATTR_BIT_MAP_COUNT,
		reserved:    0,
		commonattr:  libc::ATTR_CMN_FULLPATH,
		volattr:     0,
		dirattr:     0,
		fileattr:    0,
		forkattr:    0,
	};
	let mut reply = [0_u8; 2 * libc::PATH_MAX as usize];
	// SAFETY: `path` is NUL-terminated, `request` is a complete attribute list,
	// and `reply` is writable for the length given.
	let result = unsafe {
		libc::getattrlist(
			path.as_ptr(),
			(&raw mut request).cast(),
			reply.as_mut_ptr().cast(),
			reply.len(),
			libc::FSOPT_NOFOLLOW,
		)
	};
	if result != 0 {
		return None;
	}
	let offset = reply[REFERENCE..].first_chunk().copied()?;
	let offset = usize::try_from(i32::from_ne_bytes(offset)).ok()?;
	let stored = CStr::from_bytes_until_nul(reply.get(REFERENCE + offset..)?).ok()?;
	(!stored.is_empty()).then(|| PathBuf::from(OsStr::from_bytes(stored.to_bytes())))
}

#[cfg(windows)]
fn stored_path(path: &Path) -> Option<PathBuf> {
	fs::canonicalize(path).ok()
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn names_match_as_a_case_insensitive_volume_matches_them() {
		// Each pair opens one entry on APFS (macOS 27.3).
		for (one, other) in [
			(".git", ".GIT"),
			("caf\u{e9}", "cafe\u{301}"),
			("caf\u{e9}", "CAFE\u{301}"),
			("stra\u{df}e", "STRASSE"),
			("k", "\u{212a}"),
			("s", "\u{17f}"),
			("fi", "\u{fb01}"),
			("\u{130}", "i\u{307}"),
			("\u{3c3}", "\u{3c2}"),
		] {
			assert!(same_name(OsStr::new(one), OsStr::new(other)), "{one} {other}");
		}
		for (one, other) in [(".git", ".gitignore"), (".git", "git"), ("caf\u{e9}", "cafe")] {
			assert!(!same_name(OsStr::new(one), OsStr::new(other)), "{one} {other}");
		}
	}

	#[test]
	fn a_missing_entry_matches_in_any_case_and_whole_names_only() {
		let tree = tempfile::tempdir().expect("tree");
		let root = tree.path().join(".git/hooks");
		assert!(folded_within(&tree.path().join(".GIT/Hooks/pre-commit"), &root));
		assert!(!folded_within(&tree.path().join(".GIT"), &root));
		assert!(!folded_within(&tree.path().join(".GIT/hooks-old"), &root));
	}

	/// A deny holds in the directories that ignore case and nowhere else. The
	/// names of a directory that is missing count as those of the one above it.
	#[test]
	fn only_a_directory_that_ignores_case_folds_its_names() {
		let tree = tempfile::tempdir().expect("tree");
		let tree = tree.path();
		let root = tree.join("folds/.omp/config");
		let folds = |directory: &Path| directory.starts_with(tree.join("folds"));
		assert!(folded_within_where(&tree.join("folds/.OMP/Config"), &root, folds));
		assert!(!folded_within_where(&tree.join("FOLDS/.omp/config"), &root, folds));
		assert!(!folded_within_where(&tree.join("folds/.OMP/config"), &root, |_| false));
	}

	/// An ordinary directory keeps names apart, for existing and missing
	/// entries.
	#[cfg(target_os = "linux")]
	#[test]
	fn an_ordinary_linux_directory_keeps_case() {
		let tree = tempfile::tempdir().expect("tree");
		assert!(!ignores_case(tree.path()));
		assert!(!ignores_case(&tree.path().join("missing/deeper")));
		assert!(!ignores_case(Path::new("/proc")), "a file system without the flags");
		assert!(!lies_within(&tree.path().join(".GIT/x"), &tree.path().join(".git")));
	}

	/// Live, in a directory with the attribute: `OMP_TEST_CASEFOLD_DIR` names an
	/// empty one (`mkfs.ext4 -O casefold` or `mount -t tmpfs -o casefold`, then
	/// `chattr +F`). Few kernels have `CONFIG_UNICODE`, so without the variable
	/// the test does nothing, and says so.
	#[cfg(target_os = "linux")]
	#[test]
	fn live_casefold_a_deny_holds_under_every_name() {
		let Some(directory) = std::env::var_os("OMP_TEST_CASEFOLD_DIR") else {
			eprintln!("skipped: OMP_TEST_CASEFOLD_DIR is not set");
			return;
		};
		let tree = tempfile::tempdir_in(directory).expect("tree");
		let tree = tree.path();
		fs::create_dir_all(tree.join(".git/hooks")).expect("denied");
		assert!(ignores_case(tree), "the directory does not ignore case");
		for (name, denied) in [
			(".GIT/hooks/x", ".git"),
			(".g\u{200d}it/HOOKS/x", ".git"),
			(".OMP/x", ".omp"),
			(".o\u{200d}mp/x", ".omp"),
			("STRASSE/x", "stra\u{df}e"),
		] {
			assert!(lies_within(&tree.join(name), &tree.join(denied)), "{name:?} passes {denied}");
		}
		assert!(!lies_within(&tree.join(".gitignore"), &tree.join(".git")));
		// The kernel agrees that the missing ones would be one entry.
		for (name, denied) in [(".o\u{200d}mp", ".omp"), ("STRASSE", "stra\u{df}e")] {
			fs::create_dir(tree.join(name)).expect("directory");
			assert!(tree.join(denied).exists(), "{name:?} is not {denied}");
		}
	}

	/// Two entries that differ in case can only exist on a case-sensitive
	/// volume.
	#[cfg(target_os = "linux")]
	#[test]
	fn two_existing_entries_stay_apart() {
		let tree = tempfile::tempdir().expect("tree");
		let root = tree.path().join(".git");
		fs::create_dir(&root).expect("denied");
		let other = tree.path().join(".GIT");
		assert!(folded_within(&other.join("config"), &root));
		fs::create_dir(&other).expect("another entry");
		assert!(!folded_within(&other.join("config"), &root));
	}

	#[cfg(target_os = "macos")]
	#[test]
	fn the_existing_part_gets_its_stored_spelling() {
		let tree = tempfile::tempdir().expect("tree");
		let tree = fs::canonicalize(tree.path()).expect("canonical tree");
		fs::create_dir(tree.join("Stored")).expect("directory");
		std::os::unix::fs::symlink("Stored", tree.join("Link")).expect("link");
		let data_volume =
			Path::new("/System/Volumes/Data").join(tree.strip_prefix("/").expect("an absolute path"));
		for root in [&tree, &data_volume] {
			assert_eq!(on_disk(&root.join("STORED/New")), tree.join("Stored/New"));
			assert_eq!(on_disk(&root.join("link")), tree.join("Link"));
		}
		assert!(matches!(on_disk(&tree.join("Stored")), Cow::Borrowed(_)));
	}
}
