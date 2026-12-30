//! Agent command sandbox posture and policy settings.

use std::{
	borrow::Cow,
	collections::BTreeMap,
	fmt::Write as _,
	fs, io,
	path::{Path, PathBuf},
};

use omp_con::{ConType as _, Ctx, Kv, Value};
use omp_core::Str;
use serde::{Deserialize, Serialize};

use crate::{
	admission::{Provenance, SandboxState},
	git_access::GitAccess,
	path_deny::{lies_within, on_disk},
	tool_url::runs_dir,
};

/// Exec sandbox posture selected by the user.
#[derive(
	Clone,
	Copy,
	Debug,
	Default,
	Deserialize,
	Serialize,
	Eq,
	PartialEq,
	strum::Display,
	strum::EnumString,
	strum::IntoStaticStr,
	strum::VariantNames,
)]
#[serde(rename_all = "kebab-case")]
#[strum(serialize_all = "kebab-case", ascii_case_insensitive)]
pub enum ExecSandboxMode {
	/// Do not sandbox agent commands. The default `yolo` approval then becomes
	/// `write`.
	Off,
	/// Prevent agent commands from writing anywhere.
	ReadOnly,
	/// Permit writes only to the workspace, temporary directories, and extra
	/// roots.
	#[default]
	WorkspaceWrite,
}

/// Handling of writes outside allowed roots under workspace-write.
#[derive(
	Clone,
	Copy,
	Debug,
	Default,
	Deserialize,
	Serialize,
	Eq,
	PartialEq,
	strum::Display,
	strum::EnumString,
	strum::IntoStaticStr,
	strum::VariantNames,
)]
#[serde(rename_all = "kebab-case")]
#[strum(serialize_all = "kebab-case", ascii_case_insensitive)]
pub enum UnscopedWrites {
	/// Reject writes outside configured writable roots.
	#[default]
	Deny,
	/// Redirect unscoped writes to an ephemeral sandbox-private layer.
	Overlay,
}
/// Base environment inherited by child processes.
#[derive(
	Clone,
	Copy,
	Debug,
	Default,
	Deserialize,
	Serialize,
	Eq,
	PartialEq,
	strum::Display,
	strum::EnumString,
	strum::IntoStaticStr,
	strum::VariantNames,
)]
#[serde(rename_all = "kebab-case")]
#[strum(serialize_all = "kebab-case", ascii_case_insensitive)]
pub enum EnvironmentInheritance {
	/// Inherit every exported environment variable.
	#[default]
	All,
	/// Inherit only platform-core environment variables.
	Core,
	/// Inherit no environment variables.
	None,
}
/// Read authority granted to sandboxed shell operations and children.
#[derive(
	Clone,
	Copy,
	Debug,
	Default,
	Deserialize,
	Serialize,
	Eq,
	PartialEq,
	strum::Display,
	strum::EnumString,
	strum::IntoStaticStr,
	strum::VariantNames,
)]
#[serde(rename_all = "kebab-case")]
#[strum(serialize_all = "kebab-case", ascii_case_insensitive)]
pub enum ReadMode {
	/// Permit reads from the host subject to explicit denials.
	#[default]
	Host,
	/// Permit reads only from the workspace root.
	Minimal,
	/// Permit reads from the workspace and configured readable roots.
	Scoped,
}

/// Network authority granted to sandboxed commands.
///
/// While `sv_sandbox_mode` is `off`, only an explicitly set `scoped` confines
/// anything; see [`network_confinement`].
#[derive(
	Clone,
	Copy,
	Debug,
	Default,
	Deserialize,
	Serialize,
	Eq,
	PartialEq,
	strum::Display,
	strum::EnumString,
	strum::IntoStaticStr,
	strum::VariantNames,
)]
#[serde(rename_all = "kebab-case")]
#[strum(serialize_all = "kebab-case", ascii_case_insensitive)]
pub enum SandboxNetworkMode {
	/// Deny IP networking.
	Disabled,
	/// Permit normal IP egress.
	Open,
	/// Permit only policy-authorized egress through the session's egress broker.
	/// HTTP(S) and SOCKS clients reach it through the proxy environment; a host
	/// outside `sv_sandbox_allow_domains` is refused, and the user can approve
	/// it for one rerun or for the rest of the session. The shipped default.
	#[default]
	Scoped,
}

/// The network confinement agent shell sessions are configured for.
///
/// One answer for the sandbox compiler, the workflow posture and `/security`.
/// [`SandboxNetworkMode`] is what the user asked for; this is what applies
/// once the filesystem mode and who set the network mode are taken into
/// account. Two consumers run `disabled` whatever this says: a shell session
/// whose egress broker could not start under the shipped default, and eval
/// cells and detached processes, which never hold a broker token.
#[derive(
	Clone, Copy, Debug, Deserialize, Serialize, Eq, PartialEq, strum::Display, strum::IntoStaticStr,
)]
#[serde(rename_all = "kebab-case")]
#[strum(serialize_all = "kebab-case")]
pub enum NetworkConfinement {
	/// Nothing confines the network: `open`, the sandbox `off` with a defaulted
	/// network mode or with an explicit `disabled` (no sandbox enforces it), or
	/// a requested sandbox that was not constructed.
	Unconfined,
	/// IP networking is denied.
	Disabled,
	/// Egress goes only through the session's policy-enforcing broker.
	Scoped,
}

omp_con::con_enum!(ExecSandboxMode);
omp_con::con_enum!(UnscopedWrites);
omp_con::con_enum!(EnvironmentInheritance);
omp_con::con_enum!(ReadMode);
omp_con::con_enum!(SandboxNetworkMode);

