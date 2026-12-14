//! Envd-owned URL-scheme generation for ADR 0050 S2–S5.
//!
//! One [`SchemeGeneration`] is the unknown-scheme broker (`HostResources`) that
//! `HostUriResolver` already calls. Publish replaces the envd-owned map (same
//! replace semantics as `set_host_uri_schemes`); the RPC stub stays unused on
//! chat compositions. A declared scheme's body is served by CONTROL
//! `omp.schemes.read` on the owning extension host.
//!
//! S3 adds declaration-based [`HostUriJudgment`] and live-only line-selector
//! peel gating via [`SchemeGeneration::is_live`]. S4 adds [`Self::clear_owner`]
//! for reload / quarantine (D6: not live while the host is down). S5 exposes
//! [`Self::listing_payload`] for CONTROL `omp.schemes.live` (model-facing
//! listing; `omp.urls.schemes` stays built-in-only).

use std::{collections::BTreeMap, sync::Arc, time::Duration};

use async_trait::async_trait;
use omp_core::{Str, sf};
use omp_ext::scheme::MAX_DECLARED_WRITE_BYTES;
use omp_tool::{FetchEffects, InvocationPins, ResolutionPin};
use omp_tools::read::resolver::Scheme;
use parking_lot::RwLock;

use crate::{
	HostResourceResult, HostResources, HostUriJudgment,
	exthost::{
		CallbackConcurrency,
		control::{ControlConnectionIdentity, ControlProtocolError},
		dispatch::{CallbackDispatcher, NestedCallbackDispatcher},
	},
};

/// Fixed refusal for a declared-scheme write whose scheme is not live and
/// writable.
pub const WRITE_NOT_ENABLED: &str = "declared scheme writes are not enabled";

/// Fixed refusal for a declared-scheme write whose declaration changed after
/// the write was judged for approval (ADR 0050, write-contract amendment).
pub const WRITE_DECLARATION_CHANGED: &str =
	"a declared scheme changed after its write was judged for approval; the write is refused";

/// The resolver name under which a write's judgment pins the declaration it
/// read.
const WRITE_DECLARATION_PIN: &str = "scheme-write-declaration";

/// The subagent recursion depth a write's connection reported (ADR 0050, second
/// amendment).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CallerDepth {
	/// The connection did not announce the recursion-depth capability, or the
	/// write runs outside any invocation. Extension connections never announce
	/// it.
	#[default]
	Unannounced,
	/// The reported depth. An announcing connection that sent no field reports
	/// 0.
	Known(u32),
}

/// A write the caller gate refused before dispatch (ADR 0050, second
/// amendment).
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum SubagentWriteRefused {
	/// A subagent wrote to a scheme that does not declare subagent_writable.
	#[error(
		"{uri}: a subagent at recursion depth {depth} may not write here; the scheme does not \
		 declare subagent_writable"
	)]
	Subagent {
		/// The refused URI.
		uri:   Str,
		/// The caller's recursion depth.
		depth: u32,
	},
	/// The client did not announce its recursion depth, and the scheme does not
	/// declare subagent_writable.
	#[error(
		"{uri}: the client did not announce its recursion depth, and the scheme does not declare \
		 subagent_writable"
	)]
	DepthUnannounced {
		/// The refused URI.
		uri: Str,
	},
}

/// The caller gate (ADR 0050, second amendment). Depth zero passes. Any other
/// caller passes only where the live declaration of the URL's scheme sets
/// subagent_writable; without a broker nothing is declared.
pub fn admit_write_caller(
	resources: Option<&dyn HostResources>,
	url: &str,
	caller: CallerDepth,
) -> Result<(), SubagentWriteRefused> {
	if caller == CallerDepth::Known(0)
		|| resources.is_some_and(|resources| resources.subagent_writable(url))
	{
		return Ok(());
	}
	let uri = Str::new(url);
	Err(match caller {
		CallerDepth::Known(depth) => SubagentWriteRefused::Subagent { uri, depth },
		CallerDepth::Unannounced => SubagentWriteRefused::DepthUnannounced { uri },
	})
}

