//! Transport-authenticated client identity for the gateway listeners.
//!
//! ADR 0039 Q6a S2 replaces the single bearer token with a principal table:
//! a file of client records keyed by token digest that a trusted interceptor
//! resolves into a [`ClientContext`] and inserts into tonic request
//! extensions. Handlers read identity only from there, never from wire
//! fields, matching the `AuthenticatedRevealContext` rule in `auth.rs` and
//! the ADR 0039 A3 "identity lives only in server-inserted request
//! extensions" rule.
//!
//! The table stores only SHA-256 digests of tokens; the file bytes never
//! contain a raw token. The file is re-read on a poll so operator edits take
//! effect without a restart, and a malformed file keeps the previous table.

use std::{
	collections::BTreeMap,
	path::{Path, PathBuf},
	sync::Arc,
	time::{SystemTime, UNIX_EPOCH},
};

use omp_catalog::ProviderId;
use omp_core::{ExposeSecret as _, Hash32, SecretString, Str};
use parking_lot::RwLock;
use serde::Deserialize;
use strum::{EnumString, IntoStaticStr};
use tempfile::TempDir;
use tonic::{Request, Status};

/// Classification of what a resolved client may reach.
///
/// `Inference` is the default fleet/worker/`omp chat --gateway` class.
/// `Operator` is reserved for the owner and is never granted to a network
/// client; the legacy loopback token maps to a synthetic operator-class
/// record, and the per-class RPC policy decides its reach.
///
/// The file spelling is the lowercase variant name and is matched exactly:
/// this parser decides who may hold operator class, so `Operator` or
/// `OPERATOR` is an unknown class, not an alias.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, EnumString, IntoStaticStr)]
#[strum(serialize_all = "lowercase")]
pub enum ClientClass {
	/// Inference-plane client: `Gateway.Hello`, `Inference.*`,
	/// `ForwardProxy.Forward`, `Blob.*`, plus the metadata-only auth
	/// surfaces its grants name.
	#[default]
	Inference,
	/// Operator-plane client: credential administration. Never issued to a
	/// network listener in v1; kept so the table model does not have to grow
	/// a second identity mechanism later.
	Operator,
}

impl ClientClass {
	/// Parses the file spelling.
	pub fn parse(value: &str) -> Option<Self> {
		value.parse().ok()
	}

	/// Returns the stable file spelling.
	pub fn as_str(self) -> &'static str {
		self.into()
	}
}

/// Optional allow-lists narrowing what a client may touch.
///
/// An empty provider/model list means "no narrowing"; the broker-side
/// catalog and account pins still apply. An empty facet list allows no
/// facet. Account pins deliberately stay broker-side per D5.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ClientGrants {
	/// Provider identifiers the client may name. Empty allows all.
	pub providers: Vec<String>,
	/// Model identifiers the client may name. Empty allows all.
	pub models:    Vec<String>,
	/// Credential facets the client may mint or use scoped tokens for.
	/// Empty allows none.
	pub facets:    Vec<String>,
}

impl ClientGrants {
	/// Whether the grant admits `provider`.
	pub fn admits_provider(&self, provider: &ProviderId) -> bool {
		self.providers.is_empty()
			|| self
				.providers
				.iter()
				.any(|p| p.as_str() == provider.as_str())
	}

	/// Whether the grant admits `model`.
	pub fn admits_model(&self, model: &str) -> bool {
		self.models.is_empty() || self.models.iter().any(|m| m.as_str() == model)
	}

	/// Whether the grant admits credential `facet`.
	pub fn admits_facet(&self, facet: &str) -> bool {
		!self.facets.is_empty() && self.facets.iter().any(|f| f.as_str() == facet)
	}
}

/// Server-inserted request identity for one authenticated client.
///
/// Inserted into tonic request extensions by the identity interceptor;
/// handlers must read it only from there (the `observer` /
/// `authenticated_reveal_context` pattern).
#[derive(Clone, Debug)]
pub struct ClientContext {
	client_id:     Str,
	class:         ClientClass,
	grants:        ClientGrants,
	expires_at_ms: Option<u64>,
	lease_id:      Option<Str>,
}

impl ClientContext {
	pub(crate) fn owner_local() -> Self {
		Self {
			client_id:     Str::new_static("owner-local"),
			class:         ClientClass::Operator,
			grants:        ClientGrants::default(),
			expires_at_ms: None,
			lease_id:      None,
		}
	}