omp_con::var! {
	/// Choose the filesystem sandbox posture for agent commands. On by default; where the
	/// platform cannot construct it, commands run unsandboxed under `write` approval; a sandbox
	/// you set yourself fails instead.
	pub static SV_SANDBOX_MODE = sv_sandbox_mode: ExecSandboxMode {
		default: ExecSandboxMode::WorkspaceWrite,
		flags: archive,
	};
	/// Choose network access for sandboxed commands: scoped (default; HTTP(S) and SOCKS clients
	/// go through an egress broker that admits sv_sandbox_allow_domains and asks before a rerun
	/// for any other host, once or for the rest of the session), disabled, or open. While
	/// sv_sandbox_mode is off, only an explicitly set scoped applies (a network-only sandbox);
	/// disabled and open then confine nothing.
	pub static SV_SANDBOX_NETWORK_MODE = sv_sandbox_network_mode: SandboxNetworkMode {
		default: SandboxNetworkMode::Scoped,
		flags: archive,
	};
	/// Cap CPU cores available to one sandboxed command tree; 0 is unlimited.
	pub static SV_SANDBOX_CPU_CORES = sv_sandbox_cpu_cores: f64 {
		default: 0.0,
		validate: |_ctx, value| validate_cpu_cores(*value),
		flags: archive,
	};
	/// Cap resident memory for one sandboxed command tree; 0 is unlimited.
	pub static SV_SANDBOX_MEMORY_BYTES = sv_sandbox_memory_bytes: i64 {
		default: 0,
		validate: |_ctx, value| validate_non_negative(*value),
		flags: archive,
	};
	/// Cap live processes in one sandboxed command tree; 0 is unlimited.
	pub static SV_SANDBOX_PIDS = sv_sandbox_pids: u32 {
		default: 0,
		flags: archive,
	};
	/// Exact or leading wildcard domains allowed by scoped networking.
	pub static SV_SANDBOX_ALLOW_DOMAINS = sv_sandbox_allow_domains: Vec<Str> {
		default: Vec::new(),
		validate: |_ctx, values| validate_domains(values),
		flags: archive,
	};
	/// Domains denied before scoped allow rules. A deny beats every approval: a denied host is
	/// never offered for approval, once or for the session.
	pub static SV_SANDBOX_DENY_DOMAINS = sv_sandbox_deny_domains: Vec<Str> {
		default: Vec::new(),
		validate: |_ctx, values| validate_domains(values),
		flags: archive,
	};
	/// Most reruns one sandboxed command may take on network endpoints approved for the rest of
	/// the session. Each rerun follows the approval of a new host:port the command was refused,
	/// so a multi-host install (pip, cargo, Homebrew) finishes in one call; a once approval still
	/// ends the chain. At least 1.
	pub static SV_SANDBOX_NETWORK_SESSION_RERUNS = sv_sandbox_network_session_reruns: u32 {
		default: DEFAULT_NETWORK_SESSION_RERUNS,
		validate: |_ctx, value| validate_session_reruns(*value),
		flags: archive,
	};
	/// TCP ports allowed by scoped networking.
	pub static SV_SANDBOX_ALLOW_PORTS = sv_sandbox_allow_ports: Vec<u16> {
		default: vec![80, 443],
		validate: |_ctx, values| validate_ports(values),
		flags: archive,
	};
	/// Allow scoped networking to loopback addresses.
	pub static SV_SANDBOX_ALLOW_LOCALHOST = sv_sandbox_allow_localhost: bool {
		default: false,
		flags: archive,
	};
	/// Existing absolute Unix-domain socket paths allowed independently of IP networking.
	pub static SV_SANDBOX_ALLOW_UNIX_SOCKETS = sv_sandbox_allow_unix_sockets: Vec<Str> {
		default: Vec::new(),
		validate: |_ctx, values| validate_sockets(values),
		flags: archive,
	};
	/// Absolute paths that workspace-write mode may modify.
	pub static SV_SANDBOX_WRITABLE_ROOTS = sv_sandbox_writable_roots: Vec<Str> {
		default: Vec::new(),
		validate: |_ctx, values| validate_absolute_paths(values),
		flags: archive,
	};
	/// Choose how workspace-write handles writes outside configured roots.
	pub static SV_SANDBOX_UNSCOPED_WRITES = sv_sandbox_unscoped_writes: UnscopedWrites {
		default: UnscopedWrites::Deny,
		flags: archive,
	};
	/// Environment variable name globs withheld from external commands.
	pub static SV_SANDBOX_ENV_DENY = sv_sandbox_env_deny: Vec<Str> {
		default: default_env_deny(),
		validate: |_ctx, values| validate_env_patterns(values),
		flags: archive,
	};
	/// Choose the base environment inherited by child processes.
	pub static SV_SANDBOX_ENV_INHERIT = sv_sandbox_env_inherit: EnvironmentInheritance {
		default: EnvironmentInheritance::All,
		flags: archive,
	};
	/// Environment variable name globs retained before deny filtering.
	pub static SV_SANDBOX_ENV_INCLUDE_ONLY = sv_sandbox_env_include_only: Vec<Str> {
		default: Vec::new(),
		validate: |_ctx, values| validate_env_patterns(values),
		flags: archive,
	};
	/// Explicit child environment values applied after filtering.
	pub static SV_SANDBOX_ENV_SET = sv_sandbox_env_set: Kv {
		default: Kv::new(),
		validate: |_ctx, values| validate_string_map(values),
		flags: archive,
	};
	/// Do not grant workspace-write access to the platform temporary directory.
	pub static SV_SANDBOX_EXCLUDE_TMPDIR = sv_sandbox_exclude_tmpdir: bool {
		default: false,
		flags: archive,
	};
	/// Do not grant workspace-write access to `/tmp`.
	pub static SV_SANDBOX_EXCLUDE_SLASH_TMP = sv_sandbox_exclude_slash_tmp: bool {
		default: false,
		flags: archive,
	};
	/// Additional absolute paths made unreadable by the kernel sandbox. Other
	/// names (hard links) of a file in them are not fully covered: an external
	/// program can still use one that lies outside the writable places, or that
	/// is made while the program runs.
	pub static SV_SANDBOX_READ_DENY = sv_sandbox_read_deny: Vec<Str> {
		default: Vec::new(),
		validate: |_ctx, values| validate_absolute_paths(values),
		flags: archive,
	};
	/// Choose whether reads use host, workspace-only, or scoped roots.
	pub static SV_SANDBOX_READ_MODE = sv_sandbox_read_mode: ReadMode {
		default: ReadMode::Host,
		flags: archive,
	};
	/// Absolute paths readable in scoped mode.
	pub static SV_SANDBOX_READABLE_ROOTS = sv_sandbox_readable_roots: Vec<Str> {
		default: Vec::new(),
		validate: |_ctx, values| validate_absolute_paths(values),
		flags: archive,
	};
	/// Glob patterns denied when supported by the selected sandbox backend.
	pub static SV_SANDBOX_READ_DENY_GLOBS = sv_sandbox_read_deny_globs: Vec<Str> {
		default: Vec::new(),
		validate: |_ctx, values| validate_path_globs(values),
		flags: archive,
	};
	/// Additional absolute paths protected from writes.
	pub static SV_SANDBOX_WRITE_DENY = sv_sandbox_write_deny: Vec<Str> {
		default: Vec::new(),
		validate: |_ctx, values| validate_absolute_paths(values),
		flags: archive,
	};
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
/// User-facing sandbox configuration for agent command execution.
#[serde(default, deny_unknown_fields)]
pub struct SandboxSettings {
	/// Sandbox posture applied to agent command execution.
	pub mode:                  ExecSandboxMode,
	/// Network authority granted to sandboxed commands.
	pub network_mode:          SandboxNetworkMode,
	/// Whether the user set `network_mode` or it is the shipped default. A
	/// defaulted mode never sandboxes an explicit `sv_sandbox_mode off`.
	pub network_provenance:    Provenance,
	/// CPU-core ceiling for one sandboxed command tree; zero is unlimited.
	pub cpu_cores:             f64,
	/// Resident-memory ceiling for one sandboxed command tree; zero is
	/// unlimited.
	pub memory_bytes:          i64,
	/// Live-process ceiling for one sandboxed command tree; zero is unlimited.
	pub pids:                  u32,
	/// Exact or leading `*.` wildcard domain names allowed in scoped mode.
	pub allow_domains:         Vec<Str>,
	/// Domain names denied before scoped allow rules.
	pub deny_domains:          Vec<Str>,
	/// TCP ports allowed in scoped mode.
	pub allow_ports:           Vec<u16>,
	/// Most reruns one command may take on network endpoints approved for the
	/// session; at least 1.
	pub network_reruns:        u32,
	/// Whether scoped mode may connect to loopback addresses.
	pub allow_localhost:       bool,
	/// Existing absolute Unix-domain socket paths allowed independently of IP
	/// networking.
	pub allow_unix_sockets:    Vec<Str>,
	/// Additional absolute roots that workspace-write mode may modify.
	pub writable_roots:        Vec<Str>,
	/// Policy for writes outside configured roots in workspace-write mode.
	pub unscoped_writes:       UnscopedWrites,
	/// Exported environment variable name globs withheld from external commands.
	pub env_deny:              Vec<Str>,
	/// Base environment inherited by child processes.
	pub env_inherit:           EnvironmentInheritance,
	/// Environment variable name globs retained before deny filtering.
	pub env_include_only:      Vec<Str>,
	/// Explicit child environment values applied after filtering.
	pub env_set:               BTreeMap<Str, Str>,
	/// Whether workspace-write excludes the platform temporary directory.
	pub exclude_tmpdir:        bool,
	/// Whether workspace-write excludes `/tmp`.
	pub exclude_slash_tmp:     bool,
	/// Additional absolute paths hidden from sandboxed processes.
	pub read_deny:             Vec<Str>,
	/// Additional absolute roots available for reads in scoped mode.
	pub readable_roots:        Vec<Str>,
	/// Read authority posture for shell operations and sandboxed children.
	pub read_mode:             ReadMode,
	/// Denied path globs, rejected when the selected backend cannot enforce
	/// future matches.
	pub read_deny_globs:       Vec<Str>,
	/// Additional absolute paths protected from writes in both policy lanes.
	pub write_deny:            Vec<Str>,
	/// Absolute paths the session owner protects from sandboxed writes,
	/// wherever a sandbox spec is built and enforced, whether they exist yet or
	/// not: the operator grants store, the user extension root and the
	/// credential store files. The credential store files and the directory of
	/// the ADW runs are also denied to sandboxed reads
	/// (`is_read_protected_path`). Not a user convar. Skipped when empty so the
	/// policy digest of settings without protected paths is unchanged.
	/// Serialized lossily, so a path that is not valid UTF-8 still digests:
	/// only the daemon policy digest serializes settings, and enforcement reads
	/// the exact paths.
	#[serde(skip_serializing_if = "Vec::is_empty", serialize_with = "serialize_paths_lossy")]
	pub protected_write_paths: Vec<PathBuf>,
	/// Whether the user set any `sv_sandbox_*` convar, rather than leaving the
	/// shipped posture. A sandbox the user asked for that cannot be built is a
	/// hard error; the shipped default degrades to unsandboxed commands under
	/// approval.
	pub explicit:              bool,
	/// Whether the user's own settings say `sv_sandbox_mode off`. A project or a
	/// director that says so does not count: only the user may let commands run
	/// without a sandbox.
	#[serde(skip_serializing_if = "std::ops::Not::not")]
	pub off_by_user:           bool,
	/// What the user granted this session beyond these settings. Set by
	/// [`Self::widen`] only, never by a convar. Skipped when empty, so the
	/// policy digest of settings without a grant is unchanged, and never read
	/// from serialized settings.
	#[serde(skip_serializing_if = "SandboxGrant::is_empty", skip_deserializing)]
	pub grant:                 SandboxGrant,
	/// Whether the granted directories are the only ones that may be written:
	/// the settings themselves allow no write.
	#[serde(skip_serializing_if = "std::ops::Not::not", skip_deserializing)]
	pub grant_writes_only:     bool,
}

/// What a user granted one session beyond the sandbox settings.
///
/// The composition passes it in process memory to one private environment. No
/// convar, project file or wire message carries one.
#[derive(Clone, Debug, Default, Eq, PartialEq, serde::Serialize)]
pub struct SandboxGrant {
	/// Canonical directories that the session may write in. Each must still be
	/// the directory that its path names when the sandbox is built.
	#[serde(serialize_with = "serialize_paths_lossy")]
	pub write:   Vec<PathBuf>,
	/// Exact hosts, in lower case, each with one TCP port.
	pub network: Vec<(Str, u16)>,
	/// What a commit writes in the project's repository. A
	/// [`crate::git_access::GitHold`] must stand while the session lives.
	pub git:     Option<GitAccess>,
	/// Variables that lead a tool to its granted directory. They replace what
	/// the user's environment or settings say.
	pub env:     Vec<(Str, Str)>,
}

impl SandboxGrant {
	/// Whether the grant opens nothing.
	#[must_use]
	pub const fn is_empty(&self) -> bool {
		self.write.is_empty() && self.network.is_empty() && self.git.is_none()
	}
}

impl Default for SandboxSettings {
	fn default() -> Self {
		Self {
			mode:                  ExecSandboxMode::WorkspaceWrite,
			network_mode:          SandboxNetworkMode::Scoped,
			network_provenance:    Provenance::Default,
			cpu_cores:             0.0,
			memory_bytes:          0,
			pids:                  0,
			allow_domains:         Vec::new(),
			deny_domains:          Vec::new(),
			allow_ports:           vec![80, 443],
			network_reruns:        DEFAULT_NETWORK_SESSION_RERUNS,
			allow_localhost:       false,
			allow_unix_sockets:    Vec::new(),
			writable_roots:        Vec::new(),
			unscoped_writes:       UnscopedWrites::Deny,
			env_deny:              default_env_deny(),
			env_inherit:           EnvironmentInheritance::All,
			env_include_only:      Vec::new(),
			env_set:               BTreeMap::new(),
			exclude_tmpdir:        false,
			exclude_slash_tmp:     false,
			read_deny:             Vec::new(),
			readable_roots:        Vec::new(),
			read_mode:             ReadMode::Host,
			read_deny_globs:       Vec::new(),
			write_deny:            Vec::new(),
			protected_write_paths: Vec::new(),
			explicit:              false,
			off_by_user:           false,
			grant:                 SandboxGrant::default(),
			grant_writes_only:     false,
		}
	}
}
impl SandboxSettings {
	/// Reports whether child environment behavior matches the default policy.
	pub(crate) fn environment_policy_is_default(&self) -> bool {
		self.env_inherit == EnvironmentInheritance::All
			&& self.env_include_only.is_empty()
			&& self.env_set.is_empty()
			&& self
				.env_deny
				.iter()
				.map(Str::as_str)
				.eq(["*KEY*", "*SECRET*", "*TOKEN*"])
	}

	/// The network confinement these settings ask the sandbox compiler for.
	///
	/// `open` confines nothing. With `sv_sandbox_mode off`, only a `scoped`
	/// mode the user set compiles a network-only sandbox, and `disabled`
	/// confines nothing: the shipped `scoped` default does not turn an explicit
	/// `off` back into a sandbox, so hosts without a native backend keep
	/// running commands. Whether a requested sandbox was actually constructed
	/// is [`network_confinement`]'s business.
	pub(crate) const fn network_confinement(&self) -> NetworkConfinement {
		match (self.mode, self.network_mode, self.network_provenance) {
			(_, SandboxNetworkMode::Open, _) => NetworkConfinement::Unconfined,
			(ExecSandboxMode::Off, SandboxNetworkMode::Scoped, Provenance::Explicit) => {
				NetworkConfinement::Scoped
			},
			(ExecSandboxMode::Off, ..) => NetworkConfinement::Unconfined,
			(_, SandboxNetworkMode::Disabled, _) => NetworkConfinement::Disabled,
			(_, SandboxNetworkMode::Scoped, _) => NetworkConfinement::Scoped,
		}
	}
}

/// Reports the network confinement agent shell sessions are configured for
/// under `ctx`.
///
/// `sandbox` is the state [`SandboxState::probe`] reports for the same
/// context: a requested filesystem sandbox that was not constructed confines
/// nothing, network included. A probe starts no egress broker, so this cannot
/// see a broker that fails to start: such a session runs `disabled` (and says
/// so in its session note) while this reports `scoped`. Eval cells and
/// detached processes always run `disabled`.
#[must_use]
pub fn network_confinement(ctx: &Ctx, sandbox: SandboxState) -> NetworkConfinement {
	let settings = SandboxSettings::from_con(ctx);
	if settings.mode != ExecSandboxMode::Off && !sandbox.confines() {
		return NetworkConfinement::Unconfined;
	}
	settings.network_confinement()
}

impl SandboxSettings {
	/// Opens what the user granted, and nothing else.
	///
	/// Settings that forbid every write keep doing so outside the granted
	/// directories, and a disabled network opens for the granted endpoints
	/// alone. A deny rule of the user and omp's own protected paths still win.
	/// The sandbox becomes one that must be built: a host without one refuses
	/// the session instead of running it unconfined.
	pub(crate) fn widen(&mut self, grant: SandboxGrant) {
		if grant.is_empty() {
			return;
		}
		if (!grant.write.is_empty() || grant.git.is_some()) && self.mode == ExecSandboxMode::ReadOnly
		{
			self.mode = ExecSandboxMode::WorkspaceWrite;
			self.unscoped_writes = UnscopedWrites::Deny;
			self.grant_writes_only = true;
		}
		if !grant.network.is_empty() && self.network_confinement() == NetworkConfinement::Disabled {
			self.network_mode = SandboxNetworkMode::Scoped;
			self.network_provenance = Provenance::Explicit;
			self.allow_domains.clear();
			self.allow_localhost = false;
		}
		self.explicit = true;
		self.env_set.extend(grant.env.iter().cloned());
		self.grant = grant;
	}

	/// Resolves sandbox policy from the process control context.
	#[must_use]
	pub fn from_con(ctx: &Ctx) -> Self {
		Self {
			mode:                  SV_SANDBOX_MODE.get(ctx),
			network_mode:          SV_SANDBOX_NETWORK_MODE.get(ctx),
			network_provenance:    Provenance::of_convar(ctx, SV_SANDBOX_NETWORK_MODE.name()),
			cpu_cores:             SV_SANDBOX_CPU_CORES.get(ctx),
			memory_bytes:          SV_SANDBOX_MEMORY_BYTES.get(ctx),
			pids:                  SV_SANDBOX_PIDS.get(ctx),
			allow_domains:         SV_SANDBOX_ALLOW_DOMAINS.get(ctx),
			deny_domains:          SV_SANDBOX_DENY_DOMAINS.get(ctx),
			allow_ports:           SV_SANDBOX_ALLOW_PORTS.get(ctx),
			network_reruns:        SV_SANDBOX_NETWORK_SESSION_RERUNS.get(ctx),
			allow_localhost:       SV_SANDBOX_ALLOW_LOCALHOST.get(ctx),
			allow_unix_sockets:    SV_SANDBOX_ALLOW_UNIX_SOCKETS.get(ctx),
			writable_roots:        SV_SANDBOX_WRITABLE_ROOTS.get(ctx),
			unscoped_writes:       SV_SANDBOX_UNSCOPED_WRITES.get(ctx),
			env_deny:              SV_SANDBOX_ENV_DENY.get(ctx),
			env_inherit:           SV_SANDBOX_ENV_INHERIT.get(ctx),
			env_include_only:      SV_SANDBOX_ENV_INCLUDE_ONLY.get(ctx),
			env_set:               SV_SANDBOX_ENV_SET
				.get(ctx)
				.0
				.into_iter()
				.filter_map(|(key, value)| Some((key, Str::new(value.as_str()?))))
				.collect(),
			exclude_tmpdir:        SV_SANDBOX_EXCLUDE_TMPDIR.get(ctx),
			exclude_slash_tmp:     SV_SANDBOX_EXCLUDE_SLASH_TMP.get(ctx),
			read_deny:             SV_SANDBOX_READ_DENY.get(ctx),
			readable_roots:        SV_SANDBOX_READABLE_ROOTS.get(ctx),
			read_mode:             SV_SANDBOX_READ_MODE.get(ctx),
			read_deny_globs:       SV_SANDBOX_READ_DENY_GLOBS.get(ctx),
			write_deny:            SV_SANDBOX_WRITE_DENY.get(ctx),
			protected_write_paths: host_protected_write_paths(),
			explicit:              ctx
				.vars()
				.any(|var| var.name.starts_with("sv_sandbox_") && ctx.is_user_set(var.name)),
			grant:                 SandboxGrant::default(),
			grant_writes_only:     false,
			off_by_user:           ctx
				.user_value(SV_SANDBOX_MODE.name())
				.and_then(|value| ExecSandboxMode::from_value(&value))
				== Some(ExecSandboxMode::Off),
		}
	}
}

/// The files of the credential store inside a data directory: the database,
/// the SQLite sidecars it can leave beside it, and the local key file that
/// opens it (`<data>/credentials.key`, the database path with its extension
/// replaced; see `open_local_file_credential_store`). A key source that lives
/// elsewhere, such as the OS keychain, leaves the key file absent, which a
/// denial spells out all the same.
const CREDENTIAL_STORE_FILES: [&str; 5] = [
	"credentials.db",
	"credentials.db-wal",
	"credentials.db-shm",
	"credentials.db-journal",
	"credentials.key",
];

/// The credential store files inside `data_dir`, for the owner-protected set.
pub fn credential_store_paths(data_dir: &Path) -> Vec<PathBuf> {
	CREDENTIAL_STORE_FILES
		.iter()
		.map(|name| data_dir.join(name))
		.collect()
}

/// Whether `path` names one of the credential store files.
///
/// The sandbox refuses to let a command *read* these, not only write them: a
/// readable key opens every stored credential, so a read-only protection would
/// leave the secret itself open. The owner-protected set holds only locations
/// the owner chose, so matching the file name cannot catch an unrelated file.
pub fn is_credential_store_path(path: &Path) -> bool {
	path
		.file_name()
		.and_then(|name| name.to_str())
		.is_some_and(|name| CREDENTIAL_STORE_FILES.contains(&name))
}

/// Whether the sandbox refuses to let a command read `path` as well as write
/// it: the credential store files, and the directory of the ADW runs.
///
/// That directory holds the evidence stores (ADR 0053 D6-G13 item 11). Their
/// texts are unchecked, so they can hold a secret, and only the host opens
/// them. It is `<data>/adw/runs`, the spelling of [`runs_dir`], and as for the
/// credential files only locations that the owner chose are asked about.
pub fn is_read_protected_path(path: &Path) -> bool {
	is_credential_store_path(path) || is_runs_dir(path)
}

/// Whether `path` is spelled as the directory of the ADW runs.
pub fn is_runs_dir(path: &Path) -> bool {
	path.ends_with("adw/runs")
}

/// Directory under the data directory that holds the ratchet's host store
/// (ADR 0061). A sandboxed write there could forge an approval, so it is
/// protected.
pub const EVALGATE_STORE_DIR: &str = "evalgate";
/// Directory under the data directory that holds the owner socket. A sandboxed
/// process that reaches the socket could answer a waiting question, so it is
/// protected.
pub const OWNER_RUN_DIR: &str = "run";

/// Returns the same protected paths for both the launching process and its
/// envd.
///
/// Every location here is denied to sandboxed writes. The credential store
/// files and the directory of the ADW runs are also denied to sandboxed reads
/// (see [`is_read_protected_path`]).
pub fn protected_write_paths(data_dir: &Path, home: &Path) -> Vec<PathBuf> {
	let mut candidates = vec![data_dir.join("ext")];
	candidates.extend([
		data_dir.join(EVALGATE_STORE_DIR),
		data_dir.join(OWNER_RUN_DIR),
		data_dir.join("adw"),
		runs_dir(data_dir),
	]);
	candidates.extend(credential_store_paths(data_dir));
	// The config root holds `config.cfg`, the agent assets and the cfg scripts
	// (`~/.o2`, or `OMP_CONFIG_DIR`). The active profile directory sits under
	// it; both are named so each stays protected when a profile is selected
	// (ADR 0072 D5). The data directory is outside it by default.
	candidates.push(omp_core::dirs::config_dir(home));
	if let Ok(profile_dir) = omp_core::dirs::profile_config_dir(home) {
		candidates.push(profile_dir.join("agent/extensions"));
		candidates.push(profile_dir);
	}
	let mut paths = candidates
		.into_iter()
		.map(protected_spelling)
		.collect::<Vec<_>>();
	paths.sort_unstable();
	paths.dedup();
	paths
}

/// Serializes paths as strings. A path that is not valid UTF-8 serializes as
/// its lossy spelling, a NUL, and the hex of its exact bytes, so two distinct
/// invalid paths never share one digest input. Valid UTF-8 serializes
/// unchanged. Only the daemon policy digest serializes settings, and failing
/// there would take the session down; enforcement reads the exact [`PathBuf`]s.
fn serialize_paths_lossy<S: serde::Serializer>(
	paths: &[PathBuf],
	serializer: S,
) -> Result<S::Ok, S::Error> {
	serializer.collect_seq(paths.iter().map(|path| path_digest_spelling(path)))
}

fn path_digest_spelling(path: &Path) -> Cow<'_, str> {
	if let Some(text) = path.to_str() {
		return Cow::Borrowed(text);
	}
	let mut spelling = path.to_string_lossy().into_owned();
	spelling.push('\0');
	for byte in path.as_os_str().as_encoded_bytes() {
		// Writing to a `String` never fails.
		let _ = write!(spelling, "{byte:02x}");
	}
	Cow::Owned(spelling)
}