/// One live scheme in the envd-owned generation.
#[derive(Clone, Debug)]
pub struct LiveScheme {
	/// Canonical spelling without `://`.
	pub scheme:            Str,
	/// Optional model-facing description.
	pub description:       Option<Str>,
	/// Whether the extension accepts writes.
	pub writable:          bool,
	/// Manifest subagent_writable: a subagent may write this scheme (ADR 0050,
	/// second amendment).
	pub subagent_writable: bool,
	/// Manifest `max_write_bytes`: the byte bound on a write (ADR 0050).
	pub max_write_bytes:   Option<u64>,
	/// Whether reads are immutable.
	pub immutable:         bool,
	/// Extension has `env.net.fetch` / `env.net` at fold (ADR 0050 D4).
	pub fetch:             bool,
	/// Extension has a non-empty `credentials.allow` provider list at fold.
	pub credentials:       bool,
	/// Extension id or `"rpc-host"`.
	pub owner:             Str,
	/// Live CONTROL identity used to invoke `omp.schemes.read`, when known.
	pub identity:          Option<Arc<ControlConnectionIdentity>>,
}

/// Claim metadata published into the generation (without a live identity).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SchemeClaim {
	/// Canonical spelling.
	pub scheme:            Str,
	/// Optional description.
	pub description:       Option<Str>,
	/// Writable flag from the declaration.
	pub writable:          bool,
	/// Manifest subagent_writable, copied from the authenticated manifest at
	/// fold.
	pub subagent_writable: bool,
	/// Manifest `max_write_bytes`, copied from the authenticated manifest at
	/// fold.
	pub max_write_bytes:   Option<u64>,
	/// Immutable flag from the declaration.
	pub immutable:         bool,
	/// Per-extension fetch capability copied onto every claim at fold.
	pub fetch:             bool,
	/// Per-extension credentials.allow non-empty flag copied at fold.
	pub credentials:       bool,
}

impl LiveScheme {
	/// Declaration-based judgment for this live scheme (ADR 0050 D5).
	#[must_use]
	pub const fn judgment(&self) -> HostUriJudgment {
		judgment_from_flags(self.fetch, self.credentials)
	}
}

impl SchemeClaim {
	/// Declaration-based judgment for this claim (ADR 0050 D5).
	#[must_use]
	pub const fn judgment(&self) -> HostUriJudgment {
		judgment_from_flags(self.fetch, self.credentials)
	}
}

/// Maps fold capability flags to a host URI judgment.
///
/// `credentials` without `fetch` never becomes [`HostUriJudgment::Fetch`].
#[must_use]
pub const fn judgment_from_flags(fetch: bool, credentials: bool) -> HostUriJudgment {
	if fetch {
		HostUriJudgment::Fetch(FetchEffects { credentials })
	} else {
		HostUriJudgment::Unknown
	}
}

/// Refusal while folding claims into the generation.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum SchemeFoldError {
	/// The spelling is a built-in wire name.
	#[error("URL scheme {scheme} is a built-in wire name")]
	Builtin {
		/// The refused spelling.
		scheme: Str,
	},
	/// Another live owner already claimed the spelling.
	#[error("URL scheme {scheme} is owned by {existing}; {claimant} cannot claim it")]
	Collision {
		/// The contested spelling.
		scheme:   Str,
		/// Owner that already holds the spelling.
		existing: Str,
		/// Owner that attempted the claim.
		claimant: Str,
	},
	/// The union would exceed [`omp_ext::scheme::MAX_SCHEMES`].
	#[error("{count} URL schemes are published; the limit is {}", omp_ext::scheme::MAX_SCHEMES)]
	TooMany {
		/// Size the union would reach.
		count: usize,
	},
	/// The spelling misses the host-URI grammar.
	#[error("URL scheme {scheme} does not match ^[a-z][a-z0-9+.-]*$")]
	Grammar {
		/// The refused spelling.
		scheme: Str,
	},
}

/// Envd-owned generation that implements [`HostResources`].
#[derive(Default)]
pub struct SchemeGeneration {
	schemes:     RwLock<BTreeMap<Str, LiveScheme>>,
	callbacks:   RwLock<Option<Arc<dyn CallbackDispatcher>>>,
	/// Optional in-process reader used by tests (and only tests) when CONTROL
	/// is not wired. Production always uses CONTROL via
	/// [`Self::bind_callbacks`].
	test_reader: RwLock<Option<Arc<dyn SchemeTestReader>>>,
	/// Optional in-process writer used by tests (and only tests) when CONTROL
	/// is not wired, the write counterpart of [`Self::test_reader`].
	test_writer: RwLock<Option<Arc<dyn SchemeTestWriter>>>,
}

