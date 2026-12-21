//! The environment a spawned child process is allowed to see.
//!
//! A child launched by OMP (an eval interpreter, a delegated agent CLI) must
//! not inherit OMP's own process environment: it routinely holds provider API
//! keys and service tokens. [`ChildEnv`] starts from a fixed allowlist of
//! ambient names, always drops any name that looks like a secret, and adds only
//! the explicit entries an operator profile names.
//!
//! The allowlist and the secret-name markers live here once; eval and the
//! delegated executors share them.

use std::{
	collections::BTreeMap,
	env,
	ffi::{OsStr, OsString},
	path::PathBuf,
	process::Command,
};

/// Name fragments that mark a variable as a secret. A name containing any of
/// these is never inherited, even when it would otherwise be allowed.
const SECRET_MARKERS: &[&str] =
	&["TOKEN", "SECRET", "PASSWORD", "PASSWD", "API_KEY", "PRIVATE_KEY", "CREDENTIAL"];

/// Ambient names every child may inherit when they are not secrets.
const AMBIENT_NAMES: &[&str] = &[
	"PATH",
	"HOME",
	"USER",
	"LOGNAME",
	"SHELL",
	"TMPDIR",
	"TEMP",
	"TMP",
	"LANG",
	"TERM",
	"COLORTERM",
	"NO_COLOR",
	"SYSTEMROOT",
	"WINDIR",
	"COMSPEC",
	"PATHEXT",
	"USERPROFILE",
	"APPDATA",
	"LOCALAPPDATA",
];
/// Directory roots a project daemon inherits from its spawning session.
///
/// They are paths, not secrets: the daemon derives its protected write paths
/// from them, and its sandbox policy digest covers those paths, so a daemon
/// that resolved other directories than its session could never be joined.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ProjectDaemonDirectories {
	pub(crate) config: PathBuf,
	pub(crate) data:   PathBuf,
	pub(crate) state:  PathBuf,
	pub(crate) cache:  PathBuf,
}
impl ProjectDaemonDirectories {
	/// The roots this process resolves, which a daemon it spawns must share.
	///
	/// `None` without a home directory: the process then cannot name the
	/// defaults, and the daemon is left to resolve its own.
	pub(crate) fn resolve() -> Option<Self> {
		let home = omp_core::dirs::home_dir()?;
		let native = omp_core::dirs::native_directories(&home);
		Some(Self {
			config: omp_core::dirs::config_dir(&home),
			data:   native.data,
			state:  native.state,
			cache:  native.cache,
		})
	}
}

/// Whether `name` looks like a secret by its name alone.
#[must_use]
pub(crate) fn is_secret_name(name: &OsStr) -> bool {
	let upper = name.to_string_lossy().to_ascii_uppercase();
	SECRET_MARKERS.iter().any(|marker| upper.contains(marker))
}

/// Whether `name` is an ambient variable a child may inherit: allowlisted, a
/// locale (`LC_*`), and not secret-looking.
#[must_use]
pub(crate) fn is_ambient_name(name: &OsStr) -> bool {
	if is_secret_name(name) {
		return false;
	}
	let upper = name.to_string_lossy().to_ascii_uppercase();
	AMBIENT_NAMES.contains(&upper.as_str()) || upper.starts_with("LC_")
}

/// The environment of one child process.
///
/// Built from the parent's environment through
/// [`ambient_from`](Self::ambient_from) or [`ambient`](Self::ambient), then
/// extended with [`with_inherited`](Self::with_inherited)
/// and [`with_set`](Self::with_set). Applying it with [`apply`](Self::apply)
/// clears the command's environment first, so nothing outside it reaches the
/// child.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ChildEnv {
	vars: BTreeMap<OsString, OsString>,
}

impl ChildEnv {
	/// An empty environment: the child sees nothing.
	#[must_use]
	pub fn empty() -> Self {
		Self::default()
	}