/// The canonical spelling of a protected location, or its absolute spelling
/// when no ancestor of it can be canonicalized.
pub(crate) fn protected_spelling(path: PathBuf) -> PathBuf {
	canonical_protected_location(&path)
		.unwrap_or_else(|_| std::path::absolute(&path).unwrap_or(path))
}

/// The protected write paths of this host, as the sandbox and the file tools
/// see them (ADR 0072 D5).
pub fn host_protected_write_paths() -> Vec<PathBuf> {
	protected_paths_for_host(
		omp_core::dirs::data_dir(None).ok().as_deref(),
		omp_core::dirs::home_dir().as_deref(),
	)
}

/// Without a home directory only the data directory's store can be protected
/// (its extension root and credential files), spelled like every other
/// protected path; without a data directory, nothing.
fn protected_paths_for_host(data_dir: Option<&Path>, home: Option<&Path>) -> Vec<PathBuf> {
	match (data_dir, home) {
		(Some(data_dir), Some(home)) => protected_write_paths(data_dir, home),
		(Some(data_dir), None) => {
			let mut paths = std::iter::once(data_dir.join("ext"))
				.chain([
					data_dir.join(EVALGATE_STORE_DIR),
					data_dir.join(OWNER_RUN_DIR),
					data_dir.join("adw"),
					runs_dir(data_dir),
				])
				.chain(credential_store_paths(data_dir))
				.map(protected_spelling)
				.collect::<Vec<_>>();
			paths.sort_unstable();
			paths.dedup();
			paths
		},
		(None, _) => Vec::new(),
	}
}