/// Test-only read hook so unit tests can prove resolve without a live child.
#[async_trait]
pub trait SchemeTestReader: Send + Sync {
	/// Returns the body for one declared-scheme URL.
	async fn read(&self, scheme: &str, url: &str) -> Result<HostResourceResult, Str>;
}

/// Test-only write hook, the write counterpart of [`SchemeTestReader`]. Its
/// reply takes the same normalization route as the CONTROL reply.
#[async_trait]
pub trait SchemeTestWriter: Send + Sync {
	/// Receives one declared-scheme write and returns the handler's reply.
	async fn write(&self, scheme: &str, url: &str, content: &str) -> Result<serde_json::Value, Str>;
}

impl SchemeGeneration {
	/// Empty generation.
	#[must_use]
	pub fn new() -> Self {
		Self::default()
	}

	/// Installs the callback dispatcher used for CONTROL `omp.schemes.read`.
	pub fn bind_callbacks(&self, callbacks: Arc<dyn CallbackDispatcher>) {
		*self.callbacks.write() = Some(callbacks);
	}

	/// Test-only reader used when CONTROL is absent.
	pub fn bind_test_reader(&self, reader: Arc<dyn SchemeTestReader>) {
		*self.test_reader.write() = Some(reader);
	}

	/// Test-only writer used when CONTROL is absent.
	pub fn bind_test_writer(&self, writer: Arc<dyn SchemeTestWriter>) {
		*self.test_writer.write() = Some(writer);
	}

	/// Snapshot of every live scheme, in scheme order.
	pub fn snapshot(&self) -> Vec<LiveScheme> {
		self.schemes.read().values().cloned().collect()
	}

	/// Model-facing CONTROL payload for ADR 0050 S5 (`omp.schemes.live`).
	///
	/// Built-in wire names never appear here; they stay on `omp.urls.schemes`.
	#[must_use]
	pub fn listing_payload(&self) -> serde_json::Value {
		let schemes = self
			.snapshot()
			.into_iter()
			.map(|live| {
				serde_json::json!({
					"name": live.scheme.as_str(),
					"description": live.description.as_ref().map(Str::as_str),
					"immutable": live.immutable,
					"writable": live.writable,
					"owner": live.owner.as_str(),
					"fetch": live.fetch,
					"credentials": live.credentials,
				})
			})
			.collect::<Vec<_>>();
		serde_json::json!({ "schemes": schemes })
	}

	/// Whether a spelling is a built-in wire name of the closed vocabulary.
	#[must_use]
	pub fn is_builtin_wire_name(spelling: &str) -> bool {
		!matches!(Scheme::parse(spelling), Scheme::Unknown)
	}

	/// Whether `scheme` is currently live in this generation (ADR 0050 S3).
	#[must_use]
	pub fn is_live(&self, scheme: &str) -> bool {
		let Ok(canonical) = normalize_scheme(scheme) else {
			return false;
		};
		self.schemes.read().contains_key(canonical.as_str())
	}

	/// Whether the live declaration of the URL's scheme sets subagent_writable
	/// (ADR 0050, second amendment).
	#[must_use]
	pub fn subagent_writable(&self, url: &str) -> bool {
		scheme_of(url).is_some_and(|scheme| {
			self
				.schemes
				.read()
				.get(scheme.as_str())
				.is_some_and(|live| live.subagent_writable)
		})
	}

	/// The effective byte bound on a write to `url` (ADR 0050, write-contract
	/// amendment): the smaller of the live declaration's `max_write_bytes` and
	/// the core ceiling, the ceiling alone when the field is absent. `None`
	/// unless the scheme is live and writable.
	#[must_use]
	pub fn live_write_bound(&self, url: &str) -> Option<u64> {
		let scheme = scheme_of(url)?;
		let schemes = self.schemes.read();
		let live = schemes.get(scheme.as_str())?;
		live.writable.then(|| write_bound(live))
	}

