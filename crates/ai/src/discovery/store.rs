//! Versioned SQLite cache for secret-free model discovery and provider
//! lifecycle.

use std::{path::Path, time::Duration};

use omp_catalog::{DiscoveredModel, ProviderId};
use omp_core::{Hash32, Str};
use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension as _, TransactionBehavior, params, types};
use serde::{Deserialize, Serialize};
use strum::{Display, EnumString, IntoStaticStr};

// Version 5 gives each cache scope independent generations and lifecycle,
// represents an authoritative empty generation, and repairs the old primary
// keys that omitted `cache_scope`.
const SCHEMA_VERSION: i64 = 5;

// Opens race on the write lock taken by the unconditional schema-version write
// in `DiscoveryStore::open`; a waiter queues instead of failing with
// SQLITE_BUSY. rusqlite defaults to the same 5 s; it stays explicit here. The
// timeout does not cover a DEFERRED transaction that read and then writes:
// those must start IMMEDIATE.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// Secret-free identity of one provider discovery cache namespace.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct DiscoveryCacheKey {
	/// Provider identity.
	pub provider:         ProviderId,
	/// Opaque credential/account or endpoint affinity. Empty means
	/// provider-wide.
	pub credential_scope: Option<Str>,
}

impl DiscoveryCacheKey {
	/// Creates a provider-wide cache identity.
	pub fn provider(provider: impl Into<ProviderId>) -> Self {
		Self { provider: provider.into(), credential_scope: None }
	}

	/// Creates a credential-scoped identity from a non-secret stable affinity.
	pub fn credential(provider: impl Into<ProviderId>, affinity: impl Into<Str>) -> Self {
		Self { provider: provider.into(), credential_scope: Some(affinity.into()) }
	}

	/// Creates an endpoint-scoped identity without persisting URL credentials.
	pub fn endpoint(
		provider: impl Into<ProviderId>,
		endpoint: &super::endpoints::DiscoveryEndpoint,
	) -> Self {
		let mut hasher = Hash32::hasher();
		hasher
			.update(<&'static str>::from(endpoint.kind).as_bytes())
			.update([u8::from(endpoint.inject_openai_v1)])
			.update(endpoint.base_url.as_bytes());
		Self {
			provider:         provider.into(),
			credential_scope: Some(Str::new(hasher.finalize().to_hex().as_str())),
		}
	}

	fn scope(&self) -> &str {
		self.credential_scope.as_deref().unwrap_or_default()
	}
}

/// Provider discovery lifecycle persisted without credential material.
#[derive(
	Clone, Copy, Debug, Display, EnumString, Eq, IntoStaticStr, PartialEq, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case", ascii_case_insensitive)]
pub enum ProviderDiscoveryState {
	/// No probe is in flight.
	Idle,
	/// A process currently owns the probe.
	Probing,
	/// The endpoint failed without proving model absence.
	Failed,
	/// The endpoint rejected the currently leased principal.
	Unauthorized,
	/// A complete generation was published.
	Ready,
}

/// Durable, redaction-safe provider lifecycle annotation.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ProviderLifecycle {
	/// Provider identity.
	pub provider:       ProviderId,
	/// Opaque endpoint/account cache scope.
	pub cache_scope:    Option<Str>,
	/// Current state.
	pub state:          ProviderDiscoveryState,
	/// Stable error classification, never provider response text.
	pub error_code:     Option<Str>,
	/// Last successful or failed observation time.
	pub observed_at_ms: u64,
	/// Advisory retry time. This is not authoritative availability evidence.
	pub retry_at_ms:    Option<u64>,
}

/// One fresh cached provider generation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CachedDiscovery {
	/// Exact cache namespace.
	pub key:           DiscoveryCacheKey,
	/// Atomic generation number.
	pub generation:    u64,
	/// Secret-free normalized rows.
	pub rows:          Vec<DiscoveredModel>,
	/// Expiry time.
	pub expires_at_ms: u64,
}