/// Canonicalizes a protected path even if its final components do not exist.
pub fn canonical_protected_location(path: &Path) -> io::Result<PathBuf> {
	let absolute = std::path::absolute(path)?;
	let mut probe = absolute.as_path();
	let mut missing = Vec::new();
	loop {
		match fs::canonicalize(probe) {
			Ok(mut canonical) => {
				for component in missing.into_iter().rev() {
					canonical.push(component);
				}
				return Ok(canonical);
			},
			Err(source) if source.kind() == io::ErrorKind::NotFound => {
				let name = probe.file_name().ok_or(source)?;
				missing.push(name.to_os_string());
				probe = probe.parent().ok_or_else(|| {
					io::Error::new(io::ErrorKind::NotFound, "protected path has no existing ancestor")
				})?;
			},
			Err(source) => return Err(source),
		}
	}
}

/// A file-tool write refused because its target is, or sits under, a
/// protected write path (ADR 0072 D5).
#[derive(Debug, thiserror::Error)]
pub enum ProtectedWriteError {
	/// The target resolves into a protected location.
	#[error("{} is inside the protected location {}", target.display(), protected.display())]
	Protected {
		/// The canonical target.
		target:    PathBuf,
		/// The protected location that contains it.
		protected: PathBuf,
	},
	/// The target is a protected location, holds one or lies in one, and would
	/// get another name, which the protection does not know.
	#[error("{} has to keep its name, because {} is protected by its name", target.display(), protected.display())]
	KeepsName {
		/// The entry to move, link or remove.
		target:    PathBuf,
		/// The protected location.
		protected: PathBuf,
	},
	/// The target has no canonical spelling, so it cannot be shown to lie
	/// outside every protected location.
	#[error("cannot resolve the write target {}", target.display())]
	Unresolved {
		/// The target as given.
		target: PathBuf,
		/// Why it could not be resolved.
		#[source]
		source: io::Error,
	},
}