	/// The declaration a write to `url` is judged under: every field of the live
	/// scheme that the write's admission or effects depend on, or `undeclared`.
	/// A write is refused when this differs from the declaration its judgment
	/// pinned.
	fn write_declaration(&self, url: &str) -> Str {
		let Some(scheme) = scheme_of(url) else {
			return Str::new_static("undeclared");
		};
		let schemes = self.schemes.read();
		let Some(live) = schemes.get(scheme.as_str()) else {
			return Str::new_static("undeclared");
		};
		Str::from(format!(
			"owner={};writable={};subagent_writable={};max_write_bytes={:?};immutable={};fetch={};\
			 credentials={};description={:?}",
			live.owner,
			live.writable,
			live.subagent_writable,
			live.max_write_bytes,
			live.immutable,
			live.fetch,
			live.credentials,
			live.description.as_ref().map(Str::as_str),
		))
	}

	/// The live declaration of the URL's scheme, when it is writable.
	fn writable_live(&self, url: &str) -> Option<LiveScheme> {
		let scheme = scheme_of(url)?;
		self
			.schemes
			.read()
			.get(scheme.as_str())
			.filter(|live| live.writable)
			.cloned()
	}

	/// Declaration-based judgment for `url` (ADR 0050 D5).
	#[must_use]
	pub fn judge(&self, url: &str) -> HostUriJudgment {
		let Some(scheme) = scheme_of(url) else {
			return HostUriJudgment::Undeclared;
		};
		self
			.schemes
			.read()
			.get(scheme.as_str())
			.map_or(HostUriJudgment::Undeclared, LiveScheme::judgment)
	}

	/// Removes every scheme owned by `owner` (ADR 0050 S4 / D6).
	///
	/// Idempotent. Other owners' rows are preserved. A refused co-claimant does
	/// not auto-inherit the freed spelling.
	pub fn clear_owner(&self, owner: impl Into<Str>) {
		let _ = self.replace_owner(owner, None, Vec::new());
	}

	/// Replaces every scheme owned by `owner` with `claims` (union publish).
	///
	/// Schemes owned by other owners are preserved. Built-in wire names,
	/// collisions with another owner, and a union above 32 are refused. On
	/// refusal the generation is unchanged. An empty `claims` list clears the
	/// owner (see [`Self::clear_owner`]).
	pub fn replace_owner(
		&self,
		owner: impl Into<Str>,
		identity: Option<Arc<ControlConnectionIdentity>>,
		claims: Vec<SchemeClaim>,
	) -> Result<(), SchemeFoldError> {
		let owner = owner.into();
		let mut prepared = Vec::with_capacity(claims.len());
		for claim in claims {
			let scheme = normalize_scheme(claim.scheme.as_str())?;
			if Self::is_builtin_wire_name(scheme.as_str()) {
				return Err(SchemeFoldError::Builtin { scheme });
			}
			prepared.push(LiveScheme {
				scheme,
				description: claim.description,
				writable: claim.writable,
				subagent_writable: claim.subagent_writable,
				max_write_bytes: claim.max_write_bytes,
				immutable: claim.immutable,
				fetch: claim.fetch,
				credentials: claim.credentials,
				owner: owner.clone(),
				identity: identity.clone(),
			});
		}
		let mut next = self
			.schemes
			.read()
			.iter()
			.filter(|(_, live)| live.owner != owner)
			.map(|(key, live)| (key.clone(), live.clone()))
			.collect::<BTreeMap<_, _>>();
		for live in prepared {
			if let Some(existing) = next.get(&live.scheme)
				&& existing.owner != owner
			{
				return Err(SchemeFoldError::Collision {
					scheme:   live.scheme,
					existing: existing.owner.clone(),
					claimant: owner,
				});
			}
			next.insert(live.scheme.clone(), live);
		}
		if next.len() > omp_ext::scheme::MAX_SCHEMES {
			return Err(SchemeFoldError::TooMany { count: next.len() });
		}
		*self.schemes.write() = next;
		Ok(())
	}

	/// Full replace of the envd-owned map (RPC-host style generation replace).
	pub fn replace_all(&self, schemes: Vec<LiveScheme>) -> Result<(), SchemeFoldError> {
		if schemes.len() > omp_ext::scheme::MAX_SCHEMES {
			return Err(SchemeFoldError::TooMany { count: schemes.len() });
		}
		let mut next: BTreeMap<Str, LiveScheme> = BTreeMap::new();
		for live in schemes {
			let scheme = normalize_scheme(live.scheme.as_str())?;
			if Self::is_builtin_wire_name(scheme.as_str()) {
				return Err(SchemeFoldError::Builtin { scheme });
			}
			if let Some(existing) = next.get(&scheme) {
				return Err(SchemeFoldError::Collision {
					scheme:   scheme.clone(),
					existing: existing.owner.clone(),
					claimant: live.owner,
				});
			}
			next.insert(scheme.clone(), LiveScheme { scheme, ..live });
		}
		*self.schemes.write() = next;
		Ok(())
	}

