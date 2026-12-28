//! Matches a path against a denied location as the volume would.
//!
//! A deny names one entry, but a volume can open that entry under other names.
//! macOS and Windows ignore case, macOS also ignores Unicode normalization, and
//! macOS shows its data volume under `/System/Volumes/Data` as well as under
//! `/`. A deny that only compares spellings lets those names through:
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
pub(crate) fn lies_within(path: &Path, root: &Path) -> bool {
	path.starts_with(root) || (cfg!(any(target_os = "macos", windows)) && folded_within(path, root))
}

fn folded_within(path: &Path, root: &Path) -> bool {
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
			at_path.push(name);
			at_root.push(wanted);
			name == wanted || !are_two_entries(&at_path, &at_root)
		})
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
		.flat_map(char::to_lowercase)
		.flat_map(char::to_uppercase)
		.flat_map(char::to_lowercase)
		.collect::<String>()
		.into_nfd()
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