/// SQLite-backed discovery cache.
pub struct DiscoveryStore {
	connection: Mutex<Connection>,
}

impl DiscoveryStore {
	/// Opens or creates a discovery cache and applies its versioned schema.
	pub fn open(path: &Path) -> Result<Self, DiscoveryStoreError> {
		let connection = Connection::open(path)?;
		connection.busy_timeout(BUSY_TIMEOUT)?;
		connection.pragma_update(None, "journal_mode", "WAL")?;
		connection.execute_batch(
			"CREATE TABLE IF NOT EXISTS discovery_meta (
			  key TEXT PRIMARY KEY,
			  value INTEGER NOT NULL
			);
			 CREATE TABLE IF NOT EXISTS provider_lifecycle (
			  provider TEXT NOT NULL,
			  cache_scope TEXT NOT NULL,
			  state TEXT NOT NULL,
			  error_code TEXT,
			  observed_at_ms INTEGER NOT NULL,
			  retry_at_ms INTEGER,
			  PRIMARY KEY(provider, cache_scope)
			);",
		)?;
		let stored_version = connection
			.query_row("SELECT value FROM discovery_meta WHERE key='schema_version'", [], |row| {
				row.get::<_, i64>(0)
			})
			.optional()?;
		if stored_version != Some(SCHEMA_VERSION) {
			connection.execute_batch(
				"DROP TABLE IF EXISTS discovered_models;
				 DROP TABLE IF EXISTS discovery_generations;
				 DROP TABLE IF EXISTS provider_lifecycle;",
			)?;
		}
		connection.execute_batch(
			"CREATE TABLE IF NOT EXISTS provider_lifecycle (
			  provider TEXT NOT NULL,
			  cache_scope TEXT NOT NULL,
			  state TEXT NOT NULL,
			  error_code TEXT,
			  observed_at_ms INTEGER NOT NULL,
			  retry_at_ms INTEGER,
			  PRIMARY KEY(provider, cache_scope)
			);
			 CREATE TABLE IF NOT EXISTS discovery_generations (
			  provider TEXT NOT NULL,
			  cache_scope TEXT NOT NULL,
			  generation INTEGER NOT NULL,
			  expires_at_ms INTEGER NOT NULL,
			  PRIMARY KEY(provider, cache_scope)
			);
			 CREATE TABLE IF NOT EXISTS discovered_models (
			  provider TEXT NOT NULL,
			  cache_scope TEXT NOT NULL,
			  generation INTEGER NOT NULL,
			  ordinal INTEGER NOT NULL,
			  row_json BLOB NOT NULL,
			  PRIMARY KEY(provider, cache_scope, generation, ordinal)
			);
			 CREATE INDEX IF NOT EXISTS discovered_models_generation
			   ON discovered_models(provider, cache_scope, generation);",
		)?;
		connection.execute(
			"INSERT INTO discovery_meta(key, value) VALUES('schema_version', ?1)
			 ON CONFLICT(key) DO UPDATE SET value=excluded.value",
			[SCHEMA_VERSION],
		)?;
		Ok(Self { connection: Mutex::new(connection) })
	}

	/// Atomically replaces one cache namespace's complete row generation and
	/// updates provider lifecycle state.
	pub fn publish(
		&self,
		key: &DiscoveryCacheKey,
		rows: &[DiscoveredModel],
		now_ms: u64,
		ttl: Duration,
	) -> Result<u64, DiscoveryStoreError> {
		let provider = &key.provider;
		if rows.iter().any(|row| row.provider != *provider) {
			return Err(DiscoveryStoreError::ProviderMismatch);
		}
		let expires_at_ms = now_ms.saturating_add(u64::try_from(ttl.as_millis()).unwrap_or(u64::MAX));
		let mut connection = self.connection.lock();
		// IMMEDIATE: this transaction reads before it writes. A deferred one upgrades
		// read to write and SQLite fails that at once with SQLITE_BUSY instead of
		// running the busy handler.
		let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
		let generation: u64 = transaction
			.query_row(
				"SELECT COALESCE(generation, 0) + 1 FROM discovery_generations
			 WHERE provider=?1 AND cache_scope=?2",
				params![provider.as_str(), key.scope()],
				|row| row.get(0),
			)
			.optional()?
			.unwrap_or(1);
		transaction.execute(
			"DELETE FROM discovered_models WHERE provider=?1 AND cache_scope=?2",
			params![provider.as_str(), key.scope()],
		)?;
		for (ordinal, row) in rows.iter().enumerate() {
			let encoded = serde_json::to_vec(row)?;
			transaction.execute(
				"INSERT INTO discovered_models(
				   provider, cache_scope, generation, ordinal, row_json
				 ) VALUES(?1, ?2, ?3, ?4, ?5)",
				params![provider.as_str(), key.scope(), generation, ordinal as u64, encoded],
			)?;
		}
		transaction.execute(
			"INSERT INTO discovery_generations(provider, cache_scope, generation, expires_at_ms)
			 VALUES(?1, ?2, ?3, ?4)
			 ON CONFLICT(provider, cache_scope) DO UPDATE SET
			   generation=excluded.generation, expires_at_ms=excluded.expires_at_ms",
			params![provider.as_str(), key.scope(), generation, expires_at_ms],
		)?;
		upsert_lifecycle(&transaction, &ProviderLifecycle {
			provider:       provider.to_owned(),
			cache_scope:    key.credential_scope.clone(),
			state:          ProviderDiscoveryState::Ready,
			error_code:     None,
			observed_at_ms: now_ms,
			retry_at_ms:    None,
		})?;
		transaction.commit()?;
		Ok(generation)
	}

	/// Loads the latest unexpired generation after restart.
	pub fn load_fresh(
		&self,
		key: &DiscoveryCacheKey,
		now_ms: u64,
	) -> Result<Option<CachedDiscovery>, DiscoveryStoreError> {
		let connection = self.connection.lock();
		let generation: Option<(u64, u64)> = connection
			.query_row(
				"SELECT generation, expires_at_ms FROM discovery_generations
				 WHERE provider=?1 AND cache_scope=?2 AND expires_at_ms>?3",
				params![key.provider.as_str(), key.scope(), now_ms],
				|row| Ok((row.get(0)?, row.get(1)?)),
			)
			.optional()?;
		let Some((generation, expires_at_ms)) = generation else {
			return Ok(None);
		};
		let mut statement = connection.prepare(
			"SELECT row_json FROM discovered_models
			 WHERE provider=?1 AND cache_scope=?2 AND generation=?3 ORDER BY ordinal",
		)?;
		let encoded = statement
			.query_map(params![key.provider.as_str(), key.scope(), generation], |row| {
				row.get::<_, Vec<u8>>(0)
			})?;
		let mut rows = Vec::new();
		for row in encoded {
			rows.push(serde_json::from_slice(&row?)?);
		}
		Ok(Some(CachedDiscovery { key: key.clone(), generation, rows, expires_at_ms }))
	}

	/// Earliest expiry after `now_ms` among the cached generations: the next
	/// instant a fresh generation turns stale.
	pub fn next_expiry_ms(&self, now_ms: u64) -> Result<Option<u64>, DiscoveryStoreError> {
		Ok(self.connection.lock().query_row(
			"SELECT MIN(expires_at_ms) FROM discovery_generations WHERE expires_at_ms>?1",
			[now_ms],
			|row| row.get::<_, Option<u64>>(0),
		)?)
	}

	/// Invalidates exactly one endpoint/account namespace.
	pub fn invalidate(&self, key: &DiscoveryCacheKey) -> Result<(), DiscoveryStoreError> {
		let mut connection = self.connection.lock();
		let transaction = connection.transaction()?;
		transaction.execute(
			"DELETE FROM discovered_models WHERE provider=?1 AND cache_scope=?2",
			params![key.provider.as_str(), key.scope()],
		)?;
		transaction.execute(
			"DELETE FROM discovery_generations WHERE provider=?1 AND cache_scope=?2",
			params![key.provider.as_str(), key.scope()],
		)?;
		transaction.execute(
			"DELETE FROM provider_lifecycle WHERE provider=?1 AND cache_scope=?2",
			params![key.provider.as_str(), key.scope()],
		)?;
		transaction.commit()?;
		Ok(())
	}

	/// Removes expired generations and their model rows.
	pub fn prune_expired(&self, now_ms: u64) -> Result<usize, DiscoveryStoreError> {
		let mut connection = self.connection.lock();
		// IMMEDIATE for the same read-then-write reason as `publish`.
		let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
		let stale = {
			let mut statement = transaction.prepare(
				"SELECT provider, cache_scope FROM discovery_generations WHERE expires_at_ms<=?1",
			)?;
			statement
				.query_map([now_ms], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?
				.collect::<Result<Vec<_>, _>>()?
		};
		for (provider, scope) in &stale {
			transaction.execute(
				"DELETE FROM discovered_models WHERE provider=?1 AND cache_scope=?2",
				params![provider, scope],
			)?;
			transaction.execute(
				"DELETE FROM provider_lifecycle WHERE provider=?1 AND cache_scope=?2",
				params![provider, scope],
			)?;
		}
		transaction.execute("DELETE FROM discovery_generations WHERE expires_at_ms<=?1", [now_ms])?;
		transaction.commit()?;
		Ok(stale.len())
	}

	/// Persists a lifecycle/error transition separately from non-authoritative
	/// retry timing.
	pub fn set_lifecycle(&self, lifecycle: &ProviderLifecycle) -> Result<(), DiscoveryStoreError> {
		upsert_lifecycle(&self.connection.lock(), lifecycle)
	}

	/// Loads one provider lifecycle annotation.
	pub fn lifecycle(
		&self,
		key: &DiscoveryCacheKey,
	) -> Result<Option<ProviderLifecycle>, DiscoveryStoreError> {
		self
			.connection
			.lock()
			.query_row(
				"SELECT state, error_code, observed_at_ms, retry_at_ms FROM provider_lifecycle
				 WHERE provider=?1 AND cache_scope=?2",
				params![key.provider.as_str(), key.scope()],
				|row| {
					let state: String = row.get(0)?;
					let state = state.parse().map_err(|_| {
						rusqlite::Error::InvalidColumnType(0, "state".to_owned(), types::Type::Text)
					})?;
					Ok(ProviderLifecycle {
						provider: key.provider.clone(),
						cache_scope: key.credential_scope.clone(),
						state,
						error_code: row.get::<_, Option<String>>(1)?.map(Str::from),
						observed_at_ms: row.get(2)?,
						retry_at_ms: row.get(3)?,
					})
				},
			)
			.optional()
			.map_err(DiscoveryStoreError::from)
	}
}