	fn lookup(&self, url: &str) -> Result<LiveScheme, Str> {
		let scheme =
			scheme_of(url).ok_or_else(|| Str::new_static("host resource URI is malformed"))?;
		self
			.schemes
			.read()
			.get(scheme.as_str())
			.cloned()
			.ok_or_else(|| sf!("no handler is registered for scheme {scheme}"))
	}
}

#[async_trait]
impl HostResources for SchemeGeneration {
	async fn resolve_read(&self, url: &str) -> Result<HostResourceResult, Str> {
		let live = self.lookup(url)?;
		let test_reader = self.test_reader.read().clone();
		if let Some(reader) = test_reader {
			return reader.read(live.scheme.as_str(), url).await;
		}
		let identity = live
			.identity
			.clone()
			.ok_or_else(|| sf!("declared scheme {} has no live extension host", live.scheme))?;
		let callbacks = self
			.callbacks
			.read()
			.clone()
			.ok_or_else(|| Str::new_static("extension callback supervisor is not active"))?;
		let nested = NestedCallbackDispatcher::new(callbacks);
		let mut arguments = serde_json::Map::new();
		arguments.insert("scheme".into(), serde_json::Value::String(live.scheme.to_string()));
		arguments.insert("url".into(), serde_json::Value::String(url.to_owned()));
		let value = nested
			.dispatch_host(
				identity,
				"omp.schemes.read",
				arguments,
				CallbackConcurrency::Serialized,
				Duration::from_secs(30),
				None,
			)
			.await
			.map_err(control_error)?;
		normalize_read_value(value)
	}

	async fn resolve_write(&self, url: &str, content: String) -> Result<HostResourceResult, Str> {
		if let Some(judged) = InvocationPins::pinned(WRITE_DECLARATION_PIN, url) {
			let current = self.write_declaration(url);
			if judged.target.as_ref().map(Str::as_str) != Some(current.as_str()) {
				return Err(Str::new_static(WRITE_DECLARATION_CHANGED));
			}
		}
		let Some(live) = self.writable_live(url) else {
			return Err(Str::new_static(WRITE_NOT_ENABLED));
		};
		if live.fetch || live.credentials {
			return Err(sf!(
				"writes to {} are refused: its extension declares fetch or credentials, which a \
				 declared-scheme write does not admit",
				live.scheme
			));
		}
		let bound = write_bound(&live);
		if content.len() as u64 > bound {
			return Err(Str::from(format!(
				"a write body of {} bytes exceeds the {bound}-byte bound for {url}",
				content.len()
			)));
		}
		let test_writer = self.test_writer.read().clone();
		if let Some(writer) = test_writer {
			let value = writer.write(live.scheme.as_str(), url, &content).await?;
			return normalize_write_value(value);
		}
		let identity = live
			.identity
			.clone()
			.ok_or_else(|| sf!("declared scheme {} has no live extension host", live.scheme))?;
		let callbacks = self
			.callbacks
			.read()
			.clone()
			.ok_or_else(|| Str::new_static("extension callback supervisor is not active"))?;
		let nested = NestedCallbackDispatcher::new(callbacks);
		let mut arguments = serde_json::Map::new();
		arguments.insert("scheme".into(), serde_json::Value::String(live.scheme.to_string()));
		arguments.insert("url".into(), serde_json::Value::String(url.to_owned()));
		arguments.insert("content".into(), serde_json::Value::String(content));
		let value = nested
			.dispatch_host(
				identity,
				"omp.schemes.write",
				arguments,
				CallbackConcurrency::Serialized,
				Duration::from_secs(30),
				None,
			)
			.await
			.map_err(control_error)?;
		normalize_write_value(value)
	}

	fn judge(&self, url: &str) -> HostUriJudgment {
		SchemeGeneration::judge(self, url)
	}

	fn subagent_writable(&self, url: &str) -> bool {
		SchemeGeneration::subagent_writable(self, url)
	}

