//! Environment-daemon assembly and serving failures.

use super::prelude::*;

/// Environment-daemon assembly or serving failure.
#[derive(Debug, Error)]
pub enum EnvdError {
	/// A local filesystem, socket, or child-process operation failed.
	#[error(transparent)]
	Io(#[from] io::Error),
	/// The document authority could not be connected or verified.
	#[error("document authority failed: {0}")]
	Document(DocumentAuthorityFault),
	/// The canonical workspace could not be opened.
	#[error("workspace host failed: {0}")]
	Workspace(WorkspaceFault),
	/// The content-addressed blob store could not be opened.
	#[error("blob host failed: {0}")]
	Blob(BlobFault),
	/// The scoped exec materialization store could not be opened.
	#[error(transparent)]
	Materialization(#[from] MaterializationError),
	/// Durable named-process supervision could not be initialized.
	#[error(transparent)]
	Exec(#[from] ExecError),
	/// The non-session durable state authority could not be opened.
	#[error("state authority failed: {0}")]
	State(Box<dyn std::error::Error + Send + Sync>),
	/// The per-session `CONTROL URL` resolver owner was bound twice.
	#[error("state authority failed: CONTROL URL resolver owner was already bound")]
	ControlUrlResolverAlreadyBound,
	/// The owner's `~/.o2` configuration root could not be resolved.
	#[error("user configuration root could not be resolved")]
	ConfigRoot(#[from] omp_core::dirs::DataDirError),
	/// The embedded Python runtime used by `eval` could not be initialized.
	#[error("eval runtime failed: {0}")]
	Eval(EvalFault),
	/// A Python extension host could not be started or supervised.
	#[error(transparent)]
	ExtensionHost(#[from] ExtHostError),
	/// The durable schedule authority failed or was generation-fenced.
	#[error(transparent)]
	Schedule(#[from] DurableScheduleError),
	/// A native or worker tool declaration could not be registered.
	#[error(transparent)]
	Registry(#[from] RegistryError),
	/// An admitted extension setting could not be installed as a convar.
	#[error(transparent)]
	ExtensionConvar(#[from] crate::exthost::ExtensionConvarError),
	/// A worker advertised a declaration that cannot have a stable registry
	/// identity.
	#[error("invalid worker tool declaration: {0}")]
	WorkerDeclaration(WorkerDeclarationFault),
	/// A worker advertised a malformed or incompatible protocol argument schema.
	#[error("invalid worker tool declaration schema")]
	WorkerProtocolSchema(#[from] omp_tool::ProtocolSchemaError),
	/// The selected edit dialect was not a registered built-in revision.
	#[error("invalid edit dialect: {0}")]
	EditDialect(EditDialectFault),
	/// Production assembly encountered a second live declaration for one name.
	#[error("duplicate production tool name: {name}")]
	DuplicateToolName {
		/// The twice-declared tool name.
		name: Str,
	},
	/// The environment client could not complete its protocol handshake.
	#[error(transparent)]
	Client(#[from] omp_env::ClientError),
	/// A session host was opened before its owner completed the hello exchange.
	#[error("session host owner has not completed the environment hello handshake")]
	MissingOwnerHello,
	/// Daemon-owned client presence could not be updated.
	#[error(transparent)]
	Presence(#[from] PresenceError),
	/// A spawned environment connection task failed.
	#[error("environment connection task failed: {0}")]
	Task(#[from] JoinError),
	/// The embedded document authority exited before accepting a verified hello.
	#[error("embedded document authority exited before its hello handshake")]
	DocserverExited,
	/// Another live process still holds this project's document authority.
	///
	/// The holder is reachable only through its listening socket, which
	/// carries no owner identity, so the message names the recovery action
	/// instead of an identifier this process cannot observe.
	#[error(
		"project document authority for {path:?} is already held by another live omp process; close \
		 that session, or run this command from a different project root"
	)]
	DocumentAuthorityHeldBy {
		/// Canonical project path whose authority is held.
		path: PathBuf,
	},
	/// The project's document authority, which another live session started,
	/// loads the project's LSP and DAP configuration under a different
	/// workspace trust decision than this session's, so this session must not
	/// share its language- and debug-server roster.
	#[error(
		"another omp session holds the document authority for {path:?} under workspace trust \
		 `{served}`, not this session's `{expected}`; close that session or wait for it to idle out"
	)]
	DocumentAuthorityTrustMismatch {
		/// Canonical project path whose authority is held.
		path:     PathBuf,
		/// The workspace trust this session decided.
		expected: WorkspaceTrust,
		/// The workspace trust the running authority reported.
		served:   ServedWorkspaceTrust,
	},
	/// A session that must keep every program in omp's sandbox was given an
	/// extension that runs outside it.
	#[error(
		"extension `{extension}` runs outside omp's sandbox, and this session requires isolation"
	)]
	UnconfinedExtension {
		/// The extension.
		extension: Str,
	},
	/// A session that is not confined was given a grant beyond the sandbox
	/// settings.
	#[error("only a confined session can be granted more than the sandbox settings allow")]
	UnconfinedGrant,
	/// The project daemon on the environment socket enforces a different
	/// sandbox and approval policy than the client resolved, so the client
	/// must not run its tools there.
	#[error(
		"the project daemon at {socket:?} enforces sandbox and approval policy {served}, not this \
		 session's {expected}"
	)]
	DaemonPolicyMismatch {
		/// Environment socket the daemon answered on.
		socket:   PathBuf,
		/// Policy the client resolved from its own control context.
		expected: DaemonPolicy,
		/// Policy the daemon reported in its hello.
		served:   DaemonPolicy,
	},
	/// The project daemon on the environment socket reported no sandbox and
	/// approval policy, so the client cannot tell what it enforces.
	#[error("the project daemon at {socket:?} reports no sandbox and approval policy")]
	DaemonPolicyUnreported {
		/// Environment socket the daemon answered on.
		socket: PathBuf,
	},
	/// A project daemon spawned now would resolve another sandbox and approval
	/// policy from the configuration files than the client's own, which holds
	/// in-process settings the daemon never sees, so none was spawned.
	#[error(
		"a project daemon spawned for this session would enforce sandbox and approval policy \
		 {spawnable} from the configuration files, not this session's {expected}, which also holds \
		 settings made in this process (such as `--add-dir` roots, a cfg script or an agent class)"
	)]
	DaemonPolicyNotSpawnable {
		/// Policy the client resolved from its own control context.
		expected:  DaemonPolicy,
		/// Policy `omp envd` resolves from the configuration files alone.
		spawnable: DaemonPolicy,
	},
}

/// Why the selected edit dialect was refused.
#[derive(Debug, Error)]
pub enum EditDialectFault {
	/// The configured revision cascade rejected its candidate.
	#[error(transparent)]
	Revision(#[from] omp_tools::edit::EditRevisionError),
	/// A catalog-declared revision stamp did not parse.
	#[error(transparent)]
	Parse(#[from] omp_tool::RevParseError),
}

/// Why a worker or prelude declaration was refused by the registry. Each
/// variant is one refusal; the enclosing `EnvdError` adds its prefix.
#[derive(Debug, Error)]
pub enum WorkerDeclarationFault {
	/// Refusal `PreludeNoDefinition`.
	#[error("prelude helper declaration has no definition")]
	PreludeNoDefinition,
	/// Refusal `PreludeNoExtensionId`.
	#[error("prelude helper declaration has no extension id")]
	PreludeNoExtensionId,
	/// Refusal `PreludeDeclaredByBoth`.
	#[error("prelude helper {helper} is declared by both {first} and {owner}")]
	PreludeDeclaredByBoth {
		/// The `helper` fact.
		helper: Str,
		/// The `first` fact.
		first:  Str,
		/// The `owner` fact.
		owner:  Str,
	},
	/// Refusal `PreludeShadowsBuiltin`.
	#[error("prelude helper {helper} shadows a prelude builtin")]
	PreludeShadowsBuiltin {
		/// The `helper` fact.
		helper: Str,
	},
	/// Refusal `PreludeDunderNamespace`.
	#[error("prelude helper {helper} uses the reserved dunder namespace")]
	PreludeDunderNamespace {
		/// The `helper` fact.
		helper: Str,
	},
	/// Refusal `PreludeInvalidName`.
	#[error("prelude helper {helper} has an invalid name")]
	PreludeInvalidName {
		/// The `helper` fact.
		helper: Str,
	},
	/// Refusal `PreludePythonKeyword`.
	#[error("prelude helper {helper} uses a Python keyword")]
	PreludePythonKeyword {
		/// The `helper` fact.
		helper: Str,
	},
	/// Refusal `PreludeCollidesWithTool`.
	#[error("prelude helper {helper} collides with a worker tool")]
	PreludeCollidesWithTool {
		/// The `helper` fact.
		helper: Str,
	},
	/// Refusal `PreludeParamInvalidName`.
	#[error("prelude helper {helper} parameter {parameter} has an invalid name")]
	PreludeParamInvalidName {
		/// The `helper` fact.
		helper:    Str,
		/// The `parameter` fact.
		parameter: Str,
	},
	/// Refusal `PreludeParamPythonKeyword`.
	#[error("prelude helper {helper} parameter {parameter} uses a Python keyword")]
	PreludeParamPythonKeyword {
		/// The `helper` fact.
		helper:    Str,
		/// The `parameter` fact.
		parameter: Str,
	},
	/// Refusal `PreludeParamDuplicate`.
	#[error("prelude helper {helper} declares parameter {parameter} more than once")]
	PreludeParamDuplicate {
		/// The `helper` fact.
		helper:    Str,
		/// The `parameter` fact.
		parameter: Str,
	},
	/// Refusal `PreludeParamInvalidKind`.
	#[error("prelude helper {helper} parameter {parameter} has an invalid kind")]
	PreludeParamInvalidKind {
		/// The `helper` fact.
		helper:    Str,
		/// The `parameter` fact.
		parameter: Str,
	},
	/// Refusal `PreludeParamUnspecifiedKind`.
	#[error("prelude helper {helper} parameter {parameter} has an unspecified kind")]
	PreludeParamUnspecifiedKind {
		/// The `helper` fact.
		helper:    Str,
		/// The `parameter` fact.
		parameter: Str,
	},
	/// Refusal `PreludePositionalAfterKeywordOnly`.
	#[error("prelude helper {helper} has a positional parameter after a keyword-only parameter")]
	PreludePositionalAfterKeywordOnly {
		/// The `helper` fact.
		helper: Str,
	},
	/// Refusal `PreludeRequiredAfterDefault`.
	#[error("prelude helper {helper} has a required positional parameter after a default")]
	PreludeRequiredAfterDefault {
		/// The `helper` fact.
		helper: Str,
	},
	/// Refusal `WorkerNoDefinition`.
	#[error("worker tool declaration has no definition")]
	WorkerNoDefinition,
	/// Refusal `WorkerNoExtensionId`.
	#[error("worker tool declaration has no extension id")]
	WorkerNoExtensionId,
	/// Refusal `WorkerRequiresJsonSchema`.
	#[error("worker tool definition requires a JSON Schema input")]
	WorkerRequiresJsonSchema,
	/// Refusal `WorkerTextualConstraint`.
	#[error("worker textual constraints are not supported")]
	WorkerTextualConstraint,
	/// Refusal `WorkerJsonConstraint`.
	#[error("worker JSON constraints are not supported")]
	WorkerJsonConstraint,
	/// Refusal `WorkerGrammarUnsupportedSyntax`.
	#[error("worker grammar constraint has an unsupported syntax")]
	WorkerGrammarUnsupportedSyntax,
	/// Refusal `WorkerConstraintFallbackInvalid`.
	#[error("worker constraint fallback is invalid")]
	WorkerConstraintFallbackInvalid,
	/// Refusal `WorkerConstraintPriorityOverflow`.
	#[error("worker constraint priority exceeds u8")]
	WorkerConstraintPriorityOverflow,
	/// Refusal `WorkerExecutionModeInvalid`.
	#[error("worker execution mode is invalid")]
	WorkerExecutionModeInvalid,
	/// Refusal `DynamicDeviceCatalogInstalledTwice`.
	#[error("dynamic device catalog installed twice")]
	DynamicDeviceCatalogInstalledTwice,
	/// Refusal `PreludeParamJsonDefault`.
	#[error("prelude helper {helper} parameter {parameter} has an invalid JSON default: {source}")]
	PreludeParamJsonDefault {
		/// The helper name.
		helper:    Str,
		/// The parameter name.
		parameter: Str,
		/// The decoding failure.
		source:    serde_json::Error,
	},
	/// Refusal `PreludeParamUtf8Default`.
	#[error("prelude helper {helper} parameter {parameter} has a non-UTF-8 default: {source}")]
	PreludeParamUtf8Default {
		/// The helper name.
		helper:    Str,
		/// The parameter name.
		parameter: Str,
		/// The decoding failure.
		source:    std::str::Utf8Error,
	},
	/// A worker revision string is not a valid revision.
	#[error(transparent)]
	Revision(#[from] omp_tool::RevParseError),
	/// A worker declared effects that do not decode.
	#[error(transparent)]
	Effects(#[from] omp_tool::EffectsWireError),
	/// Two owners flatten onto the same `tool_only` slot.
	#[error("tool_only slot {slot} is owned by both {existing_owner} and {conflicting_owner}")]
	SlotCollision {
		/// The flattened slot spelling.
		slot:              Str,
		/// The existing owner.
		existing_owner:    Str,
		/// The conflicting owner.
		conflicting_owner: Str,
	},
}

/// Why the content-addressed blob store could not be opened.
#[derive(Debug, Error)]
pub enum BlobFault {
	/// The blob store itself failed.
	#[error(transparent)]
	Store(#[from] BlobError),
	/// The extension site materializer failed.
	#[error(transparent)]
	Site(#[from] crate::site::SiteError),
}

/// Why the canonical workspace could not be opened or operated.
#[derive(Debug, Error)]
pub enum WorkspaceFault {
	/// The workspace host failed.
	#[error(transparent)]
	Host(#[from] WorkspaceError),
	/// A workspace operation failed.
	#[error(transparent)]
	Operation(#[from] WorkspaceOperationError),
}

/// Why the document authority could not be connected or verified.
#[derive(Debug, Error)]
pub enum DocumentAuthorityFault {
	/// The document host connection or protocol failed.
	#[error(transparent)]
	Client(#[from] DocumentError),
	/// The embedded document server failed.
	#[error(transparent)]
	Server(#[from] crate::docserver::Error),
	/// The standalone document daemon failed.
	#[error(transparent)]
	Daemon(#[from] crate::docserver::daemon::Error),
	/// The authority hello carried an empty workspace id.
	#[error("document authority hello has an empty workspace id")]
	EmptyWorkspaceId,
	/// The authority hello carried an empty server epoch.
	#[error("document authority hello has an empty server epoch")]
	EmptyServerEpoch,
	/// The authority serves a different root than the environment.
	#[error("document authority root does not match environment root")]
	RootMismatch,
}

/// Why the embedded eval runtime could not be composed.
#[derive(Debug, Error)]
pub enum EvalFault {
	/// The eval bridge host refused a binding.
	#[error(transparent)]
	Bridge(#[from] crate::eval::BridgeHostError),
	/// An explicitly requested `py_eval` executor could not be constructed.
	#[error(
		"environment composition could not construct the explicitly requested py_eval executor: \
		 {source}"
	)]
	Composition {
		/// The executor construction failure.
		#[source]
		source: io::Error,
	},
	/// The embedded Python engine could not be initialized (shared by tests).
	#[error(transparent)]
	Engine(Arc<omp_py::InitError>),
}

impl EnvdError {
	/// Creates an eval-runtime error from its typed cause.
	pub(crate) fn eval(cause: impl Into<EvalFault>) -> Self {
		Self::Eval(cause.into())
	}

	/// Creates an edit-dialect error from the typed revision failure.
	pub(crate) fn edit_dialect(cause: impl Into<EditDialectFault>) -> Self {
		Self::EditDialect(cause.into())
	}

	/// Creates a document-authority error from its typed cause.
	pub(crate) fn document(cause: impl Into<DocumentAuthorityFault>) -> Self {
		Self::Document(cause.into())
	}

	/// Creates a state-authority error from its typed cause.
	pub(crate) fn state(cause: impl std::error::Error + Send + Sync + 'static) -> Self {
		Self::State(Box::new(cause))
	}

	/// Creates a blob-host error from its typed cause.
	pub(crate) fn blob(cause: impl Into<BlobFault>) -> Self {
		Self::Blob(cause.into())
	}
}

impl From<DocumentError> for EnvdError {
	fn from(error: DocumentError) -> Self {
		Self::Document(DocumentAuthorityFault::Client(error))
	}
}

impl From<WorkspaceError> for EnvdError {
	fn from(error: WorkspaceError) -> Self {
		Self::Workspace(WorkspaceFault::Host(error))
	}
}

impl From<BlobError> for EnvdError {
	fn from(error: BlobError) -> Self {
		Self::Blob(BlobFault::Store(error))
	}
}

impl From<WorkspaceOperationError> for EnvdError {
	fn from(error: WorkspaceOperationError) -> Self {
		Self::Workspace(WorkspaceFault::Operation(error))
	}
}