fn upsert_lifecycle(
	connection: &Connection,
	lifecycle: &ProviderLifecycle,
) -> Result<(), DiscoveryStoreError> {
	connection.execute(
		"INSERT INTO provider_lifecycle(
		   provider, cache_scope, state, error_code, observed_at_ms, retry_at_ms
		 ) VALUES(?1, ?2, ?3, ?4, ?5, ?6)
		 ON CONFLICT(provider, cache_scope) DO UPDATE SET
		   state=excluded.state, error_code=excluded.error_code,
		   observed_at_ms=excluded.observed_at_ms, retry_at_ms=excluded.retry_at_ms",
		params![
			lifecycle.provider.as_str(),
			lifecycle.cache_scope.as_deref().unwrap_or_default(),
			<&'static str>::from(lifecycle.state),
			lifecycle.error_code.as_deref(),
			lifecycle.observed_at_ms,
			lifecycle.retry_at_ms,
		],
	)?;
	Ok(())
}

/// Discovery cache failure.
#[derive(Debug, thiserror::Error)]
pub enum DiscoveryStoreError {
	/// SQLite operation failed.
	#[error(transparent)]
	Sqlite(#[from] rusqlite::Error),
	/// Secret-free row serialization failed.
	#[error(transparent)]
	Json(#[from] serde_json::Error),
	/// A row was published under another provider.
	#[error("discovery row provider does not match its generation")]
	ProviderMismatch,
}

#[cfg(test)]
mod tests {
	use std::{
		str,
		sync::atomic::{AtomicBool, Ordering},
		time::Instant,
	};

	use omp_catalog::{
		ModelAvailability, ModelLimits, OperationBits, Price, PriceUnit, RouteId, WireModelId,
	};

	use super::*;

	fn row(provider: &ProviderId<str>) -> DiscoveredModel {
		DiscoveredModel {
			provider:              provider.to_owned(),
			route:                 RouteId::from("route"),
			wire_model:            WireModelId::from("model"),
			aliases:               Box::new([]),
			display_name:          None,
			declared_class:        None,
			declared_operations:   OperationBits::empty(),
			declared_capabilities: None,
			declared_limits:       Some(ModelLimits {
				context_window:        Some(4096),
				maximum_input_tokens:  None,
				maximum_output_tokens: None,
				maximum_batch:         None,
			}),
			declared_pricing:      Box::new([]),
			extended_context_mode: None,
			availability:          Some(ModelAvailability::Available),
			source:                Str::new_static("fixture"),
			observed_at_ms:        Some(1),
			updated_at_ms:         None,
			deprecated:            None,
		}
	}

	/// Set by the busy handler of the contended connection: its write lock
	/// request found the lock held and it is now waiting.
	static WRITER_WAITING: AtomicBool = AtomicBool::new(false);

	fn note_waiting(attempts: i32) -> bool {
		WRITER_WAITING.store(true, Ordering::SeqCst);
		std::thread::sleep(Duration::from_millis(1));
		attempts < 10_000
	}

	/// Runs `operation` on a store whose write has to queue behind a second
	/// connection that holds the database write lock, and releases that lock
	/// only once the operation either waits for it or has already failed.
	fn under_write_lock<T: Send + 'static>(
		operation: impl FnOnce(DiscoveryStore) -> Result<T, DiscoveryStoreError> + Send + 'static,
	) -> Result<T, DiscoveryStoreError> {
		let directory = tempfile::tempdir().expect("directory");
		let path = directory.path().join("models.db");
		let store = DiscoveryStore::open(&path).expect("open");
		store
			.connection
			.lock()
			.busy_handler(Some(note_waiting))
			.expect("busy handler");
		let holder = Connection::open(&path).expect("holder");
		holder
			.execute_batch("BEGIN IMMEDIATE")
			.expect("hold the write lock");
		WRITER_WAITING.store(false, Ordering::SeqCst);
		let running = std::thread::spawn(move || operation(store));
		let deadline = Instant::now() + Duration::from_secs(30);
		while !WRITER_WAITING.load(Ordering::SeqCst) && !running.is_finished() {
			assert!(Instant::now() < deadline, "the operation neither waited nor finished");
			std::thread::sleep(Duration::from_millis(1));
		}
		holder
			.execute_batch("COMMIT")
			.expect("release the write lock");
		running.join().expect("operation thread")
	}

	/// Regression: a transaction that reads before it writes must start as
	/// IMMEDIATE. A DEFERRED one that has read cannot upgrade while another
	/// connection holds the write lock; SQLite then returns SQLITE_BUSY at once
	/// without running the busy handler, so no `busy_timeout` can save it.
	#[test]
	fn read_then_write_transactions_queue_behind_a_competing_writer() {
		let provider = ProviderId::from("local");
		let key = DiscoveryCacheKey::provider(provider.clone());
		let published = under_write_lock({
			let (provider, key) = (provider.clone(), key.clone());
			move |store| {
				let generation =
					store.publish(&key, &[row(&provider)], 100, Duration::from_secs(60))?;
				assert!(store.load_fresh(&key, 101)?.is_some());
				Ok(generation)
			}
		})
		.expect("publish queued behind the writer instead of failing SQLITE_BUSY");
		assert_eq!(published, 1);
		assert_eq!(
			under_write_lock(|store| store.prune_expired(100))
				.expect("prune queued behind the writer instead of failing SQLITE_BUSY"),
			0
		);
	}

	#[test]
	fn cache_survives_reopen_and_ttl_is_non_authoritative() {
		let directory = tempfile::tempdir().expect("directory");
		let path = directory.path().join("models.db");
		let provider = ProviderId::from("local");
		let key = DiscoveryCacheKey::provider(provider.clone());
		{
			let store = DiscoveryStore::open(&path).expect("open");
			let mut priced = row(&provider);
			priced.declared_pricing =
				vec![Price { unit: PriceUnit::MtokCacheRead, nanos_usd: 550_000_000 }, Price {
					unit:      PriceUnit::MtokCacheWrite,
					nanos_usd: 6_875_000_000,
				}]
				.into_boxed_slice();
			store
				.publish(&key, &[priced], 100, Duration::from_secs(1))
				.expect("publish");
		}
		let reopened = DiscoveryStore::open(&path).expect("reopen");
		let cached = reopened
			.load_fresh(&key, 500)
			.expect("load")
			.expect("fresh cache");
		assert_eq!(cached.rows.len(), 1);
		assert_eq!(cached.rows[0].declared_pricing.as_ref(), [
			Price { unit: PriceUnit::MtokCacheRead, nanos_usd: 550_000_000 },
			Price { unit: PriceUnit::MtokCacheWrite, nanos_usd: 6_875_000_000 },
		]);
		assert!(reopened.load_fresh(&key, 1_101).expect("expired").is_none());
		assert_eq!(
			reopened.lifecycle(&key).expect("lifecycle").unwrap().state,
			ProviderDiscoveryState::Ready
		);
	}
	#[test]
	fn next_expiry_is_the_earliest_generation_still_fresh() {
		let directory = tempfile::tempdir().expect("directory");
		let store = DiscoveryStore::open(&directory.path().join("models.db")).expect("open");
		assert_eq!(store.next_expiry_ms(0).expect("empty"), None);
		let early = ProviderId::from("early");
		let late = ProviderId::from("late");
		store
			.publish(
				&DiscoveryCacheKey::provider(early.clone()),
				&[row(&early)],
				100,
				Duration::from_secs(1),
			)
			.expect("publish early");
		store
			.publish(
				&DiscoveryCacheKey::provider(late.clone()),
				&[row(&late)],
				100,
				Duration::from_secs(5),
			)
			.expect("publish late");
		assert_eq!(store.next_expiry_ms(100).expect("both fresh"), Some(1_100));
		assert_eq!(store.next_expiry_ms(1_100).expect("early expired"), Some(5_100));
		assert_eq!(store.next_expiry_ms(5_100).expect("all expired"), None);
	}

	#[test]
	fn pre_pricing_schema_rows_are_invalidated() {
		let directory = tempfile::tempdir().expect("directory");
		let path = directory.path().join("models.db");
		let provider = ProviderId::from("opencode-zen");
		let legacy = Connection::open(&path).expect("legacy database");
		legacy
			.execute_batch(
				"CREATE TABLE discovery_meta (
				   key TEXT PRIMARY KEY,
				   value INTEGER NOT NULL
				 );
				 INSERT INTO discovery_meta(key, value) VALUES('schema_version', 2);
				 CREATE TABLE discovered_models (
				   provider TEXT NOT NULL,
				   generation INTEGER NOT NULL,
				   ordinal INTEGER NOT NULL,
				   row_json BLOB NOT NULL,
				   expires_at_ms INTEGER NOT NULL,
				   PRIMARY KEY(provider, generation, ordinal)
				 );",
			)
			.expect("legacy schema");
		legacy
			.execute(
				"INSERT INTO discovered_models(
				   provider, generation, ordinal, row_json, expires_at_ms
				 ) VALUES(?1, 1, 0, ?2, 1000)",
				params![provider.as_str(), serde_json::to_vec(&row(&provider)).expect("row JSON")],
			)
			.expect("legacy row");
		drop(legacy);