/// Refuses a write whose target is, or sits under, one of `protected`.
///
/// Both sides are compared canonically, through the deepest existing folder,
/// so a symbolic link, a `..` spelling or a protected location created after
/// the list was built cannot hide the target. Paths are compared by
/// component, never as string prefixes: `config-sibling` is not under
/// `config`. On macOS and Windows, names that differ only in case or
/// normalization count as the same name. The check and the write are separate
/// steps, so a link swapped in between them is not caught.
///
/// # Errors
///
/// [`ProtectedWriteError::Protected`] when the target is inside a protected
/// location, and [`ProtectedWriteError::Unresolved`] when the target cannot
/// be resolved: an unresolvable target is refused, not admitted.
pub fn refuse_protected_write(
	target: &Path,
	protected: &[PathBuf],
) -> Result<(), ProtectedWriteError> {
	if protected.is_empty() {
		return Ok(());
	}
	let canonical = canonical_protected_location(target)
		.map_err(|source| ProtectedWriteError::Unresolved { target: target.to_path_buf(), source })?;
	let stored = on_disk(&canonical).into_owned();
	for location in protected {
		let location = protected_spelling(location.clone());
		if lies_within(&stored, &on_disk(&location)) {
			return Err(ProtectedWriteError::Protected { target: canonical, protected: location });
		}
	}
	Ok(())
}

/// Refuses to give the entry at `source` another name when that takes something
/// out of a rule that goes by name.
///
/// That is so when `source` is an existing location of `above` or a directory
/// above one, or lies in a location of `within`. A link at `source` itself is
/// the entry, not what it leads to.
///
/// # Errors
///
/// As [`refuse_protected_write`].
pub fn refuse_protected_move(
	source: &Path,
	above: &[PathBuf],
	within: &[PathBuf],
) -> Result<(), ProtectedWriteError> {
	if above.is_empty() && within.is_empty() {
		return Ok(());
	}
	let entry = match (source.parent(), source.file_name()) {
		(Some(parent), Some(name)) => canonical_protected_location(parent).map(|at| at.join(name)),
		_ => canonical_protected_location(source),
	}
	.map_err(|error| ProtectedWriteError::Unresolved {
		target: source.to_path_buf(),
		source: error,
	})?;
	let entry = on_disk(&entry).into_owned();
	// A location that is itself a link keeps its name too: without the link the
	// rule finds nothing.
	let standing = |location: &PathBuf| {
		let link = fs::symlink_metadata(location)
			.is_ok_and(|status| status.is_symlink())
			.then(|| {
				Some(
					fs::canonicalize(location.parent()?)
						.ok()?
						.join(location.file_name()?),
				)
			})
			.flatten();
		fs::canonicalize(location).ok().into_iter().chain(link)
	};
	let refused = above
		.iter()
		.chain(within)
		.flat_map(standing)
		.find(|location| lies_within(location, &entry))
		.or_else(|| {
			within
				.iter()
				.flat_map(standing)
				.find(|location| lies_within(&entry, location))
		});
	match refused {
		Some(protected) => Err(ProtectedWriteError::KeepsName { target: entry, protected }),
		None => Ok(()),
	}
}

fn validation_error(message: &'static str) -> Str {
	Str::new_static(message)
}

fn validate_absolute_paths(values: &[Str]) -> Result<(), Str> {
	if values
		.iter()
		.all(|value| Path::new(value.as_str()).is_absolute())
	{
		Ok(())
	} else {
		Err(validation_error("paths must be absolute"))
	}
}

fn validate_sockets(values: &[Str]) -> Result<(), Str> {
	if values
		.iter()
		.all(|value| is_existing_unix_socket(Path::new(value.as_str())))
	{
		Ok(())
	} else {
		Err(validation_error("Unix socket paths must name existing sockets"))
	}
}

/// Reruns a command may take on network endpoints approved for the session,
/// unless `sv_sandbox_network_session_reruns` says otherwise: enough for the
/// common multi-host toolchains (pip, cargo and go reach two hosts, Homebrew
/// three) while bounding how often a command's earlier side effects repeat.
const DEFAULT_NETWORK_SESSION_RERUNS: u32 = 4;

/// Rejects a rerun bound below one: the first approval always reruns, so a
/// bound of zero could not be honoured.
fn validate_session_reruns(value: u32) -> Result<(), Str> {
	if value == 0 {
		Err(validation_error("a session-approved network endpoint reruns at least once"))
	} else {
		Ok(())
	}
}

fn validate_ports(values: &[u16]) -> Result<(), Str> {
	if values.contains(&0) {
		Err(validation_error("port zero is invalid"))
	} else {
		Ok(())
	}
}

/// Rejects a CPU ceiling the sandbox layer would refuse anyway.
///
/// Catching it here means a bad `sv_sandbox_cpu_cores` fails when it is set,
/// not on the first command that tries to run under it.
fn validate_cpu_cores(value: f64) -> Result<(), Str> {
	if value == 0.0 || (value.is_finite() && value > 0.0) {
		Ok(())
	} else {
		Err(validation_error("cpu core ceiling must be positive and finite, or 0 for unlimited"))
	}
}

/// Rejects a negative byte ceiling before it reaches the sandbox layer.
fn validate_non_negative(value: i64) -> Result<(), Str> {
	if value >= 0 {
		Ok(())
	} else {
		Err(validation_error("byte ceiling must not be negative; use 0 for unlimited"))
	}
}

fn validate_domains(values: &[Str]) -> Result<(), Str> {
	if values
		.iter()
		.all(|value| valid_domain_pattern(value.as_str()))
	{
		Ok(())
	} else {
		Err(validation_error("invalid domain pattern"))
	}
}

fn validate_env_patterns(values: &[Str]) -> Result<(), Str> {
	if values
		.iter()
		.all(|value| omp_sandbox::validate_env_pattern(value.as_str()).is_ok())
	{
		Ok(())
	} else {
		Err(validation_error("invalid environment pattern"))
	}
}

fn validate_path_globs(values: &[Str]) -> Result<(), Str> {
	if values
		.iter()
		.all(|value| globset::Glob::new(value.as_str()).is_ok())
	{
		Ok(())
	} else {
		Err(validation_error("invalid path glob"))
	}
}

fn validate_string_map(values: &Kv) -> Result<(), Str> {
	if values
		.iter()
		.all(|(_, value)| matches!(value, Value::Str(_)))
	{
		Ok(())
	} else {
		Err(validation_error("environment values must be strings"))
	}
}

fn default_env_deny() -> Vec<Str> {
	["*KEY*", "*SECRET*", "*TOKEN*"]
		.into_iter()
		.map(Str::new_static)
		.collect()
}
fn valid_domain_pattern(pattern: &str) -> bool {
	valid_domain_name(pattern.strip_prefix("*.").unwrap_or(pattern))
}