	fn write_effects(&self, url: &str) -> Option<omp_tool::Effects> {
		// The first judgment of a call pins the declaration it read; a write that
		// would run under another declaration is refused in `resolve_write`.
		let _ = InvocationPins::pin(WRITE_DECLARATION_PIN, url, || ResolutionPin {
			target: Some(self.write_declaration(url)),
			fetch:  None,
		});
		match self.writable_live(url) {
			Some(live) if !live.fetch && !live.credentials => Some(omp_tool::Effects::empty()),
			_ => None,
		}
	}
}

fn normalize_scheme(spelling: &str) -> Result<Str, SchemeFoldError> {
	let canonical = spelling.to_ascii_lowercase();
	if !grammar_matches(canonical.as_bytes()) {
		return Err(SchemeFoldError::Grammar { scheme: Str::new(spelling) });
	}
	Ok(Str::from(canonical))
}

fn grammar_matches(spelling: &[u8]) -> bool {
	let [first, rest @ ..] = spelling else {
		return false;
	};
	first.is_ascii_lowercase()
		&& rest.iter().all(|byte| {
			byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'+' | b'.' | b'-')
		})
}

fn scheme_of(url: &str) -> Option<Str> {
	let (scheme, rest) = url.split_once("://")?;
	if rest.is_empty() && !url.contains("://") {
		return None;
	}
	normalize_scheme(scheme).ok()
}

fn control_error(error: ControlProtocolError) -> Str {
	error.message
}

fn normalize_read_value(value: serde_json::Value) -> Result<HostResourceResult, Str> {
	match value {
		serde_json::Value::String(content) => {
			Ok(HostResourceResult { content: Some(content), notes: Vec::new() })
		},
		serde_json::Value::Object(mut map) => {
			let content = match map.remove("content") {
				Some(serde_json::Value::String(content)) => Some(content),
				Some(serde_json::Value::Null) | None => None,
				Some(_) => {
					return Err(Str::new_static(
						"omp.schemes.read content must be a string when present",
					));
				},
			};
			let notes = match map.remove("notes") {
				Some(serde_json::Value::Array(items)) => items
					.into_iter()
					.map(|item| match item {
						serde_json::Value::String(note) => Ok(note),
						_ => Err(Str::new_static("omp.schemes.read notes must be strings")),
					})
					.collect::<Result<Vec<_>, _>>()?,
				Some(serde_json::Value::Null) | None => Vec::new(),
				Some(_) => {
					return Err(Str::new_static("omp.schemes.read notes must be an array"));
				},
			};
			Ok(HostResourceResult { content, notes })
		},
		_ => Err(Str::new_static("omp.schemes.read must return a string or a mapping with content")),
	}
}

/// Normalizes the reply of CONTROL `omp.schemes.write`: null, or a mapping
/// whose only field is an optional list of note strings.
fn normalize_write_value(value: serde_json::Value) -> Result<HostResourceResult, Str> {
	let mut map = match value {
		serde_json::Value::Null => serde_json::Map::new(),
		serde_json::Value::Object(map) => map,
		_ => return Err(Str::new_static("omp.schemes.write must return null or a mapping")),
	};
	let notes = match map.remove("notes") {
		Some(serde_json::Value::Array(items)) => items
			.into_iter()
			.map(|item| match item {
				serde_json::Value::String(note) => Ok(note),
				_ => Err(Str::new_static("omp.schemes.write notes must be strings")),
			})
			.collect::<Result<Vec<_>, _>>()?,
		Some(serde_json::Value::Null) | None => Vec::new(),
		Some(_) => return Err(Str::new_static("omp.schemes.write notes must be an array")),
	};
	Ok(HostResourceResult { content: None, notes })
}

/// The byte bound a writable live declaration enforces: its `max_write_bytes`
/// capped by the core ceiling, which alone applies when the field is absent.
fn write_bound(live: &LiveScheme) -> u64 {
	live
		.max_write_bytes
		.unwrap_or(MAX_DECLARED_WRITE_BYTES)
		.min(MAX_DECLARED_WRITE_BYTES)
}

const _: () = assert!(size_of::<SchemeClaim>() <= 128, "SchemeClaim must stay compact");

#[cfg(test)]
mod tests {
	use super::*;

	struct FixedReader {
		body: String,
	}

	#[async_trait]
	impl SchemeTestReader for FixedReader {
		async fn read(&self, _scheme: &str, _url: &str) -> Result<HostResourceResult, Str> {
			Ok(HostResourceResult { content: Some(self.body.clone()), notes: Vec::new() })
		}
	}

