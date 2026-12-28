//! Backups of a destination about to be replaced (`cp -b`; ADR 0054 D11).
//!
//! The control values come from the shell's environment ([`Host::var`]), not
//! the process's, and the backup is made on the host seam: its name is
//! chosen by looking in the destination's walked directory, it is admitted
//! by the write policy like the destination, and it is a hard link made in
//! that directory, so the destination is never missing while it is replaced.

use std::{
	ffi::{OsStr, OsString},
	io,
};

use clap::ArgMatches;

use crate::{
	host::{Host, WriteSite},
	support::{
		atomic_write,
		backup::{self, BackupError, BackupMode, DEFAULT_BACKUP_SUFFIX, arguments},
		place,
		safe_traversal::{DirFd, SymlinkBehavior},
	},
};

/// The backup strategy from `--backup`, `-b`, `-S` and the shell's
/// `VERSION_CONTROL`.
pub(crate) fn determine_backup_mode(
	matches: &ArgMatches,
	host: &Host,
) -> Result<BackupMode, BackupError> {
	let from_env = || {
		host
			.var("VERSION_CONTROL")
			.map_or(Ok(BackupMode::Existing), |method| {
				backup::match_method(method, "$VERSION_CONTROL")
			})
	};
	if matches.contains_id(arguments::OPT_BACKUP) {
		match matches.get_one::<String>(arguments::OPT_BACKUP) {
			Some(method) => backup::match_method(method, "backup type"),
			None => from_env(),
		}
	} else if matches.get_flag(arguments::OPT_BACKUP_NO_ARG)
		|| matches.contains_id(arguments::OPT_SUFFIX)
	{
		from_env()
	} else {
		Ok(BackupMode::None)
	}
}

/// The simple-backup suffix from `-S` or the shell's `SIMPLE_BACKUP_SUFFIX`;
/// one holding a `/` would name another directory, so `~` replaces it.
pub(crate) fn determine_backup_suffix(matches: &ArgMatches, host: &Host) -> String {
	let suffix = matches
		.get_one::<String>(arguments::OPT_SUFFIX)
		.map(String::as_str)
		.or_else(|| host.var("SIMPLE_BACKUP_SUFFIX"))
		.unwrap_or(DEFAULT_BACKUP_SUFFIX);
	if suffix.contains('/') {
		DEFAULT_BACKUP_SUFFIX.to_owned()
	} else {
		suffix.to_owned()
	}
}

/// The name the backup of `name` in `dir` takes under `mode`, or `None` for
/// no backup. Numbered names are probed in `dir` itself.
pub(crate) fn backup_name(
	dir: &DirFd,
	name: &OsStr,
	mode: BackupMode,
	suffix: &str,
) -> Option<OsString> {
	let with = |suffix: &str| {
		let mut backup = name.to_os_string();
		backup.push(suffix);
		backup
	};
	let exists = |candidate: &OsStr| dir.stat_at(candidate, SymlinkBehavior::NoFollow).is_ok();
	let numbered = || {
		(1_u64..)
			.map(|index| with(&format!(".~{index}~")))
			.find(|candidate| !exists(candidate))
	};
	match mode {
		BackupMode::None => None,
		BackupMode::Simple => Some(with(suffix)),
		BackupMode::Numbered => numbered(),
		BackupMode::Existing if exists(&with(".~1~")) => numbered(),
		BackupMode::Existing => Some(with(suffix)),
	}
}

/// Makes the entry the site names reachable as `backup` too, replacing an
/// older backup of that name. Both names are admitted by the write policy
/// first; the link is made under a temporary name and renamed into place
/// within the walked directory.
pub(crate) fn make_backup(host: &Host, site: &WriteSite, backup: &OsStr) -> io::Result<()> {
	place::admit_move(host.path_policy().map(|policy| &**policy), &site.path)?;
	host.admit_write(&site.path.with_file_name(backup))?;
	for _ in 0..16 {
		let temp = atomic_write::temp_name(backup, "bak");
		host.admit_write(&site.path.with_file_name(&temp))?;
		match site.dir.link_at(&site.name, &site.dir, &temp) {
			Ok(()) => {
				let renamed = site.dir.rename_at(&temp, backup);
				if renamed.is_err() {
					let _ = site.dir.unlink_at(&temp, false);
				}
				return renamed;
			},
			Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {},
			Err(error) => return Err(error),
		}
	}
	Err(io::Error::from_raw_os_error(libc::EEXIST))
}