	/// The ambient subset of this process's environment.
	#[must_use]
	pub fn ambient() -> Self {
		Self::ambient_from(env::vars_os())
	}

	/// The ambient subset of `source`.
	#[must_use]
	pub fn ambient_from(source: impl IntoIterator<Item = (OsString, OsString)>) -> Self {
		Self {
			vars: source
				.into_iter()
				.filter(|(name, _)| is_ambient_name(name))
				.collect(),
		}
	}

	/// Adds the named variables from this process's environment, secret-looking
	/// or not. The operator names each one; nothing is inherited wholesale.
	#[must_use]
	pub fn with_inherited<'a>(self, names: impl IntoIterator<Item = &'a str>) -> Self {
		self.with_inherited_from(names, env::vars_os())
	}

	/// As [`with_inherited`](Self::with_inherited), reading from `source`.
	#[must_use]
	pub fn with_inherited_from<'a>(
		mut self,
		names: impl IntoIterator<Item = &'a str>,
		source: impl IntoIterator<Item = (OsString, OsString)>,
	) -> Self {
		let wanted: Vec<&str> = names.into_iter().collect();
		for (name, value) in source {
			if wanted.iter().any(|want| OsStr::new(want) == name) {
				self.vars.insert(name, value);
			}
		}
		self
	}

	/// Sets one variable to an explicit value, replacing any inherited one.
	#[must_use]
	pub fn with_set(mut self, name: impl Into<OsString>, value: impl Into<OsString>) -> Self {
		self.vars.insert(name.into(), value.into());
		self
	}

	/// The variables, in name order.
	pub fn iter(&self) -> impl Iterator<Item = (&OsStr, &OsStr)> + '_ {
		self
			.vars
			.iter()
			.map(|(k, v)| (k.as_os_str(), v.as_os_str()))
	}

	/// Whether `name` is present.
	#[must_use]
	pub fn contains(&self, name: &OsStr) -> bool {
		self.vars.contains_key(name)
	}

	/// Environment for a project envd daemon: ambient allowlist, plus the
	/// active profile when one is selected. Secret-looking parent variables
	/// are not copied.
	#[must_use]
	pub(crate) fn project_daemon_env_from(
		source: impl IntoIterator<Item = (OsString, OsString)>,
		profile: Option<&str>,
		directories: Option<&ProjectDaemonDirectories>,
	) -> Self {
		let env = Self::ambient_from(source);
		// The daemon derives the protected write paths its sandbox policy digests
		// from these roots. They are set to the session's own resolved roots, not
		// copied from whichever variables the session happened to use (`OMP_*` or
		// `XDG_*`), so the daemon and the session agree however the session got
		// there and no `XDG_*` name reaches the daemon. Without them the daemon
		// resolves its own, as it always did.
		let env = match directories {
			Some(directories) => env
				.with_set("OMP_CONFIG_DIR", &directories.config)
				.with_set("OMP_DATA_DIR", &directories.data)
				.with_set("OMP_STATE_DIR", &directories.state)
				.with_set("OMP_CACHE_DIR", &directories.cache),
			None => env,
		};
		match profile {
			Some(profile) => env.with_set("OMP_PROFILE", profile),
			None => env,
		}
	}

	/// Clears `command`'s environment and sets exactly this one.
	pub fn apply(&self, command: &mut Command) {
		command.env_clear().envs(self.iter());
	}

	/// As [`apply`](Self::apply), for a tokio command.
	pub fn apply_tokio(&self, command: &mut tokio::process::Command) {
		command.env_clear().envs(self.iter());
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn source(pairs: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
		pairs
			.iter()
			.map(|(k, v)| (OsString::from(k), OsString::from(v)))
			.collect()
	}

	#[test]
	#[test]
	fn project_daemon_env_drops_a_parent_api_key_and_keeps_the_profile() {
		let source = source(&[
			("PATH", "/usr/bin"),
			("OPENAI_API_KEY", "sk-live"),
			("OMP_PROFILE", "parent-should-not-leak"),
		]);
		let env = ChildEnv::project_daemon_env_from(source, Some("agent"), None);
		assert!(env.contains(OsStr::new("PATH")));
		assert!(!env.contains(OsStr::new("OPENAI_API_KEY")));
		assert!(env.contains(OsStr::new("OMP_PROFILE")));
	}
	/// The daemon digests protected write paths derived from these roots into
	/// its sandbox policy, so a session that relocated them can only join a
	/// daemon that resolves the same ones.
	#[test]
	fn project_daemon_env_sets_the_resolved_directory_roots_with_their_exact_values() {
		let directories = ProjectDaemonDirectories {
			config: PathBuf::from("/work/config"),
			data:   PathBuf::from("/work/data"),
			state:  PathBuf::from("/work/state"),
			cache:  PathBuf::from("/work/cache"),
		};
		let env = ChildEnv::project_daemon_env_from(
			source(&[("PATH", "/usr/bin")]),
			None,
			Some(&directories),
		);
		let value = |name: &str| {
			env.iter()
				.find(|(key, _)| *key == OsStr::new(name))
				.map(|(_, value)| value.to_owned())
		};
		assert_eq!(value("OMP_CONFIG_DIR"), Some(OsString::from("/work/config")));
		assert_eq!(value("OMP_DATA_DIR"), Some(OsString::from("/work/data")));
		assert_eq!(value("OMP_STATE_DIR"), Some(OsString::from("/work/state")));
		assert_eq!(value("OMP_CACHE_DIR"), Some(OsString::from("/work/cache")));
	}
	/// Forwarding directories must not widen the daemon's environment beyond
	/// them: every other OMP variable and every secret-looking name stays out.
	#[test]
	fn project_daemon_env_adds_only_the_four_directory_roots_and_no_secret_or_xdg_name() {
		let directories = ProjectDaemonDirectories {
			config: PathBuf::from("/work/config"),
			data:   PathBuf::from("/work/data"),
			state:  PathBuf::from("/work/state"),
			cache:  PathBuf::from("/work/cache"),
		};
		let env = ChildEnv::project_daemon_env_from(
			source(&[
				("PATH", "/usr/bin"),
				("XDG_DATA_HOME", "/xdg/data"),
				("XDG_STATE_HOME", "/xdg/state"),
				("XDG_CACHE_HOME", "/xdg/cache"),
				("OMP_TUI_DEBUG", "/tmp/debug.sock"),
				("OMP_LOG", "trace"),
				("OMP_DATA_DIR_TOKEN", "leak"),
				("OPENAI_API_KEY", "sk-live"),
				("GITHUB_TOKEN", "ghp"),
			]),
			None,
			Some(&directories),
		);
		for kept in ["PATH", "OMP_CONFIG_DIR", "OMP_DATA_DIR", "OMP_STATE_DIR", "OMP_CACHE_DIR"] {
			assert!(env.contains(OsStr::new(kept)), "{kept} is dropped");
		}
		for dropped in [
			"XDG_DATA_HOME",
			"XDG_STATE_HOME",
			"XDG_CACHE_HOME",
			"OMP_TUI_DEBUG",
			"OMP_LOG",
			"OMP_DATA_DIR_TOKEN",
			"OPENAI_API_KEY",
			"GITHUB_TOKEN",
		] {
			assert!(!env.contains(OsStr::new(dropped)), "{dropped} reaches the daemon");
		}
	}
	/// An unset directory root stays unset, so the daemon keeps resolving its
	/// own default exactly as before.
	#[test]
	fn project_daemon_env_pins_no_directory_root_when_the_session_has_none_to_name() {
		// A parent's own relocated roots are not copied either: without resolved
		// roots the daemon resolves its defaults exactly as it did before.
		let env = ChildEnv::project_daemon_env_from(
			source(&[("PATH", "/usr/bin"), ("OMP_DATA_DIR", "/work/data")]),
			None,
			None,
		);
		for name in ["OMP_CONFIG_DIR", "OMP_DATA_DIR", "OMP_STATE_DIR", "OMP_CACHE_DIR"] {
			assert!(!env.contains(OsStr::new(name)), "{name} appeared from nowhere");
		}
	}

	#[test]
	fn ambient_keeps_allowlisted_names_and_drops_everything_else() {
		let env = ChildEnv::ambient_from(source(&[
			("PATH", "/usr/bin"),
			("HOME", "/home/u"),
			("LC_ALL", "C"),
			("LANG", "C"),
			("RANDOM_AMBIENT_VALUE", "x"),
		]));
		assert!(env.contains(OsStr::new("PATH")));
		assert!(env.contains(OsStr::new("HOME")));
		assert!(env.contains(OsStr::new("LC_ALL")));
		assert!(!env.contains(OsStr::new("RANDOM_AMBIENT_VALUE")));
	}

	#[test]
	fn ambient_never_carries_secret_looking_names_even_when_allowlisted_prefixes_match() {
		let env = ChildEnv::ambient_from(source(&[
			("ANTHROPIC_API_KEY", "sk-1"),
			("BUILDBUDDY_API_KEY", "bb-2"),
			("AWS_SECRET_ACCESS_KEY", "s3"),
			("GITHUB_TOKEN", "gh"),
			("LC_TOKEN", "locale-prefix-but-secret"),
			("PATH", "/usr/bin"),
		]));
		assert!(!env.contains(OsStr::new("ANTHROPIC_API_KEY")));
		assert!(!env.contains(OsStr::new("BUILDBUDDY_API_KEY")));
		assert!(!env.contains(OsStr::new("AWS_SECRET_ACCESS_KEY")));
		assert!(!env.contains(OsStr::new("GITHUB_TOKEN")));
		assert!(!env.contains(OsStr::new("LC_TOKEN")));
		assert!(env.contains(OsStr::new("PATH")));
	}

	#[test]
	fn an_operator_named_variable_is_inherited_but_a_sibling_secret_is_not() {
		let parent = source(&[("ANTHROPIC_API_KEY", "sk-1"), ("OPENAI_API_KEY", "sk-2")]);
		let env =
			ChildEnv::ambient_from(parent.clone()).with_inherited_from(["ANTHROPIC_API_KEY"], parent);
		assert!(env.contains(OsStr::new("ANTHROPIC_API_KEY")));
		assert!(!env.contains(OsStr::new("OPENAI_API_KEY")));
	}

	#[test]
	fn an_explicit_set_replaces_an_inherited_value() {
		let parent = source(&[("HOME", "/home/real")]);
		let env = ChildEnv::ambient_from(parent).with_set("HOME", "/tmp/isolated");
		let value: Vec<_> = env.iter().collect();
		assert_eq!(value, vec![(OsStr::new("HOME"), OsStr::new("/tmp/isolated"))]);
	}

	#[tokio::test]
	async fn applying_to_a_command_hides_a_parent_secret_from_the_child() {
		use tokio::io::AsyncReadExt as _;
		let env = ChildEnv::ambient_from(source(&[("PATH", "/usr/bin:/bin")]));
		let mut command = tokio::process::Command::new("env");
		command
			.env("OMP_TEST_CHILD_ENV_SENTINEL_TOKEN", "must-not-leak")
			.stdout(std::process::Stdio::piped());
		env.apply_tokio(&mut command);
		let mut child = command.spawn().expect("spawn env");
		let mut out = String::new();
		child
			.stdout
			.take()
			.expect("piped")
			.read_to_string(&mut out)
			.await
			.expect("read");
		child.wait().await.expect("wait");
		assert!(!out.contains("must-not-leak"), "child saw: {out}");
		assert!(out.contains("PATH="), "child lost PATH: {out}");
	}
}