	fn claim(name: &str) -> SchemeClaim {
		SchemeClaim {
			subagent_writable: false,
			scheme:            Str::new(name),
			description:       None,
			writable:          false,
			max_write_bytes:   None,
			immutable:         false,
			fetch:             false,
			credentials:       false,
		}
	}

	fn claim_fetch(name: &str, fetch: bool, credentials: bool) -> SchemeClaim {
		SchemeClaim { fetch, credentials, ..claim(name) }
	}

	#[test]
	fn fold_refuses_builtin_wire_names() {
		let generation = SchemeGeneration::new();
		for spelling in ["https", "pr", "file", "mcp", "HTTPS", "Pr"] {
			let error = generation
				.replace_owner("acme.widgets", None, vec![claim(spelling)])
				.expect_err(spelling);
			assert!(matches!(error, SchemeFoldError::Builtin { .. }), "{spelling}: {error:?}");
		}
		assert!(generation.snapshot().is_empty());
	}

	#[test]
	fn fold_refuses_second_owner_collision() {
		let generation = SchemeGeneration::new();
		generation
			.replace_owner("acme.widgets", None, vec![claim("widget")])
			.expect("first owner");
		let error = generation
			.replace_owner("other.ext", None, vec![claim("widget")])
			.expect_err("collision");
		assert_eq!(error, SchemeFoldError::Collision {
			scheme:   Str::new_static("widget"),
			existing: Str::new_static("acme.widgets"),
			claimant: Str::new_static("other.ext"),
		});
	}

	#[tokio::test]
	async fn declared_scheme_read_returns_body_and_write_refuses() {
		let generation = SchemeGeneration::new();
		generation
			.replace_owner("acme.widgets", None, vec![claim("widget")])
			.expect("fold");
		generation.bind_test_reader(Arc::new(FixedReader { body: String::from("widget body") }));
		let read = generation
			.resolve_read("widget://records/1")
			.await
			.expect("read");
		assert_eq!(read.content.as_deref(), Some("widget body"));
		let write = generation
			.resolve_write("widget://records/1", String::from("x"))
			.await
			.expect_err("write refused");
		assert_eq!(write.as_str(), WRITE_NOT_ENABLED);
	}

	#[tokio::test]
	async fn declared_write_bound_refuses_over_the_smaller_of_field_and_ceiling() {
		let generation = SchemeGeneration::new();
		generation
			.replace_owner("acme.widgets", None, vec![SchemeClaim {
				writable: true,
				max_write_bytes: Some(4),
				..claim("widget")
			}])
			.expect("fold a bounded writable scheme");
		let over = generation
			.resolve_write("widget://records/1", String::from("12345"))
			.await
			.expect_err("a body over the field bound is refused");
		assert!(over.as_str().contains("exceeds"), "{}", over.as_str());
		let within = generation
			.resolve_write("widget://records/1", String::from("1234"))
			.await
			.expect_err("a body within the bound reaches the dispatch, which has no live host");
		assert!(within.as_str().contains("has no live extension host"), "{}", within.as_str());
		generation
			.replace_owner("acme.widgets", None, vec![SchemeClaim {
				writable: true,
				..claim("widget")
			}])
			.expect("fold without a field");
		let ceiling = generation
			.resolve_write("widget://records/1", "x".repeat(64 * 1024 + 1))
			.await
			.expect_err("a body over the core ceiling is refused when the field is absent");
		assert!(ceiling.as_str().contains("exceeds"), "{}", ceiling.as_str());
		generation
			.replace_owner("acme.widgets", None, vec![claim("widget")])
			.expect("fold read-only");
		let read_only = generation
			.resolve_write("widget://records/1", "x".repeat(64 * 1024 + 1))
			.await
			.expect_err("a read-only scheme keeps the dispatch refusal");
		assert_eq!(read_only.as_str(), WRITE_NOT_ENABLED);
	}

	#[test]
	fn builtin_detector_covers_vocabulary_aliases() {
		assert!(SchemeGeneration::is_builtin_wire_name("https"));
		assert!(SchemeGeneration::is_builtin_wire_name("pr"));
		assert!(!SchemeGeneration::is_builtin_wire_name("widget"));
	}