/// Whether `domain` is a plain DNS name: dot-separated labels of ASCII
/// letters, digits and hyphens, each 1 to 63 bytes long.
pub(crate) fn valid_domain_name(domain: &str) -> bool {
	!domain.is_empty()
		&& domain.split('.').all(|label| {
			!label.is_empty()
				&& label.len() <= 63
				&& label
					.bytes()
					.all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
		})
}
fn is_existing_unix_socket(path: &Path) -> bool {
	if !path.is_absolute() {
		return false;
	}
	#[cfg(unix)]
	{
		use std::os::unix::fs::FileTypeExt as _;
		std::fs::metadata(path).is_ok_and(|metadata| metadata.file_type().is_socket())
	}
	#[cfg(not(unix))]
	{
		path.exists()
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	#[test]
	fn a_nonfinite_cpu_ceiling_is_refused_when_set() {
		let ctx = Ctx::new();

		assert!(
			SV_SANDBOX_CPU_CORES.set(&ctx, f64::NAN).is_err(),
			"an unrepresentable ceiling must fail at the setting, not at the first command"
		);
	}

	#[test]
	fn a_negative_cpu_ceiling_is_refused_when_set() {
		let ctx = Ctx::new();

		assert!(SV_SANDBOX_CPU_CORES.set(&ctx, -1.0).is_err());
	}

	#[test]
	fn zero_means_unlimited_rather_than_invalid() {
		let ctx = Ctx::new();

		assert!(
			SV_SANDBOX_CPU_CORES.set(&ctx, 0.0).is_ok(),
			"zero is the documented spelling of `no ceiling`"
		);
		assert!(SV_SANDBOX_MEMORY_BYTES.set(&ctx, 0).is_ok());
	}

	#[test]
	fn a_negative_byte_ceiling_is_refused_when_set() {
		let ctx = Ctx::new();

		assert!(SV_SANDBOX_MEMORY_BYTES.set(&ctx, -1).is_err());
	}

	#[test]
	fn configured_ceilings_reach_resolved_settings() {
		let ctx = Ctx::new();
		SV_SANDBOX_CPU_CORES.set(&ctx, 2.5).expect("valid ceiling");
		SV_SANDBOX_MEMORY_BYTES
			.set(&ctx, 1 << 30)
			.expect("valid ceiling");
		SV_SANDBOX_PIDS.set(&ctx, 64).expect("valid ceiling");

		let settings = SandboxSettings::from_con(&ctx);

		assert_eq!(settings.cpu_cores, 2.5);
		assert_eq!(settings.memory_bytes, 1 << 30);
		assert_eq!(settings.pids, 64);
	}

	#[test]
	fn default_sandbox_is_workspace_write_with_scoped_network() {
		let settings = SandboxSettings::from_con(&Ctx::new());
		// Host-protected paths come from the machine, not the convars; the rest
		// is the shipped posture.
		let posture = SandboxSettings { protected_write_paths: Vec::new(), ..settings.clone() };
		assert_eq!(posture, SandboxSettings::default());
		assert_eq!(settings.mode, ExecSandboxMode::WorkspaceWrite);
		assert_eq!(ExecSandboxMode::default(), ExecSandboxMode::WorkspaceWrite);
		assert_eq!(settings.network_mode, SandboxNetworkMode::Scoped);
		assert_eq!(SandboxNetworkMode::default(), SandboxNetworkMode::Scoped);
		assert_eq!(settings.network_provenance, Provenance::Default);
		assert_eq!(settings.network_confinement(), NetworkConfinement::Scoped);
		assert!(!settings.explicit, "an untouched sandbox is the shipped default, not a user choice");
		assert_eq!(
			SV_SANDBOX_MODE.get(&Ctx::new()),
			ExecSandboxMode::WorkspaceWrite,
			"the convar default is the shipped posture"
		);
		assert_eq!(
			SV_SANDBOX_NETWORK_MODE.get(&Ctx::new()),
			SandboxNetworkMode::Scoped,
			"the convar default is the shipped network posture"
		);
	}

	#[test]
	fn an_explicit_off_survives_the_default_flip() {
		let ctx = Ctx::new();
		SV_SANDBOX_MODE
			.set(&ctx, ExecSandboxMode::Off)
			.expect("set mode");
		let settings = SandboxSettings::from_con(&ctx);
		assert_eq!(settings.mode, ExecSandboxMode::Off);
		assert!(settings.explicit);
		// The shipped `scoped` network does not sandbox an explicit `off`.
		assert_eq!(settings.network_provenance, Provenance::Default);
		assert_eq!(settings.network_confinement(), NetworkConfinement::Unconfined);
		assert_eq!(network_confinement(&ctx, SandboxState::Off), NetworkConfinement::Unconfined);
	}

	#[test]
	fn network_confinement_follows_mode_and_provenance() {
		let settings = |mode, network_mode, network_provenance| SandboxSettings {
			mode,
			network_mode,
			network_provenance,
			..SandboxSettings::default()
		};
		let cases = [
			(
				ExecSandboxMode::Off,
				SandboxNetworkMode::Scoped,
				Provenance::Default,
				NetworkConfinement::Unconfined,
			),
			(
				ExecSandboxMode::Off,
				SandboxNetworkMode::Scoped,
				Provenance::Explicit,
				NetworkConfinement::Scoped,
			),
			(
				ExecSandboxMode::Off,
				SandboxNetworkMode::Disabled,
				Provenance::Explicit,
				NetworkConfinement::Unconfined,
			),
			(
				ExecSandboxMode::Off,
				SandboxNetworkMode::Open,
				Provenance::Explicit,
				NetworkConfinement::Unconfined,
			),
			(
				ExecSandboxMode::WorkspaceWrite,
				SandboxNetworkMode::Scoped,
				Provenance::Default,
				NetworkConfinement::Scoped,
			),
			(
				ExecSandboxMode::WorkspaceWrite,
				SandboxNetworkMode::Open,
				Provenance::Explicit,
				NetworkConfinement::Unconfined,
			),
			(
				ExecSandboxMode::ReadOnly,
				SandboxNetworkMode::Disabled,
				Provenance::Explicit,
				NetworkConfinement::Disabled,
			),
			(
				ExecSandboxMode::ReadOnly,
				SandboxNetworkMode::Scoped,
				Provenance::Explicit,
				NetworkConfinement::Scoped,
			),
		];
		for (mode, network, provenance, expected) in cases {
			assert_eq!(
				settings(mode, network, provenance).network_confinement(),
				expected,
				"{mode} with {provenance} {network}"
			);
		}

		let ctx = Ctx::new();
		SV_SANDBOX_MODE
			.set(&ctx, ExecSandboxMode::Off)
			.expect("set mode");
		SV_SANDBOX_NETWORK_MODE
			.set(&ctx, SandboxNetworkMode::Scoped)
			.expect("set network");
		let explicit = SandboxSettings::from_con(&ctx);
		assert_eq!(explicit.network_provenance, Provenance::Explicit);
		assert_eq!(explicit.network_confinement(), NetworkConfinement::Scoped);
		// A probe never compiles mode `off`; the explicit network-only sandbox
		// still confines.
		assert_eq!(network_confinement(&ctx, SandboxState::Off), NetworkConfinement::Scoped);
	}

	#[test]
	fn a_requested_sandbox_that_was_not_constructed_confines_no_network() {
		let ctx = Ctx::new();
		assert_eq!(network_confinement(&ctx, SandboxState::Active), NetworkConfinement::Scoped);
		for cause in [
			crate::admission::SandboxUnavailable::UnsupportedHost,
			crate::admission::SandboxUnavailable::BackendUnavailable,
			crate::admission::SandboxUnavailable::PolicyRejected,
		] {
			assert_eq!(
				network_confinement(&ctx, SandboxState::Unavailable { cause }),
				NetworkConfinement::Unconfined
			);
		}
		SV_SANDBOX_NETWORK_MODE
			.set(&ctx, SandboxNetworkMode::Disabled)
			.expect("set network");
		assert_eq!(network_confinement(&ctx, SandboxState::Active), NetworkConfinement::Disabled);
	}

	#[test]
	fn any_sandbox_convar_the_user_sets_makes_the_sandbox_explicit() {
		let ctx = Ctx::new();
		SV_SANDBOX_ALLOW_LOCALHOST
			.set(&ctx, true)
			.expect("set localhost");
		assert!(SandboxSettings::from_con(&ctx).explicit);
	}

	/// Only the value in the user's own layers counts, not the one in force.
	#[test]
	fn a_sandbox_that_another_layer_turned_off_is_not_off_by_the_user() {
		let ctx = Ctx::new();
		assert!(!SandboxSettings::from_con(&ctx).off_by_user, "the shipped default");
		let off = [(Str::new_static("sv_sandbox_mode"), ExecSandboxMode::Off.into_value())];
		ctx.push_layer(Str::new_static("director"), &off);
		SV_SANDBOX_MODE
			.set(&ctx, ExecSandboxMode::WorkspaceWrite)
			.expect("the user asks for a sandbox");
		let settings = SandboxSettings::from_con(&ctx);
		assert_eq!(settings.mode, ExecSandboxMode::Off, "the director covers the user's value");
		assert!(ctx.is_user_set("sv_sandbox_mode"));
		assert!(!settings.off_by_user);

		SV_SANDBOX_MODE
			.set(&ctx, ExecSandboxMode::Off)
			.expect("the user turns it off");
		assert!(SandboxSettings::from_con(&ctx).off_by_user);
	}

	#[test]
	fn configured_sandbox_convars_project() {
		let ctx = Ctx::new();
		SV_SANDBOX_MODE
			.set(&ctx, ExecSandboxMode::WorkspaceWrite)
			.expect("set mode");
		SV_SANDBOX_NETWORK_MODE
			.set(&ctx, SandboxNetworkMode::Scoped)
			.expect("set network");
		SV_SANDBOX_ALLOW_DOMAINS
			.set(&ctx, vec![Str::new_static("*.example.com")])
			.expect("set domains");
		SV_SANDBOX_ENV_SET
			.set(&ctx, Kv(vec![(Str::new_static("OMP_TEST"), Value::Str(Str::new_static("yes")))]))
			.expect("set env");
		let settings = SandboxSettings::from_con(&ctx);
		assert_eq!(settings.mode, ExecSandboxMode::WorkspaceWrite);
		assert_eq!(settings.network_mode, SandboxNetworkMode::Scoped);
		assert_eq!(settings.allow_domains, vec![Str::new_static("*.example.com")]);
		assert_eq!(settings.env_set.get("OMP_TEST").map(Str::as_str), Some("yes"));
	}

	#[test]
	fn network_session_reruns_default_to_four_and_project_a_set_bound() {
		assert_eq!(SandboxSettings::default().network_reruns, 4);
		let ctx = Ctx::new();
		assert_eq!(SandboxSettings::from_con(&ctx).network_reruns, 4);
		assert!(
			SV_SANDBOX_NETWORK_SESSION_RERUNS.set(&ctx, 0).is_err(),
			"the first approval always reruns, so zero cannot be honoured"
		);
		SV_SANDBOX_NETWORK_SESSION_RERUNS
			.set(&ctx, 2)
			.expect("valid bound");
		let settings = SandboxSettings::from_con(&ctx);
		assert_eq!(settings.network_reruns, 2);
		assert!(settings.explicit, "the bound is a sandbox setting the user chose");
	}

	#[test]
	fn sandbox_convars_reject_invalid_policy_values() {
		let ctx = Ctx::new();
		assert!(
			SV_SANDBOX_WRITABLE_ROOTS
				.set(&ctx, vec![Str::new_static("relative/path")])
				.is_err()
		);
		assert!(
			SV_SANDBOX_ENV_INCLUDE_ONLY
				.set(&ctx, vec![Str::new_static("[")])
				.is_err()
		);
	}

	/// The protected locations are the canonical data-directory store and user
	/// extension root, so a spelling through a link cannot dodge the sandbox
	/// deny.
	#[cfg(unix)]
	#[test]
	fn protected_write_paths_are_the_canonical_store_and_extension_root() {
		use std::os::unix::fs::symlink;

		let tree = tempfile::tempdir().expect("tree");
		let real = fs::canonicalize(tree.path()).expect("canonical tree");
		fs::create_dir_all(real.join("data-real")).expect("data directory");
		fs::create_dir_all(real.join("home-real")).expect("home directory");
		symlink(real.join("data-real"), real.join("data")).expect("data link");
		symlink(real.join("home-real"), real.join("home")).expect("home link");

		// Both roots are handed over through links, as a launcher might receive them.
		let data_dir = real.join("data");
		let home = real.join("home");
		let extension_root = omp_core::dirs::profile_config_dir(&home)
			.expect("profile config root")
			.join("agent/extensions");
		// `<home>/.o2/agent/extensions`, unless a config override moved the root away.
		let canonical_extension_root = match extension_root.strip_prefix(&home) {
			Ok(inside) => real.join("home-real").join(inside),
			Err(_) => extension_root,
		};
		// The config root and the active profile directory are protected too.
		let canonical_under_home = |path: PathBuf| match path.strip_prefix(&home) {
			Ok(inside) => real.join("home-real").join(inside),
			Err(_) => path,
		};
		let config_root = canonical_under_home(omp_core::dirs::config_dir(&home));
		let profile_dir = canonical_under_home(
			omp_core::dirs::profile_config_dir(&home).expect("profile config root"),
		);
		let mut expected = vec![
			real.join("data-real/ext"),
			real.join("data-real").join(EVALGATE_STORE_DIR),
			real.join("data-real").join(OWNER_RUN_DIR),
			real.join("data-real/adw"),
			real.join("data-real/adw/runs"),
			canonical_extension_root,
			config_root,
			profile_dir,
		];
		expected.extend(credential_store_paths(&real.join("data-real")));
		expected.sort_unstable();
		expected.dedup();

		assert_eq!(protected_write_paths(&data_dir, &home), expected);
	}

	/// A write is refused at or under a protected location, through a folder
	/// link too, but not in a sibling whose name shares the prefix; a target
	/// that cannot be resolved is refused (ADR 0072 D5).
	#[cfg(unix)]
	/// Another name is refused for a location, for what is above one, and for
	/// what lies in one that must not be read; anything else may move.
	#[cfg(unix)]
	#[test]
	fn only_what_a_rule_knows_by_name_has_to_keep_it() {
		let tree = tempfile::tempdir().expect("tree");
		let real = fs::canonicalize(tree.path()).expect("canonical tree");
		for directory in ["a/git/hooks", "b/secret/deep", "c/deep"] {
			fs::create_dir_all(real.join(directory)).expect("directories");
		}
		std::os::unix::fs::symlink(real.join("b/secret"), real.join("link")).expect("link");
		let above = [real.join("a/git"), real.join("c/missing")];
		let within = [real.join("b/secret")];
		let refused = |path: &str| {
			matches!(
				refuse_protected_move(&real.join(path), &above, &within),
				Err(ProtectedWriteError::KeepsName { .. })
			)
		};
		for path in ["a", "a/git", "b", "b/secret", "b/secret/deep", "link/deep"] {
			assert!(refused(path), "{path} may move");
		}
		for path in ["a/git/hooks", "c", "c/deep", "link", "nothing"] {
			assert!(!refused(path), "{path} may not move");
		}
	}

	#[test]
	fn protected_writes_are_refused_by_component_and_through_links() {
		let tree = tempfile::tempdir().expect("tree");
		let real = fs::canonicalize(tree.path()).expect("canonical tree");
		let protected = real.join("config");
		fs::create_dir(&protected).expect("protected folder");
		fs::create_dir(real.join("config-sibling")).expect("sibling folder");
		std::os::unix::fs::symlink(&protected, real.join("alias")).expect("folder link");
		let list = [protected.clone()];
		for target in [
			protected.clone(),
			protected.join("new/config.cfg"),
			real.join("alias/config.cfg"),
			real.join("config-sibling/../config/config.cfg"),
		] {
			assert!(
				matches!(
					refuse_protected_write(&target, &list),
					Err(ProtectedWriteError::Protected { .. })
				),
				"{target:?} was not refused"
			);
		}
		assert!(matches!(
			refuse_protected_write(&real.join("missing/../config/config.cfg"), &list),
			Err(ProtectedWriteError::Unresolved { .. })
		));
		refuse_protected_write(&real.join("config-sibling/config.cfg"), &list)
			.expect("a sibling stays writable");
		refuse_protected_write(&protected.join("config.cfg"), &[]).expect("nothing is protected");
	}

	/// The file system opens a protected location under more names than its own,
	/// also one that does not exist yet.
	#[cfg(target_os = "macos")]
	#[test]
	fn protected_writes_are_refused_under_every_name_the_volume_accepts() {
		let tree = tempfile::tempdir().expect("tree");
		let real = fs::canonicalize(tree.path()).expect("canonical tree");
		fs::create_dir(real.join("ext")).expect("existing location");
		let list = [real.join("ext"), real.join("adw"), real.join("credentials.key")];
		let data_volume =
			Path::new("/System/Volumes/Data").join(real.strip_prefix("/").expect("an absolute path"));
		for root in [&real, &data_volume] {
			for name in
				["ext/a", "EXT/a", "adw/a", "ADW/a", "Credentials.KEY", "credential\u{17f}.key"]
			{
				let target = root.join(name);
				assert!(
					matches!(
						refuse_protected_write(&target, &list),
						Err(ProtectedWriteError::Protected { .. })
					),
					"{target:?} was not refused"
				);
			}
			refuse_protected_write(&root.join("EXTRA/a"), &list).expect("another name stays writable");
		}
	}

	/// The config root (`config.cfg`, agent assets, cfg scripts) is a protected
	/// write path with or without a data directory override, so sandboxed shell
	/// writes and the file tools both see it as protected (ADR 0072 D5).
	#[cfg(unix)]
	#[test]
	fn the_config_root_is_a_protected_write_path() {
		let tree = tempfile::tempdir().expect("tree");
		let real = fs::canonicalize(tree.path()).expect("canonical tree");
		let home = real.join("home");
		let data_dir = real.join("data");
		let protected = protected_write_paths(&data_dir, &home);
		let config_root = protected_spelling(omp_core::dirs::config_dir(&home));
		assert!(protected.contains(&config_root), "{protected:?} lacks {config_root:?}");
		// It is a directory above the extension root, not a sibling of it.
		assert!(
			protected
				.iter()
				.any(|path| path != &config_root && path.starts_with(&config_root)),
			"the extension root sits under the config root: {protected:?}"
		);
	}

	/// Two spellings of one location collapse to a single protected path.
	#[cfg(unix)]
	#[test]
	fn protected_write_paths_deduplicate_one_location() {
		use std::os::unix::fs::symlink;

		let tree = tempfile::tempdir().expect("tree");
		let real = fs::canonicalize(tree.path()).expect("canonical tree");
		let data_dir = real.join("data");
		let home = real.join("home");
		let extension_root = omp_core::dirs::profile_config_dir(&home)
			.expect("profile config root")
			.join("agent/extensions");
		if !extension_root.starts_with(&real) {
			eprintln!("skip: a config override places the extension root outside the test tree");
			return;
		}
		fs::create_dir_all(&extension_root).expect("extension root");
		fs::create_dir_all(&data_dir).expect("data directory");
		// The store resolves to the extension root, so both candidates name it.
		symlink(&extension_root, data_dir.join("ext")).expect("store link");

		// The config root contains the extension root, so it is one more entry.
		let mut expected = vec![extension_root, omp_core::dirs::config_dir(&home)];
		expected.extend(credential_store_paths(&data_dir));
		expected.extend([
			data_dir.join(EVALGATE_STORE_DIR),
			data_dir.join(OWNER_RUN_DIR),
			data_dir.join("adw"),
			data_dir.join("adw/runs"),
		]);
		expected.sort_unstable();
		assert_eq!(protected_write_paths(&data_dir, &home), expected);
	}

	/// Without a home directory only the data directory's store is protected
	/// (extension root and credential files), and it is canonical like the
	/// store of every other host.
	#[cfg(unix)]
	#[test]
	fn host_protected_paths_without_a_home_keep_the_canonical_store() {
		use std::os::unix::fs::symlink;

		let tree = tempfile::tempdir().expect("tree");
		let real = fs::canonicalize(tree.path()).expect("canonical tree");
		fs::create_dir(real.join("data-real")).expect("data directory");
		symlink(real.join("data-real"), real.join("data")).expect("data link");
		let data_dir = real.join("data");

		let mut expected = vec![
			real.join("data-real/ext"),
			real.join("data-real").join(EVALGATE_STORE_DIR),
			real.join("data-real").join(OWNER_RUN_DIR),
			real.join("data-real/adw"),
			real.join("data-real/adw/runs"),
		];
		expected.extend(credential_store_paths(&real.join("data-real")));
		expected.sort_unstable();
		assert_eq!(protected_paths_for_host(Some(data_dir.as_path()), None), expected);
		assert!(
			protected_paths_for_host(None, Some(real.as_path())).is_empty(),
			"a host without a data directory protects nothing"
		);
	}

	/// Exactly the database, its SQLite sidecars and the local key file are
	/// credential store files; the grants store and any other file are not, so
	/// the read deny cannot reach them.
	#[test]
	fn only_the_credential_store_files_are_read_protected() {
		let data = Path::new("/srv/omp");
		for path in credential_store_paths(data) {
			assert!(is_credential_store_path(&path), "{} is a credential file", path.display());
			assert_eq!(path.parent(), Some(data));
		}
		assert_eq!(credential_store_paths(data).len(), 5);
		for other in [
			"/srv/omp/ext/grants.toml",
			"/srv/omp/ext",
			"/srv/omp/credentials",
			"/srv/omp/credentials.key.bak",
			"/srv/omp/credentials.txt",
			"/",
		] {
			assert!(!is_credential_store_path(Path::new(other)), "{other} is not a credential file");
		}
	}

	/// The directory of the ADW runs is read-protected as well, by its whole
	/// spelling: neither its parent nor another `runs` is.
	#[test]
	fn the_adw_runs_are_read_protected_and_their_neighbours_are_not() {
		assert!(is_read_protected_path(&runs_dir(Path::new("/srv/omp"))));
		assert!(is_read_protected_path(Path::new("/srv/omp/credentials.key")));
		for other in ["/srv/omp/adw", "/srv/omp/adw/delegated", "/srv/omp/runs", "/srv/omp/xadw/runs"]
		{
			assert!(!is_read_protected_path(Path::new(other)), "{other} is not read-protected");
		}
	}

	/// Settings without protected paths serialize exactly as before the field
	/// existed, so the daemon policy digest of such a posture is unchanged; the
	/// field defaults when absent and round-trips when set.
	#[test]
	fn empty_protected_write_paths_stay_out_of_serialized_settings() {
		let plain = serde_json::to_value(SandboxSettings::default()).expect("settings JSON");
		assert!(
			plain.get("protected_write_paths").is_none(),
			"empty protected paths changed the serialized settings: {plain}"
		);
		let restored: SandboxSettings =
			serde_json::from_value(plain).expect("settings without the field");
		assert_eq!(restored, SandboxSettings::default());

		let protected = SandboxSettings {
			protected_write_paths: vec![PathBuf::from("/srv/grants")],
			..SandboxSettings::default()
		};
		let value = serde_json::to_value(&protected).expect("settings JSON");
		assert_eq!(value["protected_write_paths"], serde_json::json!(["/srv/grants"]));
		assert_eq!(serde_json::from_value::<SandboxSettings>(value).expect("round trip"), protected);
	}

	/// A protected path that is not valid UTF-8 serializes as its lossy spelling
	/// plus the hex of its bytes, so the daemon policy digest never fails on it
	/// and distinct invalid paths stay distinct; the in-memory path stays exact.
	#[cfg(unix)]
	#[test]
	fn non_utf8_protected_write_paths_serialize_lossily() {
		use std::{ffi::OsStr, os::unix::ffi::OsStrExt as _};

		let exact = PathBuf::from(OsStr::from_bytes(b"/srv/\xffstore"));
		let settings = SandboxSettings {
			protected_write_paths: vec![exact.clone()],
			..SandboxSettings::default()
		};
		let value = serde_json::to_value(&settings).expect("non-UTF-8 paths still serialize");
		let spelling = format!("/srv/\u{fffd}store\0{}", "2f7372762fff73746f7265");
		assert_eq!(value["protected_write_paths"], serde_json::json!([spelling]));
		assert_eq!(settings.protected_write_paths, [exact], "enforcement keeps the exact path");
		let restored: SandboxSettings = serde_json::from_value(value).expect("round trip");
		assert_eq!(restored.protected_write_paths, [PathBuf::from(spelling)]);
	}
}
