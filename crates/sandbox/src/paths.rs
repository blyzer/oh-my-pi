#[cfg(windows)]
use std::ffi::OsString;
use std::{
	ffi::OsStr,
	fs, io,
	path::{Component, Path, PathBuf},
};

use crate::{Backend, SandboxError, SandboxOperation};

pub fn canonicalize_existing(path: &Path) -> Result<PathBuf, SandboxError> {
	fs::canonicalize(path)
		.map(normalize_firmlink)
		.map_err(|source| SandboxError::Canonicalize { path: path.to_path_buf(), source })
}

/// [`canonicalize_existing`] for a path that was approved after its links were
/// resolved. Fails when one leads elsewhere now: the approval is for this path,
/// not for wherever it leads by the time it is granted.
pub fn canonicalize_approved(path: &Path) -> Result<PathBuf, SandboxError> {
	let canonical = canonicalize_existing(path)?;
	if canonical == normalize_firmlink(path.to_path_buf()) {
		return Ok(canonical);
	}
	Err(SandboxError::Canonicalize {
		path:   path.to_path_buf(),
		source: io::Error::other("the approved path leads elsewhere now"),
	})
}

pub fn canonicalize_deny(path: &Path) -> Result<PathBuf, SandboxError> {
	if let Ok(path) = fs::canonicalize(path) {
		return Ok(normalize_firmlink(path));
	}
	let absolute = absolute_lexical(path)?;
	let mut ancestor = absolute.as_path();
	let mut tail = Vec::new();
	loop {
		if let Ok(canonical) = fs::canonicalize(ancestor) {
			let mut result = normalize_firmlink(canonical);
			for component in tail.iter().rev() {
				result.push(component);
			}
			return Ok(result);
		}
		let Some(name) = ancestor.file_name() else {
			return Err(SandboxError::InvalidDenyPath { path: path.to_path_buf() });
		};
		tail.push(name.to_owned());
		let Some(parent) = ancestor.parent() else {
			return Err(SandboxError::InvalidDenyPath { path: path.to_path_buf() });
		};
		ancestor = parent;
	}
}

/// Every link that `path` leads through, each by where it stands. The path need
/// not exist to its end.
pub fn links_on_the_way(path: &Path) -> Vec<PathBuf> {
	/// As many links as Linux follows in one path.
	const MOST: usize = 40;

	let mut links = Vec::new();
	let Ok(absolute) = std::path::absolute(path) else {
		return links;
	};
	let step = |component: Component<'_>| PathBuf::from(component.as_os_str());
	let mut left = absolute.components().rev().map(step).collect::<Vec<_>>();
	let mut at = PathBuf::new();
	while let Some(next) = left.pop() {
		if next == Path::new("..") {
			at.pop();
			continue;
		}
		// A root takes the place of what came before it.
		at.push(&next);
		let physical = normalize_firmlink(at.clone());
		if physical != at {
			at = physical;
			continue;
		}
		let Ok(target) = fs::read_link(&at) else {
			continue;
		};
		if links.len() == MOST {
			break;
		}
		links.push(at.clone());
		at.pop();
		left.extend(target.components().rev().map(step));
	}
	links
}

pub fn absolute_lexical(path: &Path) -> Result<PathBuf, SandboxError> {
	let absolute = if path.is_absolute() {
		path.to_path_buf()
	} else {
		std::env::current_dir()
			.map_err(|source| SandboxError::Canonicalize { path: path.to_path_buf(), source })?
			.join(path)
	};
	let mut normalized = PathBuf::new();
	for component in absolute.components() {
		match component {
			Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
			Component::RootDir => normalized.push(component.as_os_str()),
			Component::CurDir => {},
			Component::ParentDir => {
				if !normalized.pop() {
					return Err(SandboxError::InvalidDenyPath { path: path.to_path_buf() });
				}
			},
			Component::Normal(name) => normalized.push(name),
		}
	}
	Ok(normalize_firmlink(normalized))
}

#[cfg(target_os = "macos")]
fn normalize_firmlink(path: PathBuf) -> PathBuf {
	for (from, to) in [("/tmp", "/private/tmp"), ("/var", "/private/var"), ("/etc", "/private/etc")]
	{
		let from = Path::new(from);
		if path == from {
			return PathBuf::from(to);
		}
		if let Ok(suffix) = path.strip_prefix(from) {
			return Path::new(to).join(suffix);
		}
	}
	path
}

#[cfg(not(target_os = "macos"))]
const fn normalize_firmlink(path: PathBuf) -> PathBuf {
	path
}

pub fn insert_path(paths: &mut Vec<PathBuf>, path: PathBuf) {
	match paths.binary_search(&path) {
		Ok(_) => {},
		Err(index) => paths.insert(index, path),
	}
}

pub fn path_under_scope(path: &Path, scope: &Path) -> bool {
	path == scope || path.starts_with(scope)
}

pub fn path_under_any(path: &Path, scopes: &[PathBuf]) -> bool {
	scopes.iter().any(|scope| path_under_scope(path, scope))
}

pub fn resolve_program(program: &OsStr) -> Result<PathBuf, SandboxError> {
	let path = Path::new(program);
	if has_path_syntax(program) {
		return match fs::canonicalize(path) {
			Ok(path) => Ok(normalize_firmlink(path)),
			Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(clean_explicit(path)),
			Err(source) => Err(SandboxError::Canonicalize { path: path.to_path_buf(), source }),
		};
	}
	let Some(search) = std::env::var_os("PATH") else {
		return Err(SandboxError::ExecutableNotFound { program: program.to_owned() });
	};
	for directory in std::env::split_paths(&search) {
		for candidate in executable_candidates(&directory, program) {
			if is_executable(&candidate) {
				return canonicalize_existing(&candidate);
			}
		}
	}
	Err(SandboxError::ExecutableNotFound { program: program.to_owned() })
}