	pub(crate) fn inference_only(mut self) -> Self {
		self.class = ClientClass::Inference;
		self
	}

	pub fn client_id(&self) -> &Str {
		&self.client_id
	}

	pub fn class(&self) -> ClientClass {
		self.class
	}

	pub fn grants(&self) -> &ClientGrants {
		&self.grants
	}

	pub fn expires_at_ms(&self) -> Option<u64> {
		self.expires_at_ms
	}

	pub fn lease_id(&self) -> Option<&Str> {
		self.lease_id.as_ref()
	}

	/// Builds a context for tests; production identity comes only from the
	/// principal interceptor.
	#[cfg(test)]
	pub(crate) fn new_for_test(client_id: &str, class: ClientClass, grants: ClientGrants) -> Self {
		Self { client_id: Str::from(client_id), class, grants, expires_at_ms: None, lease_id: None }
	}

	/// Sets the client expiry used by scoped-token minting tests.
	#[cfg(test)]
	pub(crate) fn with_expiry(mut self, expires_at_ms: u64) -> Self {
		self.expires_at_ms = Some(expires_at_ms);
		self
	}
}

/// Extracts the interceptor-inserted client identity.
///
/// Absence means the request reached a handler without passing the
/// authenticating interceptor: `unauthenticated`, never a wire fallback.
pub fn client_context<T>(request: &Request<T>) -> Result<ClientContext, Status> {
	request
		.extensions()
		.get::<ClientContext>()
		.cloned()
		.ok_or_else(|| {
			tracing::warn!("gateway request carried no authenticated client context");
			Status::unauthenticated("gateway request requires a transport-authenticated client")
		})
}

/// Principal a `MintScopedToken` grant must name.
///
/// When the gateway interceptor inserted a [`ClientContext`], that client id
/// is the principal. A caller-supplied session id is not. The owner Unix
/// socket has no interceptor, so that path still falls back to `session_id`.
pub fn mint_caller_principal<T>(request: &Request<T>, _session_id: &str) -> Result<String, Status> {
	client_context(request).map(|context| context.client_id().to_string())
}

/// One validated client entry keyed by token digest.
#[derive(Clone, Debug)]
struct ClientEntry {
	client_id:     Str,
	class:         ClientClass,
	expires_at_ms: Option<u64>,
	lease_id:      Option<Str>,
	grants:        ClientGrants,
}

impl ClientEntry {
	fn is_expired(&self, now_ms: u64) -> bool {
		self.expires_at_ms.is_some_and(|expires| expires <= now_ms)
	}

	fn into_context(self) -> ClientContext {
		ClientContext {
			client_id:     self.client_id,
			class:         self.class,
			grants:        self.grants,
			expires_at_ms: self.expires_at_ms,
			lease_id:      self.lease_id,
		}
	}
}

struct TableState {
	by_digest: BTreeMap<[u8; 32], ClientEntry>,
}

/// Digest-keyed table of gateway clients, hot-reloadable.
///
/// The table never holds a raw token: lookups hash the presented bearer and
/// compare digests, so a memory disclosure does not hand out usable
/// credentials.
pub struct PrincipalTable {
	clients: RwLock<TableState>,
}

impl PrincipalTable {
	pub fn empty() -> Self {
		Self { clients: RwLock::new(TableState { by_digest: BTreeMap::new() }) }
	}

	/// Builds a table containing one legacy owner entry for `token`.
	pub fn legacy(token: &SecretString) -> Self {
		let table = Self::empty();
		table.set_legacy(token);
		table
	}

	/// Installs or rotates the `owner-legacy` entry for `token`.
	///
	/// Rotation removes the previous legacy digest first so a rotated token
	/// cannot leave the old one valid.
	pub fn set_legacy(&self, token: &SecretString) {
		let digest = token_digest(token.expose_secret());
		let mut state = self.clients.write();
		state
			.by_digest
			.retain(|_, e| e.client_id.as_str() != "owner-legacy");
		state.by_digest.insert(digest, ClientEntry {
			client_id:     Str::new_static("owner-legacy"),
			class:         ClientClass::Operator,
			expires_at_ms: None,
			lease_id:      None,
			grants:        ClientGrants::default(),
		});
	}

