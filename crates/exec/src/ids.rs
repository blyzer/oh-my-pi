//! Branded string identifiers for executions, backends, toolchains, and caches.

use omp_core::string_id;

string_id!(
	/// One execution, minted by the caller per run (a UUID); a remote backend
	/// also uses it as the REAPI `tool_invocation_id`.
	ExecutionId
);

string_id!(
	/// An operator-named backend: `local`, `remote`, `ssh:<alias>`.
	BackendId
);

string_id!(
	/// A toolchain derived from a pinned image digest, for example
	/// `image:sha256:<hex>`. A backend profile maps it to an image; an
	/// adapter never names one.
	ToolchainId
);

string_id!(
	/// A named persistent cache an adapter declares, for example
	/// `cargo-target`. A backend maps it to a stable location.
	CacheName
);