fn has_path_syntax(program: &OsStr) -> bool {
	let text = program.to_string_lossy();
	text.contains('/') || text.contains('\\')
}

fn clean_explicit(path: &Path) -> PathBuf {
	let mut clean = PathBuf::new();
	for component in path.components() {
		match component {
			Component::CurDir => {},
			Component::ParentDir => {
				clean.pop();
			},
			_ => clean.push(component.as_os_str()),
		}
	}
	clean
}

#[cfg(windows)]
fn executable_candidates(directory: &Path, program: &OsStr) -> Vec<PathBuf> {
	let direct = directory.join(program);
	if direct.extension().is_some() {
		return vec![direct];
	}
	let extensions =
		std::env::var_os("PATHEXT").unwrap_or_else(|| OsString::from(".COM;.EXE;.BAT;.CMD"));
	extensions
		.to_string_lossy()
		.split(';')
		.map(|extension| {
			directory
				.join(program)
				.with_extension(extension.trim_start_matches('.'))
		})
		.collect()
}

#[cfg(not(windows))]
fn executable_candidates(directory: &Path, program: &OsStr) -> [PathBuf; 1] {
	[directory.join(program)]
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
	use std::os::unix::fs::PermissionsExt as _;

	fs::metadata(path)
		.is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

#[cfg(windows)]
fn is_executable(path: &Path) -> bool {
	path.is_file()
}

#[cfg(not(any(unix, windows)))]
fn is_executable(path: &Path) -> bool {
	path.is_file()
}

pub fn temp_roots() -> Vec<PathBuf> {
	let mut roots = Vec::new();
	if let Ok(path) = canonicalize_existing(&std::env::temp_dir()) {
		insert_path(&mut roots, path);
	}
	#[cfg(target_os = "linux")]
	insert_path(&mut roots, PathBuf::from("/tmp"));
	#[cfg(target_os = "macos")]
	insert_path(&mut roots, PathBuf::from("/private/tmp"));
	roots
}

/// Creates a launch artifact in a host directory that no sandboxed process can
/// write.
///
/// Masks stand in for denied paths, and later launches read configuration
/// again, so an artifact that a sandboxed process can change defeats the
/// policy. Every sandbox may be granted the temporary directories, so those are
/// never used, nor is any directory below `writable`. `create` runs in one
/// candidate after another until it succeeds.
pub fn create_artifact<T>(
	backend: Backend,
	writable: &[PathBuf],
	create: impl Fn(&Path) -> io::Result<T>,
) -> Result<T, SandboxError> {
	#[cfg(windows)]
	let candidates = [std::env::var_os("LOCALAPPDATA"), std::env::var_os("USERPROFILE")];
	#[cfg(not(windows))]
	let candidates = [
		std::env::var_os("XDG_RUNTIME_DIR"),
		Some("/dev/shm".into()),
		Some("/var/tmp".into()),
		std::env::var_os("HOME"),
	];
	let temporary = temp_roots();
	let mut failure = None;
	for candidate in candidates.into_iter().flatten() {
		let candidate = Path::new(&candidate);
		if !candidate.is_absolute() {
			continue;
		}
		let Ok(root) = canonicalize_existing(candidate) else {
			continue;
		};
		if path_under_any(&root, &temporary) || path_under_any(&root, writable) {
			continue;
		}
		match create(&root) {
			Ok(artifact) => return Ok(artifact),
			Err(source) => failure = Some(source),
		}
	}
	Err(match failure {
		Some(source) => {
			SandboxError::BackendIo { backend, operation: SandboxOperation::Prepare, source }
		},
		None => SandboxError::EnforcementUnavailable {
			backend,
			authority: "launch artifacts outside every writable path",
		},
	})
}

pub fn os_string_bytes(value: &OsStr) -> Vec<u8> {
	#[cfg(unix)]
	{
		use std::os::unix::ffi::OsStrExt as _;
		value.as_bytes().to_vec()
	}
	#[cfg(windows)]
	{
		use std::os::windows::ffi::OsStrExt as _;
		return value.encode_wide().flat_map(u16::to_le_bytes).collect();
	}
	#[cfg(not(any(unix, windows)))]
	{
		value.to_string_lossy().as_bytes().to_vec()
	}
}

#[cfg(all(test, unix))]
mod tests {
	use std::path::{Path, PathBuf};

	use super::{create_artifact, path_under_any, temp_roots};
	use crate::{Backend, SandboxError};

	#[test]
	fn artifacts_avoid_temporary_and_writable_directories() {
		let find = |writable: &[PathBuf]| {
			create_artifact(Backend::Bubblewrap, writable, |root| Ok(root.to_path_buf()))
		};
		let first = find(&[]).expect("artifact directory");
		assert!(!path_under_any(&first, &temp_roots()), "{}", first.display());

		// Granting that directory moves the artifacts, or refuses the launch.
		match find(std::slice::from_ref(&first)) {
			Ok(second) => assert!(!second.starts_with(&first), "{}", second.display()),
			Err(error) => assert!(matches!(error, SandboxError::EnforcementUnavailable { .. })),
		}
		assert!(matches!(
			find(&[Path::new("/").to_path_buf()]),
			Err(SandboxError::EnforcementUnavailable { backend: Backend::Bubblewrap, .. })
		));
	}
}