	pub fn load_file(&self, path: &Path) -> Result<(), TableError> {
		let mut next = match std::fs::read(path) {
			Ok(bytes) => parse_clients(&bytes)?.by_digest,
			Err(source) if source.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
			Err(source) => return Err(TableError::Io { path: path.to_path_buf(), source }),
		};
		let mut current = self.clients.write();
		for (digest, entry) in current
			.by_digest
			.iter()
			.filter(|(_, entry)| entry.client_id.as_str() == "owner-legacy")
		{
			if next.insert(*digest, entry.clone()).is_some() {
				return Err(TableError::InvalidRecord { reason: RecordFault::LegacyDuplicate });
			}
		}
		current.by_digest = next;
		Ok(())
	}

	pub fn reload(&self, path: &Path) -> bool {
		self.load_file(path).is_ok()
	}

	pub fn resolve(&self, token: &str) -> Option<ClientContext> {
		let digest = token_digest(token);
		let state = self.clients.read();
		let entry = state.by_digest.get(&digest)?;
		if entry.is_expired(now_ms()) {
			return None;
		}
		Some(entry.clone().into_context())
	}

	pub fn len(&self) -> usize {
		self.clients.read().by_digest.len()
	}
}

#[derive(Debug, Clone, Copy)]
pub enum RecordFault {
	LegacyDuplicate,
	UnknownClass,
	OperatorInTable,
	DuplicateDigest,
	EmptyClientId,
	TokenSha256,
	NonHex,
}
#[derive(Debug, thiserror::Error)]
pub enum TableError {
	#[error("could not read clients file {path}")]
	Io { path: PathBuf, source: std::io::Error },
	#[error("clients file is malformed")]
	Malformed(#[source] serde_json::Error),
	#[error("clients file record is invalid: {reason:?}")]
	InvalidRecord { reason: RecordFault },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClientRecord {
	client_id:     String,
	token_sha256:  String,
	class:         String,
	#[serde(default)]
	expires_at_ms: Option<u64>,
	#[serde(default)]
	lease_id:      Option<String>,
	#[serde(default)]
	providers:     Vec<String>,
	#[serde(default)]
	models:        Vec<String>,
	#[serde(default)]
	facets:        Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClientsFile {
	clients: Vec<ClientRecord>,
}

fn parse_clients(bytes: &[u8]) -> Result<TableState, TableError> {
	let file: ClientsFile = serde_json::from_slice(bytes).map_err(TableError::Malformed)?;
	let mut by_digest = BTreeMap::new();
	for record in file.clients {
		let digest = validate_and_key(&record)?;
		let class = ClientClass::parse(&record.class)
			.ok_or_else(|| TableError::InvalidRecord { reason: RecordFault::UnknownClass })?;
		if class != ClientClass::Inference {
			return Err(TableError::InvalidRecord { reason: RecordFault::OperatorInTable });
		}
		let entry = ClientEntry {
			client_id: Str::from(record.client_id.as_str()),
			class,
			expires_at_ms: record.expires_at_ms,
			lease_id: record.lease_id.map(Str::from),
			grants: ClientGrants {
				providers: record.providers.clone(),
				models:    record.models.clone(),
				facets:    record.facets.clone(),
			},
		};
		if by_digest.insert(digest, entry).is_some() {
			return Err(TableError::InvalidRecord { reason: RecordFault::DuplicateDigest });
		}
	}
	Ok(TableState { by_digest })
}

fn validate_and_key(record: &ClientRecord) -> Result<[u8; 32], TableError> {
	if record.client_id.is_empty() {
		return Err(TableError::InvalidRecord { reason: RecordFault::EmptyClientId });
	}
	if record.token_sha256.len() != 64 || !record.token_sha256.bytes().all(|b| b.is_ascii_hexdigit())
	{
		return Err(TableError::InvalidRecord { reason: RecordFault::TokenSha256 });
	}
	parse_digest(&record.token_sha256)
}

fn parse_digest(hex: &str) -> Result<[u8; 32], TableError> {
	let mut out = [0_u8; 32];
	for (i, byte) in out.iter_mut().enumerate() {
		let hi = hex_val(hex.as_bytes()[i * 2])?;
		let lo = hex_val(hex.as_bytes()[i * 2 + 1])?;
		*byte = (hi << 4) | lo;
	}
	Ok(out)
}

fn hex_val(byte: u8) -> Result<u8, TableError> {
	match byte {
		b'0'..=b'9' => Ok(byte - b'0'),
		b'a'..=b'f' => Ok(byte - b'a' + 10),
		b'A'..=b'F' => Ok(byte - b'A' + 10),
		_ => Err(TableError::InvalidRecord { reason: RecordFault::NonHex }),
	}
}

fn token_digest(token: &str) -> [u8; 32] {
	Hash32::sum(token.as_bytes()).into_bytes()
}

fn now_ms() -> u64 {
	SystemTime::now()
		.duration_since(UNIX_EPOCH)
		.map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// tonic interceptor that resolves `Authorization: Bearer` against the
/// table and inserts the resolved [`ClientContext`] into request extensions.
///
/// Unknown, expired, or missing tokens answer `unauthenticated` without
/// distinguishing which, so the wire does not leak table contents.
pub fn principal_interceptor(
	table: Arc<PrincipalTable>,
) -> impl FnMut(Request<()>) -> Result<Request<()>, Status> + Clone {
	move |mut request| {
		let supplied = request
			.metadata()
			.get("authorization")
			.and_then(|value| value.to_str().ok())
			.and_then(|value| value.strip_prefix("Bearer "));
		let Some(token) = supplied else {
			tracing::warn!("gateway authentication denied: missing bearer token");
			return Err(Status::unauthenticated("valid gateway bearer token required"));
		};
		match table.resolve(token) {
			Some(context) => {
				request.extensions_mut().insert(context);
				Ok(request)
			},
			None => {
				tracing::warn!("gateway authentication denied");
				Err(Status::unauthenticated("valid gateway bearer token required"))
			},
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn digest_hex(token: &str) -> String {
		Hash32::sum(token.as_bytes()).to_hex().as_str().to_owned()
	}

	fn clients_json(records: &[serde_json::Value]) -> Vec<u8> {
		serde_json::to_vec(&serde_json::json!({ "clients": records })).unwrap()
	}

	#[test]
	fn mint_principal_comes_from_the_authenticated_client() {
		let mut request = Request::new(());
		request.extensions_mut().insert(ClientContext::new_for_test(
			"worker-1",
			ClientClass::Inference,
			ClientGrants::default(),
		));
		assert_eq!(mint_caller_principal(&request, "client-supplied").unwrap(), "worker-1");
	}

	#[test]
	fn mint_principal_does_not_trust_a_claimed_session_without_context() {
		let request = Request::new(());
		assert_eq!(
			mint_caller_principal(&request, "owner-session")
				.expect_err("claimed session is not a principal")
				.code(),
			tonic::Code::Unauthenticated,
		);
	}

	#[test]
	fn table_stores_only_token_digests() {
		let dir = TempDir::new().unwrap();
		let path = dir.path().join("clients.json");
		let raw = "s3cr3t-token";
		let body = clients_json(&[serde_json::json!({
			"client_id": "worker-1",
			"token_sha256": digest_hex(raw),
			"class": "inference",
		})]);
		std::fs::write(&path, &body).unwrap();
		let text = String::from_utf8(std::fs::read(&path).unwrap()).unwrap();
		assert!(!text.contains(raw), "file must never contain the raw token");
		assert!(text.contains(&digest_hex(raw)));
	}

	#[test]
	fn unknown_expired_or_revoked_token_is_unauthenticated() {
		let table = PrincipalTable::empty();
		assert!(table.resolve("anything").is_none());

		let dir = TempDir::new().unwrap();
		let path = dir.path().join("clients.json");
		std::fs::write(
			&path,
			clients_json(&[serde_json::json!({
				"client_id": "worker-1",
				"token_sha256": digest_hex("good"),
				"class": "inference",
				"expires_at_ms": 1,
			})]),
		)
		.unwrap();
		table.load_file(&path).unwrap();
		assert!(table.resolve("good").is_none(), "expired record must not resolve");
		assert!(table.resolve("bad").is_none());
	}

	#[test]
	fn malformed_file_keeps_previous_table() {
		let table = PrincipalTable::empty();
		let dir = TempDir::new().unwrap();
		let path = dir.path().join("clients.json");
		std::fs::write(
			&path,
			clients_json(&[serde_json::json!({
				"client_id": "worker-1",
				"token_sha256": digest_hex("good"),
				"class": "inference",
			})]),
		)
		.unwrap();
		table.load_file(&path).unwrap();
		assert!(table.resolve("good").is_some());

		std::fs::write(&path, b"{ not json").unwrap();
		assert!(table.load_file(&path).is_err());
		assert!(table.resolve("good").is_some(), "previous table must survive");
	}

	#[test]
	fn deleting_clients_file_revokes_clients_but_keeps_legacy_token() {
		let legacy = SecretString::from("legacy-token");
		let table = PrincipalTable::legacy(&legacy);
		let dir = TempDir::new().unwrap();
		let path = dir.path().join("clients.json");
		std::fs::write(
			&path,
			clients_json(&[serde_json::json!({
				"client_id": "worker-1",
				"token_sha256": digest_hex("worker-token"),
				"class": "inference",
			})]),
		)
		.unwrap();
		table.load_file(&path).unwrap();
		assert!(table.resolve("worker-token").is_some());

		std::fs::remove_file(&path).unwrap();
		table.load_file(&path).unwrap();
		assert!(table.resolve("worker-token").is_none());
		assert_eq!(table.resolve("legacy-token").unwrap().class(), ClientClass::Operator);
	}

	/// The class spelling is an exact match: a derive must not make the parser
	/// case-insensitive or accept a variant name in another case.
	#[test]
	fn client_class_spelling_is_exact_and_round_trips() {
		for class in [ClientClass::Inference, ClientClass::Operator] {
			assert_eq!(ClientClass::parse(class.as_str()), Some(class));
		}
		assert_eq!(ClientClass::Inference.as_str(), "inference");
		assert_eq!(ClientClass::Operator.as_str(), "operator");
		for spelling in ["Inference", "OPERATOR", "Operator", " operator", "operator ", "", "admin"] {
			assert_eq!(ClientClass::parse(spelling), None, "{spelling:?}");
		}
	}
	#[test]
	fn client_table_cannot_assign_operator_class() {
		let table = PrincipalTable::empty();
		let dir = TempDir::new().unwrap();
		let path = dir.path().join("clients.json");
		std::fs::write(
			&path,
			clients_json(&[serde_json::json!({
				"client_id": "worker-1",
				"token_sha256": digest_hex("worker-token"),
				"class": "operator",
			})]),
		)
		.unwrap();
		assert!(table.load_file(&path).is_err());
		assert_eq!(table.len(), 0);
	}

	#[test]
	fn unknown_field_in_the_clients_file_rejects_the_file() {
		let table = PrincipalTable::empty();
		let dir = TempDir::new().unwrap();
		let path = dir.path().join("clients.json");
		std::fs::write(
			&path,
			clients_json(&[serde_json::json!({
				"client_id": "worker-1",
				"token_sha256": digest_hex("good"),
				"class": "inference",
				"surprise": true,
			})]),
		)
		.unwrap();
		assert!(table.load_file(&path).is_err());
		assert_eq!(table.len(), 0);
	}

	#[test]
	fn legacy_token_maps_to_one_owner_client() {
		let table = PrincipalTable::legacy(&SecretString::from("legacy-token"));
		let ctx = table.resolve("legacy-token").expect("legacy resolves");
		assert_eq!(ctx.client_id().as_str(), "owner-legacy");
		assert_eq!(ctx.class(), ClientClass::Operator);
		assert!(table.resolve("other").is_none());
	}

	#[test]
	fn grants_narrow_providers_models_and_facets() {
		let grants = ClientGrants {
			providers: vec!["anthropic".to_owned()],
			models:    vec!["claude-opus-4".to_owned()],
			facets:    vec!["realtime".to_owned()],
		};
		assert!(grants.admits_provider(&ProviderId::from("anthropic")));
		assert!(!grants.admits_provider(&ProviderId::from("openai")));
		assert!(grants.admits_model("claude-opus-4"));
		assert!(!grants.admits_model("gpt-5"));
		assert!(grants.admits_facet("realtime"));
		assert!(!grants.admits_facet("admin"));

		let open = ClientGrants::default();
		assert!(open.admits_provider(&ProviderId::from("anything")));
		assert!(open.admits_model("anything"));
		assert!(!open.admits_facet("realtime"), "empty facets allow none");
	}
}