		let store = DiscoveryStore::open(&path).expect("migrate");
		assert!(
			store
				.load_fresh(&DiscoveryCacheKey::provider(provider), 100)
				.expect("load invalidated namespace")
				.is_none()
		);
	}

	#[test]
	fn credential_scopes_are_isolated_without_persisting_credentials() {
		let directory = tempfile::tempdir().expect("directory");
		let path = directory.path().join("models.db");
		let provider = ProviderId::from("github-copilot");
		let first = DiscoveryCacheKey::credential(provider.clone(), "affinity-a");
		let second = DiscoveryCacheKey::credential(provider.clone(), "affinity-b");
		let store = DiscoveryStore::open(&path).expect("open");
		store
			.publish(&first, &[row(&provider)], 100, Duration::from_secs(60))
			.expect("publish first scoped cache");
		store
			.publish(&second, &[row(&provider)], 100, Duration::from_secs(60))
			.expect("publish second scoped cache");
		assert!(
			store
				.load_fresh(&first, 101)
				.expect("first scope")
				.is_some()
		);
		assert!(
			store
				.load_fresh(&second, 101)
				.expect("second scope")
				.is_some()
		);
		let encoded: Vec<u8> = store
			.connection
			.lock()
			.query_row(
				"SELECT row_json FROM discovered_models WHERE provider=?1 AND cache_scope=?2",
				params![provider.as_str(), first.scope()],
				|row| row.get(0),
			)
			.expect("cached row");
		let encoded = str::from_utf8(&encoded).expect("JSON text");
		assert!(!encoded.contains("authorization"));
		assert!(!encoded.contains("headers"));
		assert!(!encoded.contains("credential-secret"));
	}

	#[test]
	fn endpoint_cache_identity_is_secret_free_and_invalidates_on_configuration_change() {
		let first = crate::discovery::configured_endpoint_with_options(
			crate::discovery::DiscoveryEndpointKind::OpenAi,
			"https://user:password@models.example/v3/compat?token=secret",
			None,
			Some(false),
		)
		.expect("first endpoint");
		let second = crate::discovery::configured_endpoint_with_options(
			crate::discovery::DiscoveryEndpointKind::OpenAi,
			"https://models.example/v3/compat?token=other",
			None,
			Some(false),
		)
		.expect("second endpoint");
		let first = DiscoveryCacheKey::endpoint("proxy", &first);
		let second = DiscoveryCacheKey::endpoint("proxy", &second);
		assert_ne!(first, second);
		assert!(!first.scope().contains("password"));
		assert!(!first.scope().contains("secret"));
		assert_eq!(first.scope().len(), 64);
	}

	#[test]
	fn empty_generation_replaces_stale_rows_and_explicit_invalidation_removes_it() {
		let directory = tempfile::tempdir().expect("directory");
		let path = directory.path().join("models.db");
		let provider = ProviderId::from("ollama");
		let key = DiscoveryCacheKey::provider(provider.clone());
		let store = DiscoveryStore::open(&path).expect("open");
		store
			.publish(&key, &[row(&provider)], 100, Duration::from_secs(60))
			.expect("publish populated generation");
		let generation = store
			.publish(&key, &[], 200, Duration::from_secs(60))
			.expect("publish authoritative empty generation");
		let cached = store
			.load_fresh(&key, 201)
			.expect("load")
			.expect("empty generation remains representable");
		assert_eq!(cached.generation, generation);
		assert!(cached.rows.is_empty());
		store.invalidate(&key).expect("invalidate");
		assert!(
			store
				.load_fresh(&key, 201)
				.expect("load after invalidation")
				.is_none()
		);
	}
}
