//! Atomic whole-file replacement for the utilities that rewrite a file they
//! may also have read (`sd PATTERN REPLACEMENT FILE`).
//!
//! Ported from `pi-builtins` `atomic_write.rs` (ADR 0054 slice 3). The
//! filesystem seam is the omp2 host: the temporary file is created through
//! [`Host::open_write`], so the installed path policy admits and opens it in
//! one call, and the rename is descriptor-relative to the directory that was
//! walked without following links ([`Host::open_write_site`]).

use std::{
	ffi::{OsStr, OsString},
	fs::File,
	io::{self, Write},
	path::Path,
	sync::atomic::{AtomicU64, Ordering},
	time::{SystemTime, UNIX_EPOCH},
};

use omp_shell::PathAccess;

use crate::host::Host;

/// Unique-name attempts before giving up on a sibling temporary file.
const TEMP_ATTEMPTS: usize = 16;

/// Longest prefix of the target's name kept in the temporary file's name, so
/// the whole name stays under the common 255-byte limit.
const BASE_CHARS: usize = 100;

/// Writes `contents` to a fresh temporary file beside `target`, copies the
/// existing target's permissions onto it, then renames it over the target so
/// readers never observe a truncated file. `tag` names the utility in the
/// temporary file's name (`.<basename>.<tag>.<unique>`).
///
/// `target` is admitted through the host's path policy; a symlink at `target`
/// is replaced, not followed, so callers that edit a link's target
/// canonicalize first.
///
/// # Errors
///
/// The policy refused `target` or the temporary file, or creating, writing, or
/// closing the temporary file, copying permissions, or the rename failed; the
/// temporary file is removed and `target` is intact.
pub(crate) fn replace(host: &Host, target: &Path, contents: &[u8], tag: &str) -> io::Result<()> {
	replace_inner(host, target, contents, tag, || {})
}

/// [`replace`], running `between` after the temporary file is complete and
/// before the rename, which is where a race would strike.
#[cfg(unix)]
pub(crate) fn replace_inner(
	host: &Host,
	target: &Path,
	contents: &[u8],
	tag: &str,
	between: impl FnOnce(),
) -> io::Result<()> {
	replace_observed(host, target, contents, tag, |_| {}, between)
}

/// [`replace_inner`], also running `before_write` with the temporary file just
/// before the contents are written to it, which is the moment its mode decides
/// who can read them.
#[cfg(unix)]
pub(crate) fn replace_observed(
	host: &Host,
	target: &Path,
	contents: &[u8],
	tag: &str,
	before_write: impl FnOnce(&File),
	between: impl FnOnce(),
) -> io::Result<()> {
	use crate::{host::WriteSite, support::safe_traversal::SymlinkBehavior};

	fn write_and_swap(
		site: &WriteSite,
		temp_name: &OsStr,
		mut temp: File,
		contents: &[u8],
		before_write: impl FnOnce(&File),
		between: impl FnOnce(),
	) -> io::Result<()> {
		use std::os::unix::fs::PermissionsExt;

		let target_mode = site
			.dir
			.stat_at(&site.name, SymlinkBehavior::NoFollow)
			.ok()
			.filter(|stat| {
				u32::from(stat.st_mode) & u32::from(libc::S_IFMT) != u32::from(libc::S_IFLNK)
			})
			.map(|stat| u32::from(stat.st_mode) & 0o7777);
		// The temporary file is created at the default mode (readable by others
		// under the usual umask). Narrow it to the owner, and to the target's own
		// narrower mode, before any content is written, so the new contents are
		// never readable beyond what the target allows.
		let narrow = target_mode.map_or(0o600, |mode| mode & 0o600);
		temp.set_permissions(std::fs::Permissions::from_mode(narrow))?;
		before_write(&temp);
		temp.write_all(contents)?;
		if let Some(mode) = target_mode {
			temp.set_permissions(std::fs::Permissions::from_mode(mode))?;
		}
		// Close before the rename so the complete contents are published under
		// the final name and a failing close is not lost.
		drop(temp);
		between();
		site.dir.rename_at(temp_name, &site.name)
	}

	let site = host.open_write_site(target)?;
	let dir = site.path.parent().unwrap_or(Path::new("/"));
	let (temp_name, temp) = create_sibling_temp(host, dir, &site.name, tag)?;
	let result = write_and_swap(&site, &temp_name, temp, contents, before_write, between);
	if result.is_err() {
		let _ = site.dir.unlink_at(&temp_name, false);
	}
	result
}

/// [`replace`], running `between` after the temporary file is complete and
/// before the rename. Where there is no descriptor-relative directory walk the
/// admitted path is used as it is.
#[cfg(not(unix))]
pub(crate) fn replace_inner(
	host: &Host,
	target: &Path,
	contents: &[u8],
	tag: &str,
	between: impl FnOnce(),
) -> io::Result<()> {
	let target = host.ensure_writable(target)?;
	let dir = target.parent().unwrap_or(Path::new("."));
	let base = target.file_name().unwrap_or(OsStr::new(tag));
	let (temp_name, mut temp) = create_sibling_temp(host, dir, base, tag)?;
	let temp_path = dir.join(&temp_name);
	let result = (|| {
		temp.write_all(contents)?;
		if let Ok(metadata) = std::fs::metadata(&target) {
			temp.set_permissions(metadata.permissions())?;
		}
		drop(temp);
		between();
		std::fs::rename(&temp_path, &target)
	})();
	if result.is_err() {
		let _ = std::fs::remove_file(&temp_path);
	}
	result
}

/// Creates a uniquely named `.<base>.<tag>.<unique>` file in `dir` with
/// create-new, retrying on collision. The temporary file gets the default
/// creation mode so a new target ends up with ordinary permissions.
fn create_sibling_temp(
	host: &Host,
	dir: &Path,
	base: &OsStr,
	tag: &str,
) -> io::Result<(OsString, File)> {
	let base = base
		.to_string_lossy()
		.chars()
		.take(BASE_CHARS)
		.collect::<String>();
	for _ in 0..TEMP_ATTEMPTS {
		let name = OsString::from(format!(".{base}.{tag}.{}", unique_suffix()));
		match host.open_write(dir.join(&name), PathAccess::CreateNew) {
			Ok(file) => return Ok((name, file)),
			Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {},
			Err(error) => return Err(error),
		}
	}
	Err(io::Error::new(io::ErrorKind::AlreadyExists, "could not create a unique temporary file"))
}

/// A suffix distinct per process, instant, and call.
fn unique_suffix() -> String {
	static COUNTER: AtomicU64 = AtomicU64::new(0);
	let nanos = SystemTime::now()
		.duration_since(UNIX_EPOCH)
		.map_or(0, |elapsed| elapsed.as_nanos());
	format!(
		"{:08x}{:016x}{:04x}",
		std::process::id(),
		nanos as u64,
		COUNTER.fetch_add(1, Ordering::Relaxed) & 0xffff
	)
}