	#[test]
	fn omit_fetch_and_credentials_judges_unknown() {
		let generation = SchemeGeneration::new();
		generation
			.replace_owner("acme.widgets", None, vec![claim("widget")])
			.expect("fold");
		assert_eq!(generation.judge("widget://id"), HostUriJudgment::Unknown);
		assert!(generation.is_live("widget"));
		assert!(!generation.is_live("custom"));
	}

	#[test]
	fn fetch_flag_judges_fetch_effects() {
		let generation = SchemeGeneration::new();
		generation
			.replace_owner("acme.widgets", None, vec![
				claim_fetch("widget", true, false),
				claim_fetch("secure", true, true),
			])
			.expect("fold");
		assert_eq!(
			generation.judge("widget://id"),
			HostUriJudgment::Fetch(FetchEffects { credentials: false })
		);
		assert_eq!(
			generation.judge("secure://id"),
			HostUriJudgment::Fetch(FetchEffects { credentials: true })
		);
	}

	#[test]
	fn credentials_without_fetch_stays_unknown() {
		assert_eq!(
			judgment_from_flags(false, true),
			HostUriJudgment::Unknown,
			"credentials alone never becomes Fetch"
		);
	}

	#[test]
	fn undeclared_never_inherits_declared_judgment() {
		let generation = SchemeGeneration::new();
		generation
			.replace_owner("acme.widgets", None, vec![claim_fetch("widget", true, true)])
			.expect("fold");
		assert_eq!(generation.judge("custom://pending:raw"), HostUriJudgment::Undeclared);
		assert_eq!(
			generation.judge("widget://id"),
			HostUriJudgment::Fetch(FetchEffects { credentials: true })
		);
	}

	#[test]
	fn clear_owner_is_idempotent_and_preserves_other_owners() {
		let generation = SchemeGeneration::new();
		generation
			.replace_owner("acme.widgets", None, vec![claim("widget")])
			.expect("fold widget");
		generation
			.replace_owner("acme.gadgets", None, vec![claim("gadget")])
			.expect("fold gadget");
		generation.clear_owner("acme.widgets");
		assert!(!generation.is_live("widget"));
		assert!(generation.is_live("gadget"));
		generation.clear_owner("acme.widgets");
		assert!(!generation.is_live("widget"));
		assert!(generation.is_live("gadget"));
		assert_eq!(generation.snapshot().len(), 1);
	}

	/// Hot-reload re-folds the owner's claims through `replace_owner`. The flag
	/// comes from the new claim each time: a reload that drops it refuses a
	/// subagent write again, and one that restores it admits (ADR 0050, second
	/// amendment).
	#[test]
	fn a_reload_refolds_the_subagent_flag_from_the_new_claim() {
		let generation = SchemeGeneration::new();
		let gate = |generation: &SchemeGeneration| {
			admit_write_caller(
				Some(generation as &dyn HostResources),
				"widget://item",
				CallerDepth::Known(1),
			)
			.is_ok()
		};
		generation
			.replace_owner("acme.widgets", None, vec![SchemeClaim {
				subagent_writable: true,
				..claim("widget")
			}])
			.expect("first fold");
		assert!(gate(&generation), "the declared flag admits a subagent write");
		generation
			.replace_owner("acme.widgets", None, vec![claim("widget")])
			.expect("reload without the flag");
		assert!(!gate(&generation), "a reload that drops the flag refuses again");
		generation
			.replace_owner("acme.widgets", None, vec![SchemeClaim {
				subagent_writable: true,
				..claim("widget")
			}])
			.expect("reload with the flag");
		assert!(gate(&generation), "a reload that restores the flag admits again");
	}

	#[test]
	fn listing_payload_is_builtin_free() {
		let generation = SchemeGeneration::new();
		assert_eq!(
			generation.listing_payload()["schemes"]
				.as_array()
				.unwrap()
				.len(),
			0
		);
		generation
			.replace_owner("acme.widgets", None, vec![SchemeClaim {
				subagent_writable: false,
				scheme:            Str::new_static("widget"),
				description:       Some(Str::new_static("desc")),
				writable:          false,
				immutable:         true,
				max_write_bytes:   None,
				fetch:             false,
				credentials:       false,
			}])
			.expect("fold");
		let row = &generation.listing_payload()["schemes"][0];
		assert_eq!(row["name"], "widget");
		assert_eq!(row["owner"], "acme.widgets");
		assert_eq!(row["description"], "desc");
		assert_eq!(row["immutable"], true);
	}
}
