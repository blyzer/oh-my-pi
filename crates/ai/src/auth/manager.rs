//! Direct authentication-operation manager shared by every registry route.

use std::{
	collections::{BTreeMap, BTreeSet},
	fmt,
	sync::{
		Arc,
		atomic::{AtomicU64, Ordering},
	},
	time::{self, SystemTime, UNIX_EPOCH},
};

use flume::Sender;
use futures::future::{BoxFuture, Either, FutureExt as _};
use http::HeaderValue;
use omp_catalog::{
	AuthSpecId, Catalog, ProviderId,
	provider::{AuthSpecKind, OAuthExchangeKind, OAuthFlowSpec},
};
use omp_core::{ExposeSecret as _, Secret, SecretBox, SecretString, Str, sf};
use parking_lot::Mutex;
use zeroize::Zeroizing;

use super::{
	AuditedCredentialReveal, AuthRejection, AuthSpec, CredentialBroker, CredentialError,
	CredentialFuture, CredentialKind, CredentialLease, CredentialMetadata, CredentialNeed,
	CredentialOrigin, CredentialSource, CredentialStore, CredentialWrite, KeyError, LeaseMeta,
	LoginChannelError, OAuthClientSpec, OAuthClock, OAuthCredentialImport,
	OAuthCredentialManagerError, OAuthCustomDispatchError, OAuthCustomDispatcher, OAuthCustomSpec,
	OAuthEngine, OAuthError, OAuthHttpClient, OAuthHttpRequest, OAuthHttpResponse, OAuthParameter,
	OAuthTransportError, PROVIDER_NAME_PARAMETER, ScopedCredentialGrant, ScopedCredentialToken,
	StoreError,
	broker::{
		leased_static_secret_kind, provider_accepts_kind, static_secret_kind,
		stored_static_secret_kind, unleased_login_remedy,
	},
	credential_ready, default_login_channels,
	store::OAUTH_RENEWABLE_KIND,
};
use crate::{
	account::{
		AccountName, AccountPin, AccountPool, AccountPoolEvent, AccountRecord,
		AccountStateStoreError, CredentialFreshness, RateWindowId, RefreshCoordinator,
		RefreshErrorKind, RefreshRequest, SessionAccountPins, TerminalRefreshCode,
	},
	answer::{
		AccountState, AccountSummary, AuthAnswer, AuthEvent, AuthPrompt, AuthPromptKind,
		AuthResponse, AuthSession,
	},
	call::{AccountRoutingContext, AuthInput, AuthMethod, AuthRequest, LoginRequest},
	codec::{CredentialDisabledObservation, ProviderRefreshReason, ProviderResponseHooks},
	error::{CredentialFailure, Error, ErrorDetail, ErrorKind, ErrorPhase, RetryAction},
	id::{AccountId, LoginSessionId, PrincipalId, ProjectId, RegionId},
	receipt::ExecutionReceipt,
	session::CredentialAffinityDigest,
};

/// One-way credential ingress owned by an authenticated CONTROL authority.
pub struct CredentialControlWrite {
	/// Provider namespace already admitted by the extension grant.
	pub provider:      ProviderId,
	/// Stable authenticated principal for the stored account.
	pub principal:     PrincipalId,
	/// Optional non-secret provider identity used for account rotation.
	pub identity:      Option<Str>,
	/// Credential shape retained with the encrypted envelope.
	pub kind:          Str,
	/// Secret bytes crossing only the explicit ingress boundary.
	pub secret:        Secret,
	/// Optional absolute expiration.
	pub expires_at_ms: Option<u64>,
}

/// Renewable OAuth ingress owned by an authenticated CONTROL authority.
pub struct OAuthControlImport {
	/// Provider namespace already admitted by the extension grant.
	pub provider:      ProviderId,
	/// Stable authenticated principal for the stored account.
	pub principal:     PrincipalId,
	/// Optional non-secret provider identity used for account rotation.
	pub identity:      Option<Str>,
	/// Current access token, absent when immediate refresh is required.
	pub access_token:  Option<SecretString>,
	/// Renewable refresh token.
	pub refresh_token: SecretString,
	/// Optional absolute access-token expiration.
	pub expires_at_ms: Option<u64>,
	/// Cloud project a provider routes every request through, when the login
	/// that minted the grant discovered one (Cloud Code Assist). It becomes
	/// the account's routing project, as an interactive login's does.
	pub project:       Option<ProjectId>,
	/// Optional authenticated audit evidence for extension CONTROL imports.
	pub audit:         Option<super::AuditedCredentialImport>,
}

/// One stored secret [`AuthControlHandle::repair_static_secret_kinds`]
/// re-stores under the kind its provider's routes lease.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SecretKindRepair {
	/// Repaired account.
	pub account:  AccountId,
	/// Provider the account authenticates.
	pub provider: ProviderId,
	/// Kind the secret was stored under, as the row spelled it.
	pub stored:   Str,
	/// Kind it is stored under now.
	pub repaired: CredentialKind,
}

/// What one [`AuthControlHandle::repair_static_secret_kinds`] pass did.
#[derive(Debug, Default)]
pub struct SecretKindRepairs {
	/// Rows this pass re-stored under the kind their provider's routes lease.
	pub repaired:           Vec<SecretKindRepair>,
	/// Rows another writer re-stored under that kind first: this pass's write
	/// lost the generation check, and the row then already had the kind.
	pub restored_elsewhere: Vec<SecretKindRepair>,
	/// Rows whose repair failed; each error says what the row was left as.
	pub failed:             Vec<SecretKindRepairFailure>,
}

/// A row [`AuthControlHandle::repair_static_secret_kinds`] could not finish
/// repairing.
#[derive(Debug)]
pub struct SecretKindRepairFailure {
	/// The repair the row needed.
	pub repair: SecretKindRepair,
	/// Why it failed, and what the row was left as.
	pub error:  SecretKindRepairError,
}

/// Why a stored-kind repair of one row failed, and what it left behind.
#[derive(Debug, thiserror::Error)]
pub enum SecretKindRepairError {
	/// The row was not re-stored and keeps its stored kind, so a later pass
	/// tries it again: it cannot be decrypted (the key source is unavailable,
	/// or the row was sealed under a key the source does not hold), or another
	/// writer changed it first and left it under another kind.
	#[error("the credential was not re-stored and keeps its stored kind")]
	NotRestored(#[source] StoreError),
	/// The row was re-stored under the new kind as `generation`, but the
	/// account pool did not take that generation: another process removed the
	/// account or recorded a newer generation. A later pass does not try the
	/// row again, since its kind is right now.
	#[error(
		"the credential was re-stored as generation {generation}, but the account pool did not take \
		 that generation"
	)]
	PoolRefused {
		/// Generation of the re-stored row.
		generation: u64,
	},
	/// The row was re-stored under the new kind as `generation`, but the
	/// account state store failed to record that generation. A later pass does
	/// not try the row again, since its kind is right now; until the pool
	/// records a newer generation, a rejection recorded against the earlier one
	/// stays in force.
	#[error(
		"the credential was re-stored as generation {generation}, but the account state could not \
		 record that generation"
	)]
	PoolUnwritable {
		/// Generation of the re-stored row.
		generation: u64,
		/// Why the account state store failed.
		#[source]
		source:     AccountStateStoreError,
	},
}

/// Who re-stored a row [`AuthControlHandle::repair_static_secret_kinds`]
/// needed to re-store.
enum RestoredBy {
	/// This pass.
	ThisPass,
	/// Another writer, whose write won the generation check.
	AnotherWriter,
}

/// Narrow control-plane handle over the live authentication manager.
///
/// It retains the same encrypted store and durable account pool as inference;
/// no credential or lifecycle state is projected into a second owner.
#[derive(Clone)]
pub struct AuthControlHandle {
	manager: AuthManager,
}

impl AuthControlHandle {
	/// Control-only handle over durable credential and account state.
	///
	/// It carries no login engines and refuses refresh, so it serves offline
	/// writers (the one-shot v1 importer run by `omp config import-v1`) that
	/// persist accounts before any inference stack exists. A later production
	/// stack over the same stores observes every account written through it.
	pub fn offline(
		catalog: Arc<Catalog>,
		store: Arc<CredentialStore>,
		accounts: AccountPool,
	) -> Result<Self, super::CredentialBrokerError> {
		let broker = CredentialBroker::system(&catalog, super::CredentialBrokerEngines::default())?;
		let manager = AuthManager {
			catalog,
			store,
			broker,
			accounts,
			affinity: None,
			login: Arc::new(BTreeMap::new()),
			refresh: Arc::new(OfflineRefresh),
			sessions: Arc::new(Mutex::new(BTreeMap::new())),
			provider_hooks: Arc::new(Mutex::new(ProviderResponseHooks::default())),
		};
		Ok(manager.control_handle())
	}

	/// Subscribes to future secret-free mutations of the canonical account pool.
	pub fn subscribe(&self) -> tokio::sync::broadcast::Receiver<AccountPoolEvent> {
		self.manager.accounts.subscribe()
	}

	/// Lists live secret-free account records in deterministic order.
	pub fn accounts(&self, provider: Option<&ProviderId<str>>) -> Vec<AccountRecord> {
		self
			.manager
			.accounts
			.accounts()
			.into_iter()
			.filter(|record| provider.is_none_or(|provider| provider == &record.provider))
			.collect()
	}

	/// The user-chosen name of `account`, if it has one.
	pub fn account_name(&self, account: &AccountId<str>) -> Option<AccountName> {
		self.manager.accounts.name(account)
	}

	/// Returns encrypted-store metadata without materializing secret bytes.
	pub fn metadata(
		&self,
		account: &AccountId<str>,
	) -> Result<Option<CredentialMetadata>, StoreError> {
		self.manager.store.metadata(account)
	}

	/// Atomically persists one scalar credential and updates the shared pool.
	///
	/// A static secret is stored under a kind its provider's routes lease
	/// ([`stored_static_secret_kind`]); `write.kind` may use the store's
	/// spelling or the extension SDK's (`api_key`, `session`). An API key or
	/// bearer token moves to the other kind only where both are sent alike: an
	/// API key is stored as `bearer` for a provider whose routes take only a
	/// bearer token, and a bearer token as `api-key` where the routes take a
	/// key only as `Authorization: Bearer` (a `models.toml` `apiKey` auth), both
	/// only for a provider whose bundled routes take no key of their own and no
	/// bearer credential only through OAuth or application-default credentials.
	/// Every other key or token keeps the written kind, so removing a
	/// `models.toml` auth never changes how a stored secret is sent; one whose
	/// kind no route leases under this configuration is stored all the same
	/// (an importer's key is the right one once the auth is removed) and logged
	/// as a warning, and its requests report a kind mismatch. Native `/login`
	/// refuses such a secret instead ([`SecretLoginEngine`]). Any other kind is
	/// stored as written. The returned metadata carries the kind stored.
	pub fn store(
		&self,
		write: CredentialControlWrite,
	) -> Result<(CredentialMetadata, AccountRecord), StoreError> {
		let identity = write
			.identity
			.unwrap_or_else(|| Str::from(write.principal.as_str()));
		let account = AccountId::from(format!("{}:{identity}", write.provider));
		let now_ms = SystemTime::now()
			.duration_since(UNIX_EPOCH)
			.map_err(|_| StoreError::InvalidTime)?
			.as_millis()
			.try_into()
			.map_err(|_| StoreError::InvalidTime)?;
		let secret = write
			.secret
			.expose(|bytes| SecretBox::new(Box::new(bytes.to_vec())));
		let catalog = &self.manager.catalog;
		let stored = stored_static_secret_kind(catalog, &write.provider, &write.kind);
		let metadata = self.manager.store.put(CredentialWrite {
			account_id: &account,
			principal_id: &write.principal,
			kind: stored.map_or(write.kind.as_str(), |kind| kind.into()),
			secret: &secret,
			expires_at_ms: write.expires_at_ms,
			origin: CredentialOrigin::Persistent,
			now_ms,
			expected_generation: self
				.manager
				.store
				.metadata(&account)?
				.map(|row| row.generation),
		})?;
		// A key or token is kept under its kind so that removing a
		// `models.toml` auth never changes how it is sent, even when no route
		// leases that kind under this configuration.
		if let Some(kind) = stored
			&& !provider_accepts_kind(catalog, &write.provider, kind)
		{
			let kind: &'static str = kind.into();
			tracing::warn!(
				account = metadata.account_id.as_str(),
				kind,
				"stored a credential under a kind no route of its provider takes under the current \
				 configuration; its requests report kind_mismatch until one does"
			);
		}
		let record =
			self.account_record(account, write.principal, write.provider, metadata.generation);
		self
			.manager
			.accounts
			.upsert(record.clone())
			.map_err(|_| StoreError::AccountState)?;
		Ok((metadata, record))
	}

	/// Imports renewable OAuth material into the canonical opaque bundle.
	pub fn import_oauth(
		&self,
		import: OAuthControlImport,
	) -> Result<(CredentialMetadata, AccountRecord), StoreError> {
		let identity = import
			.identity
			.unwrap_or_else(|| Str::from(import.principal.as_str()));
		let account = AccountId::from(format!("{}:{identity}", import.provider));
		// Routing an interactive login derives from its token set: the
		// workspace residency claim of the access token, and the project.
		let routing = AccountRoutingContext {
			project: import.project,
			region: import
				.access_token
				.as_ref()
				.and_then(|token| super::oauth::codex_residency(token.expose_secret()))
				.map(RegionId::new),
			..AccountRoutingContext::default()
		};
		let imported_at = SystemTime::now();
		let expires_at = match import.expires_at_ms {
			Some(millis) => UNIX_EPOCH
				.checked_add(time::Duration::from_millis(millis))
				.ok_or(StoreError::InvalidTime)?,
			None => imported_at,
		};
		let metadata = self.manager.store.import_oauth_bundle_with_audit(
			OAuthCredentialImport {
				account_id: account.clone(),
				principal_id: import.principal.clone(),
				access_token: import
					.access_token
					.unwrap_or_else(|| SecretString::from("")),
				refresh_token: import.refresh_token,
				expires_at,
				imported_at,
				origin: CredentialOrigin::Persistent,
			},
			import.audit.as_ref(),
		)?;
		let mut record =
			self.account_record(account, import.principal, import.provider, metadata.generation);
		record.routing = routing;
		self
			.manager
			.accounts
			.upsert(record.clone())
			.map_err(|_| StoreError::AccountState)?;
		Ok((metadata, record))
	}

	/// The encrypted store this handle writes, for control-plane importers
	/// that persist records in a format this crate does not own (MCP OAuth
	/// grants, which the environment host encodes).
	pub const fn credential_store(&self) -> &Arc<CredentialStore> {
		&self.manager.store
	}

	/// Re-stores every static secret whose stored kind is not the one
	/// [`Self::store`] writes for it now ([`stored_static_secret_kind`]).
	///
	/// Rows end up under a kind their provider's routes reject
	/// ([`CredentialError::KindMismatch`]) when an earlier writer stored them
	/// so (v1 importers stored every API key as `api-key`, `/login` stored the
	/// kind the provider declares even where a `models.toml` auth replaced its
	/// routes' own, extension logins and `omp.creds` stores kept the SDK
	/// spellings `api_key` and `session` no lease reads), or when a catalog or
	/// `models.toml` change replaced the authentication the routes lease. A
	/// key or token is only ever moved where [`Self::store`] would move it, so
	/// a row of a provider whose bundled routes take a key, or a bearer
	/// credential only through OAuth or application-default credentials, keeps
	/// its kind whatever a `models.toml` auth says, and after a launch without
	/// the auth every row leases as one written without it. The kind is
	/// authenticated with the ciphertext, so a repair decrypts the secret and
	/// writes it again under a new generation; the account keeps its principal
	/// and expiry, and only its pool generation changes. Rows already stored
	/// under the right kind, rows of accounts the pool does not hold, and kinds
	/// that are no static secret are left alone, so under one catalog a second
	/// call repairs nothing and decrypts nothing.
	///
	/// Each row is repaired on its own, and the rows after a failed one are
	/// still repaired. A row that cannot be re-stored (it cannot be decrypted,
	/// or another writer changed it first and left it under another kind)
	/// keeps its kind and is reported in [`SecretKindRepairs::failed`], and a
	/// later pass tries it again. A row another writer re-stored under the
	/// kind first is reported in [`SecretKindRepairs::restored_elsewhere`]. A
	/// re-stored row whose new generation the account pool then does not take
	/// is reported as failed too ([`SecretKindRepairError::PoolRefused`],
	/// [`SecretKindRepairError::PoolUnwritable`]), although its kind is right
	/// and no later pass tries it again.
	///
	/// # Errors
	///
	/// Returns the store failure listing the stored rows' metadata; nothing is
	/// repaired then.
	pub fn repair_static_secret_kinds(&self) -> Result<SecretKindRepairs, StoreError> {
		let mut outcome = SecretKindRepairs::default();
		for (metadata, record, repaired) in self.mismatched_static_secrets()? {
			let restored = self.restore_static_secret(&metadata, &record, repaired);
			let repair = SecretKindRepair {
				account: metadata.account_id,
				provider: record.provider,
				stored: metadata.kind,
				repaired,
			};
			match restored {
				Ok(RestoredBy::ThisPass) => outcome.repaired.push(repair),
				Ok(RestoredBy::AnotherWriter) => outcome.restored_elsewhere.push(repair),
				Err(error) => outcome
					.failed
					.push(SecretKindRepairFailure { repair, error }),
			}
		}
		Ok(outcome)
	}

	/// Re-encrypts the secret of the row `metadata` describes under `kind`,
	/// unless another writer changed the row since `metadata` was read, and
	/// moves the account's pool generation to the new row's.
	///
	/// When another writer changed the row and it now has `kind`, that writer
	/// re-stored it ([`RestoredBy::AnotherWriter`]), as when two launches
	/// start together.
	fn restore_static_secret(
		&self,
		metadata: &CredentialMetadata,
		record: &AccountRecord,
		kind: CredentialKind,
	) -> Result<RestoredBy, SecretKindRepairError> {
		let store = &self.manager.store;
		let secret = store
			.get(&metadata.account_id)
			.map_err(SecretKindRepairError::NotRestored)?
			.secret;
		let now_ms = SystemTime::now()
			.duration_since(UNIX_EPOCH)
			.ok()
			.and_then(|now| now.as_millis().try_into().ok())
			.ok_or(SecretKindRepairError::NotRestored(StoreError::InvalidTime))?;
		let written = match store.put(CredentialWrite {
			account_id: &metadata.account_id,
			principal_id: &metadata.principal_id,
			kind: kind.into(),
			secret: &secret,
			expires_at_ms: metadata.expires_at_ms,
			origin: CredentialOrigin::Persistent,
			now_ms,
			expected_generation: Some(metadata.generation),
		}) {
			Ok(written) => written,
			Err(StoreError::GenerationConflict)
				if store.metadata(&metadata.account_id).is_ok_and(|row| {
					row.is_some_and(|row| row.kind.as_str() == <&'static str>::from(kind))
				}) =>
			{
				return Ok(RestoredBy::AnotherWriter);
			},
			Err(error) => return Err(SecretKindRepairError::NotRestored(error)),
		};
		// Only the generation moves: an enable, disable, or route change
		// another process made since this handle loaded the pool stays.
		match self.manager.accounts.update_credential_generation(
			&metadata.account_id,
			&record.principal,
			written.generation,
		) {
			Ok(true) => Ok(RestoredBy::ThisPass),
			Ok(false) => Err(SecretKindRepairError::PoolRefused { generation: written.generation }),
			Err(source) => {
				Err(SecretKindRepairError::PoolUnwritable { generation: written.generation, source })
			},
		}
	}

	/// Every stored row of an account the pool holds whose kind differs from
	/// the static-secret kind [`Self::store`] writes for it now, with that
	/// account and kind.
	fn mismatched_static_secrets(
		&self,
	) -> Result<
		impl Iterator<Item = (CredentialMetadata, AccountRecord, CredentialKind)> + '_,
		StoreError,
	> {
		let catalog = &self.manager.catalog;
		Ok(self
			.manager
			.store
			.list_metadata()?
			.into_iter()
			.filter_map(move |metadata| {
				let record = self.manager.accounts.account(&metadata.account_id)?;
				let repaired = stored_static_secret_kind(catalog, &record.provider, &metadata.kind)?;
				(<&'static str>::from(repaired) != metadata.kind.as_str())
					.then_some((metadata, record, repaired))
			}))
	}

	/// Enables or disables an account in the one durable account pool.
	pub fn set_enabled(
		&self,
		account: &AccountId<str>,
		enabled: bool,
		cause: Option<&str>,
	) -> Result<AccountRecord, StoreError> {
		if !self
			.manager
			.accounts
			.set_enabled(account, enabled)
			.map_err(|_| StoreError::AccountState)?
		{
			return Err(StoreError::NotFound);
		}
		let record = self
			.manager
			.accounts
			.account(account)
			.ok_or(StoreError::NotFound)?;
		if !enabled {
			let hooks = self.manager.provider_hooks.lock().clone();
			if hooks.credential_disabled_subscribed() {
				hooks.observe_credential_disabled(CredentialDisabledObservation {
					provider:      record.provider.clone(),
					account:       Some(record.account.clone()),
					cause:         Str::new(cause.unwrap_or("disabled")),
					child_session: disabling_child(),
				});
			}
		}
		Ok(record)
	}

	/// Durably records one client-observed rate block.
	pub fn report_block(
		&self,
		account: &AccountId<str>,
		scope: impl Into<Str>,
		until: SystemTime,
	) -> Result<(), StoreError> {
		if self.manager.accounts.account(account).is_none() {
			return Err(StoreError::NotFound);
		}
		self
			.manager
			.accounts
			.record_rate_429(
				account.to_owned(),
				RateWindowId::new(scope),
				Some(until),
				SystemTime::now(),
			)
			.map_err(|_| StoreError::AccountState)
	}

	/// Returns live durable block metadata without exposing credentials.
	pub fn blocks(&self, account: &AccountId<str>) -> Vec<(Str, u64)> {
		let now = SystemTime::now();
		let rate = self.manager.accounts.rate_state(account);
		rate
			.windows()
			.filter_map(|(scope, window)| {
				let until = window
					.retry_at
					.map(|sample| sample.value)
					.into_iter()
					.chain(window.reset_at.map(|sample| sample.value))
					.filter(|until| *until > now)
					.max()?;
				let millis = until
					.duration_since(UNIX_EPOCH)
					.ok()?
					.as_millis()
					.try_into()
					.ok()?;
				Some((Str::from(scope.as_str()), millis))
			})
			.collect()
	}

	/// Clears selected durable block scopes, or every scope when empty.
	pub fn clear_blocks(&self, account: &AccountId<str>, scopes: &[Str]) -> Result<(), StoreError> {
		if self.manager.accounts.account(account).is_none() {
			return Err(StoreError::NotFound);
		}
		self
			.manager
			.accounts
			.clear_rate(account, scopes)
			.map_err(|_| StoreError::AccountState)
	}

	/// Invalidates cached provider usage observations.
	pub fn invalidate_usage(
		&self,
		provider: Option<&ProviderId<str>>,
		account: Option<&AccountId<str>>,
	) -> Result<(), StoreError> {
		self
			.manager
			.accounts
			.invalidate_usage(provider, account)
			.map_err(|_| StoreError::AccountState)
	}

	/// Mints one idempotent scoped token from the credential store's durable
	/// grant ledger.
	pub fn mint_scoped_token(
		&self,
		account: &AccountId<str>,
		grant: &ScopedCredentialGrant,
	) -> Result<ScopedCredentialToken, StoreError> {
		self.manager.store.mint_scoped_token(account, grant)
	}

	/// Mints or replays a scoped token while preserving the expiration recorded
	/// by the first RPC attempt.
	pub fn mint_scoped_token_replay(
		&self,
		account: &AccountId<str>,
		grant: &ScopedCredentialGrant,
	) -> Result<ScopedCredentialToken, StoreError> {
		self.manager.store.mint_scoped_token_replay(account, grant)
	}

	/// Forces refresh through the manager's existing single-flight engine.
	pub async fn refresh(&self, account: AccountId) -> Result<CredentialMetadata, Error> {
		self
			.manager
			.execute(AuthRequest::Refresh { account: account.clone() })
			.await?;
		self
			.manager
			.store
			.metadata(&account)
			.map_err(|_| auth_store_failure())?
			.ok_or_else(auth_not_found)
	}

	/// Deletes encrypted material and removes the shared live account.
	pub async fn delete(&self, account: AccountId) -> Result<(), Error> {
		self
			.manager
			.execute(AuthRequest::Logout { account })
			.await
			.map(|_| ())
	}

	/// Exposes a temporary secret only after the encrypted store commits audit.
	pub fn reveal<R>(
		&self,
		account: &AccountId<str>,
		audit: &AuditedCredentialReveal,
		use_secret: impl FnOnce(&Secret) -> R,
	) -> Result<R, StoreError> {
		self
			.manager
			.store
			.with_audited_secret(account, audit, use_secret)
	}

	fn account_record(
		&self,
		account: AccountId,
		principal: PrincipalId,
		provider: ProviderId,
		generation: u64,
	) -> AccountRecord {
		let routes = self
			.manager
			.catalog
			.routes()
			.iter()
			.filter(|route| route.provider == provider)
			.map(|route| route.id.clone())
			.collect();
		AccountRecord {
			account,
			principal,
			provider,
			routes,
			enabled: true,
			credential_generation: generation,
			routing: AccountRoutingContext::default(),
		}
	}
}

/// Inference-owned keyed resolver for journal-safe credential affinity.
///
/// The key is retained only in process-owned credential state. Journals receive
/// the resulting digest, never account ids, principals, or key bytes.
#[derive(Clone)]
pub struct CredentialAffinityResolver {
	key: Zeroizing<[u8; 32]>,
}

impl fmt::Debug for CredentialAffinityResolver {
	fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
		formatter
			.debug_struct("CredentialAffinityResolver")
			.field("key", &"[REDACTED]")
			.finish()
	}
}

/// Failure restoring one opaque affinity against the live credential catalog.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum CredentialAffinityError {
	/// No live account has the persisted affinity.
	#[error("credential affinity no longer matches an available account")]
	NotFound,
	/// More than one live account matched, so selecting either would be unsafe.
	#[error("credential affinity matched multiple accounts")]
	Ambiguous,
}

impl CredentialAffinityResolver {
	/// Creates a resolver from credential-authority-owned random bytes.
	pub fn new(key: [u8; 32]) -> Self {
		Self { key: Zeroizing::new(key) }
	}

	/// Computes opaque affinity for one inference-owned account record.
	pub fn digest(&self, account: &AccountRecord) -> CredentialAffinityDigest {
		CredentialAffinityDigest::derive(
			&self.key,
			&account.provider,
			&account.account,
			&account.principal,
		)
	}

	/// Resolves recorded session pins against the live account pool. A pin
	/// whose digest no longer names exactly one account of its provider
	/// (removed, ambiguous, or malformed) becomes [`AccountPin::Unresolved`],
	/// which no account satisfies.
	pub fn session_pins(&self, pool: &AccountPool, recorded: &omp_con::Kv) -> SessionAccountPins {
		SessionAccountPins::new(crate::account::recorded_pins(recorded).map(|(provider, digest)| {
			let pin = digest
				.and_then(|digest| self.resolve(pool, &provider, &digest).ok())
				.map_or(AccountPin::Unresolved, |record| AccountPin::Account(record.account));
			(provider, pin)
		}))
	}

	/// Restores exactly one live account from opaque journal evidence.
	pub fn resolve(
		&self,
		pool: &AccountPool,
		provider: &omp_catalog::ProviderId<str>,
		affinity: &CredentialAffinityDigest,
	) -> Result<AccountRecord, CredentialAffinityError> {
		let mut matched = pool
			.accounts()
			.into_iter()
			.filter(|account| &account.provider == provider && self.digest(account) == *affinity);
		let account = matched.next().ok_or(CredentialAffinityError::NotFound)?;
		if matched.next().is_some() {
			return Err(CredentialAffinityError::Ambiguous);
		}
		Ok(account)
	}
}
/// One constructed engine for a typed public login method.
pub trait AuthLoginEngine: Send + Sync {
	/// Public login method implemented by this engine.
	fn method(&self) -> AuthMethod;
	/// Returns whether this engine supports the provider.
	///
	/// Provider-scoped engines must be registered before generic engines for
	/// the same method because dispatch selects the first supporting engine.
	fn supports(&self, provider: &omp_catalog::ProviderId<str>) -> bool;

	/// Begins the exact catalog-selected authentication specification.
	fn begin(
		&self,
		request: LoginRequest,
		spec: AuthSpecId,
	) -> BoxFuture<'_, Result<AuthSession, Error>>;
}

/// Constructed credential refresher used by direct authentication operations.
pub trait AuthRefreshEngine: Send + Sync {
	/// Refreshes one exact account and returns its secret-free state.
	fn refresh(&self, account: AccountId) -> BoxFuture<'_, Result<AccountSummary, Error>>;
	/// Binds the session extension hook sink used by automatic refreshes.
	fn bind_provider_hooks(&self, _hooks: ProviderResponseHooks) {}
}

/// Construction failure for a static secret login engine.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[error("secret login engine supports only API-key or session-token methods")]
pub struct SecretLoginEngineError;

/// Concrete bounded login engine for caller-labeled API keys and session
/// tokens.
///
/// A secret is stored under the kind [`AuthControlHandle::store`] stores it
/// under. When no route of the provider leases that kind under the current
/// catalog and `models.toml` (Anthropic's key under `auth = "bearer"`), the
/// login is refused before it prompts, with
/// [`ErrorDetail::LoginKindNotLeased`] naming the environment variable the
/// routes read, instead of storing a secret every request would fail on.
#[derive(Clone)]
pub struct SecretLoginEngine {
	method:          AuthMethod,
	principal_label: Str,
	catalog:         Arc<Catalog>,
	store:           Arc<CredentialStore>,
	accounts:        AccountPool,
}

impl SecretLoginEngine {
	/// Constructs a persistent secret login engine with an explicit non-secret
	/// principal label.
	pub fn new(
		method: AuthMethod,
		principal_label: Str,
		catalog: Arc<Catalog>,
		store: Arc<CredentialStore>,
		accounts: AccountPool,
	) -> Result<Self, SecretLoginEngineError> {
		if !matches!(method, AuthMethod::ApiKey | AuthMethod::SessionToken)
			|| principal_label.is_empty()
		{
			return Err(SecretLoginEngineError);
		}
		Ok(Self { method, principal_label, catalog, store, accounts })
	}
}

impl AuthLoginEngine for SecretLoginEngine {
	fn method(&self) -> AuthMethod {
		self.method
	}

	fn supports(&self, _provider: &omp_catalog::ProviderId<str>) -> bool {
		true
	}

	fn begin(
		&self,
		request: LoginRequest,
		spec: AuthSpecId,
	) -> BoxFuture<'_, Result<AuthSession, Error>> {
		let catalog = Arc::clone(&self.catalog);
		let store = Arc::clone(&self.store);
		let accounts = self.accounts.clone();
		let principal_label = self.principal_label.clone();
		let method = self.method;
		async move {
			let auth = catalog.auth_spec(&spec).ok_or_else(auth_not_found)?;
			let ((AuthMethod::ApiKey, Some(kind @ (CredentialKind::ApiKey | CredentialKind::Bearer)))
			| (AuthMethod::SessionToken, Some(kind @ CredentialKind::SessionToken))) =
				(method, static_secret_kind(auth.kind))
			else {
				return Err(auth_unavailable());
			};
			// `spec` is the provider's declared authentication; its routes may
			// lease another (a `models.toml` auth replaces theirs), and the
			// secret is stored under the kind every control write stores it
			// under. A kind none of them leases is refused before the prompt:
			// stored, every request would fail on it.
			let kind = leased_static_secret_kind(&catalog, &request.provider, kind).unwrap_or(kind);
			if let Some(remedy) = unleased_login_remedy(&catalog, &request.provider, kind) {
				return Err(login_kind_not_leased(request.provider, kind, remedy));
			}
			let credential_kind: &'static str = kind.into();
			let provider = catalog
				.provider(&request.provider)
				.ok_or_else(auth_not_found)?;
			let session_id = next_login_session_id();
			let (session, driver, _) = default_login_channels(session_id);
			let provider_id = request.provider;
			let routes = provider.routes.iter().cloned().collect();
			tokio::spawn(async move {
				let result = async {
					let prompt_message = match method {
						AuthMethod::ApiKey => "Enter the API key",
						_ => "Enter the session token",
					};
					let prompt = AuthPrompt {
						id:      sf!(<&'static str>::from(method)),
						message: sf!(prompt_message),
						input:   match method {
							AuthMethod::ApiKey => AuthPromptKind::ApiKey,
							_ => AuthPromptKind::SessionToken,
						},
					};
					driver
						.emit(AuthEvent::Prompt(prompt))
						.await
						.map_err(login_channel_error)?;
					let input = driver.receive().await.map_err(login_channel_error)?;
					let ((AuthMethod::ApiKey, AuthInput::ApiKey(secret))
					| (AuthMethod::SessionToken, AuthInput::SessionToken(secret))) = (method, input)
					else {
						return Err(auth_invalid_request());
					};
					let principal = PrincipalId::from(principal_label.clone());
					let account = AccountId::from(format!("{provider_id}:{principal_label}"));
					let bytes = SecretBox::new(Box::new(secret.expose_secret().as_bytes().to_vec()));
					let metadata = store
						.put(CredentialWrite {
							account_id:          &account,
							principal_id:        &principal,
							kind:                credential_kind,
							secret:              &bytes,
							expires_at_ms:       None,
							origin:              CredentialOrigin::Persistent,
							now_ms:              unix_millis(SystemTime::now())?,
							expected_generation: None,
						})
						.map_err(auth_store_error)?;
					accounts
						.upsert(AccountRecord {
							account: account.clone(),
							principal: principal.clone(),
							provider: provider_id.clone(),
							routes,
							enabled: true,
							credential_generation: metadata.generation,
							routing: AccountRoutingContext::default(),
						})
						.map_err(|_| auth_store_failure())?;
					let summary = AccountSummary {
						account,
						provider: provider_id,
						principal: Some(principal),
						label: Some(principal_label),
						state: AccountState::Active,
					};
					driver
						.emit(AuthEvent::Complete(summary))
						.await
						.map_err(login_channel_error)
				}
				.await;
				if let Err(error) = result {
					let _ = driver.emit_error(error).await;
				}
			});
			Ok(session)
		}
		.boxed()
	}
}

/// Construction failure for a non-interactive credential acquisition engine.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[error("credential acquisition engine supports only ADC or AWS-chain methods")]
pub struct CredentialAcquisitionLoginEngineError;

/// Concrete login adapter for application-default and AWS credential chains.
#[derive(Clone)]
pub struct CredentialAcquisitionLoginEngine {
	method:          AuthMethod,
	principal_label: Str,
	catalog:         Arc<Catalog>,
	broker:          CredentialBroker,
	accounts:        AccountPool,
}

impl CredentialAcquisitionLoginEngine {
	/// Constructs one catalog-driven non-interactive acquisition adapter.
	pub fn new(
		method: AuthMethod,
		principal_label: Str,
		catalog: Arc<Catalog>,
		broker: CredentialBroker,
		accounts: AccountPool,
	) -> Result<Self, CredentialAcquisitionLoginEngineError> {
		if !matches!(method, AuthMethod::ApplicationDefault | AuthMethod::AwsCredentialChain)
			|| principal_label.is_empty()
		{
			return Err(CredentialAcquisitionLoginEngineError);
		}
		Ok(Self { method, principal_label, catalog, broker, accounts })
	}
}

impl AuthLoginEngine for CredentialAcquisitionLoginEngine {
	fn method(&self) -> AuthMethod {
		self.method
	}

	fn supports(&self, _provider: &omp_catalog::ProviderId<str>) -> bool {
		true
	}

	fn begin(
		&self,
		request: LoginRequest,
		spec: AuthSpecId,
	) -> BoxFuture<'_, Result<AuthSession, Error>> {
		let catalog = Arc::clone(&self.catalog);
		let broker = self.broker.clone();
		let accounts = self.accounts.clone();
		let label = self.principal_label.clone();
		let method = self.method;
		async move {
			let auth = catalog.auth_spec(&spec).ok_or_else(auth_not_found)?;
			let expected = match method {
				AuthMethod::ApplicationDefault => AuthSpecKind::GcpAdc,
				AuthMethod::AwsCredentialChain => AuthSpecKind::AwsSigv4,
				_ => return Err(auth_unavailable()),
			};
			if auth.kind != expected {
				return Err(auth_unavailable());
			}
			let provider = catalog
				.provider(&request.provider)
				.ok_or_else(auth_not_found)?;
			let provider_id = request.provider;
			let routes = provider.routes.iter().cloned().collect();
			let principal = PrincipalId::from(label.clone());
			let account = AccountId::from(format!("{provider_id}:{label}"));
			let (session, driver, _) = default_login_channels(next_login_session_id());
			tokio::spawn(async move {
				let result = async {
					let lease = broker
						.lease(CredentialNeed {
							spec,
							account: Some(account.clone()),
							principal: Some(principal.clone()),
							valid_after: SystemTime::now(),
							credential: Default::default(),
						})
						.await
						.map_err(|error| credential_error(&provider_id, error))?;
					accounts
						.upsert(AccountRecord {
							account: account.clone(),
							principal: principal.clone(),
							provider: provider_id.clone(),
							routes,
							enabled: true,
							credential_generation: lease.meta().generation,
							routing: AccountRoutingContext::default(),
						})
						.map_err(|_| auth_store_failure())?;
					driver
						.emit(AuthEvent::Complete(AccountSummary {
							account,
							provider: provider_id,
							principal: Some(principal),
							label: Some(label),
							state: AccountState::Active,
						}))
						.await
						.map_err(login_channel_error)
				}
				.await;
				if let Err(error) = result {
					let _ = driver.emit_error(error).await;
				}
			});
			Ok(session)
		}
		.boxed()
	}
}

/// Per-login OAuth transport that binds every standard request to session
/// cancellation.
#[derive(Clone)]
struct LoginOAuthHttpClient<C> {
	inner:        Arc<C>,
	cancellation: super::LoginCancellation,
}

impl<C: OAuthHttpClient> OAuthHttpClient for LoginOAuthHttpClient<C> {
	fn execute(
		&self,
		request: OAuthHttpRequest,
	) -> BoxFuture<'_, Result<OAuthHttpResponse, OAuthTransportError>> {
		self
			.inner
			.execute(request.with_cancellation(self.cancellation.transport_token()))
	}
}

/// Construction failure for a concrete OAuth login adapter.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[error("OAuth login engine supports only PKCE/paste or device methods")]
pub struct OAuthLoginEngineError;

/// Owned OAuth login adapter over the catalog protocol engine.
pub struct OAuthLoginEngine<C, K> {
	method:   AuthMethod,
	catalog:  Arc<Catalog>,
	store:    Arc<CredentialStore>,
	accounts: AccountPool,
	http:     Arc<C>,
	clock:    Arc<K>,
	custom:   Arc<OAuthCustomDispatcher>,
}

impl<C, K> OAuthLoginEngine<C, K> {
	/// Constructs one method-specific owned OAuth login adapter.
	pub fn new(
		method: AuthMethod,
		catalog: Arc<Catalog>,
		store: Arc<CredentialStore>,
		accounts: AccountPool,
		http: Arc<C>,
		clock: Arc<K>,
		custom: Arc<OAuthCustomDispatcher>,
	) -> Result<Self, OAuthLoginEngineError> {
		if !matches!(method, AuthMethod::OAuthPkce | AuthMethod::OAuthDevice) {
			return Err(OAuthLoginEngineError);
		}
		Ok(Self { method, catalog, store, accounts, http, clock, custom })
	}
}

impl<C, K> AuthLoginEngine for OAuthLoginEngine<C, K>
where
	C: OAuthHttpClient + 'static,
	K: OAuthClock + 'static,
{
	fn method(&self) -> AuthMethod {
		self.method
	}

	fn supports(&self, _provider: &omp_catalog::ProviderId<str>) -> bool {
		true
	}

	fn begin(
		&self,
		request: LoginRequest,
		spec_id: AuthSpecId,
	) -> BoxFuture<'_, Result<AuthSession, Error>> {
		let catalog = Arc::clone(&self.catalog);
		let store = Arc::clone(&self.store);
		let accounts = self.accounts.clone();
		let http = Arc::clone(&self.http);
		let clock = Arc::clone(&self.clock);
		let custom = Arc::clone(&self.custom);
		let method = self.method;
		async move {
			let auth = catalog.auth_spec(&spec_id).ok_or_else(auth_not_found)?;
			let oauth_id = auth.oauth.as_ref().ok_or_else(auth_unavailable)?;
			let oauth = catalog.oauth_spec(oauth_id).ok_or_else(auth_unavailable)?;
			let resolution = oauth
				.principal_resolution
				.clone()
				.ok_or_else(principal_unresolved)?;
			let mut runtime =
				AuthSpec::from_catalog(auth, Some(oauth), None).map_err(|_| auth_unavailable())?;
			let provider = catalog
				.provider(&request.provider)
				.ok_or_else(auth_not_found)?;
			if let AuthSpec::OAuthCustom(spec) = &mut runtime
				&& spec.exchange == OAuthExchangeKind::ApiKeyPaste
			{
				// The API-key paste prompt addresses the user by provider: the
				// shared OpenCode console mints keys for both Zen and Go, so the
				// prompt must name the selected provider rather than a generic
				// (or wrong) one. Gated to the paste exchange because other custom
				// handlers forward catalog parameters onto wire URLs.
				spec.parameters.push(OAuthParameter {
					name:  sf!(PROVIDER_NAME_PARAMETER),
					value: provider.name.clone(),
				});
			}
			let routes = provider.routes.iter().cloned().collect();
			let provider_id = request.provider;
			let session_id = next_login_session_id();
			let (session, driver, cancellation) = default_login_channels(session_id);
			tokio::spawn(async move {
				let result = {
					let flow = async {
						let request_http = LoginOAuthHttpClient {
							inner:        Arc::clone(&http),
							cancellation: cancellation.clone(),
						};
						let engine = OAuthEngine::new(&request_http, clock.as_ref());
						let tokens = match runtime {
							AuthSpec::OAuthPkce(spec) if method == AuthMethod::OAuthPkce => {
								let mut pending = engine
									.begin_pkce(&spec, &driver)
									.await
									.map_err(oauth_error)?;
								let input = engine
									.receive_pkce_input(&mut pending, &driver)
									.await
									.map_err(oauth_error)?;
								engine
									.complete_pkce(&spec, pending, input)
									.await
									.map_err(oauth_error)?
							},
							AuthSpec::OAuthPaste(spec) if method == AuthMethod::OAuthPkce => {
								engine
									.begin_paste(&spec, &driver)
									.await
									.map_err(oauth_error)?;
								let input = driver.receive().await.map_err(login_channel_error)?;
								engine
									.complete_paste(&spec, input)
									.await
									.map_err(oauth_error)?
							},
							AuthSpec::OAuthDevice(spec) if method == AuthMethod::OAuthDevice => {
								let pending = engine
									.begin_device(&spec, &driver)
									.await
									.map_err(oauth_error)?;
								engine
									.poll_device(&spec, pending, &driver)
									.await
									.map_err(oauth_error)?
							},
							AuthSpec::OAuthCustom(spec) => custom
								.exchange(&spec, &driver)
								.await
								.map_err(oauth_custom_error)?,
							_ => return Err(auth_unavailable()),
						};
						let principal = tokens
							.resolve_principal(&resolution, &request_http)
							.await
							.map_err(oauth_error)?;
						let residency = tokens.codex_residency().map(RegionId::new);
						let project = tokens.project().map(ToOwned::to_owned);
						let account = accounts
							.account_for_principal(&provider_id, &principal)
							.unwrap_or_else(|| AccountId::from(format!("{provider_id}:{principal}")));
						let issued_at = clock.now();
						let meta = LeaseMeta {
							account:    account.clone(),
							principal:  principal.clone(),
							generation: 0,
							expires_at: None,
						};
						let freshness = engine
							.persist_login(&store, tokens, &meta, CredentialOrigin::Persistent, issued_at)
							.map_err(oauth_manager_error)?;
						accounts
							.upsert(AccountRecord {
								account: account.clone(),
								principal: principal.clone(),
								provider: provider_id.clone(),
								routes,
								enabled: true,
								credential_generation: freshness.generation,
								routing: AccountRoutingContext {
									project,
									region: residency,
									..AccountRoutingContext::default()
								},
							})
							.map_err(|_| auth_store_failure())?;
						if provider_id.as_str() == SNOWFLAKE_PROVIDER_ID
							&& !retire_pre_binding_snowflake_accounts(&accounts, &store, &account)
						{
							return Err(auth_store_failure());
						}
						let summary = AccountSummary {
							account,
							provider: provider_id,
							principal: Some(principal.clone()),
							label: Some(Str::new(principal.as_str())),
							state: AccountState::Active,
						};
						driver
							.emit(AuthEvent::Complete(summary))
							.await
							.map_err(login_channel_error)
					};
					tokio::pin!(flow);
					tokio::select! {
						biased;
						() = cancellation.cancelled() => Err(oauth_error(OAuthError::Cancelled)),
						result = &mut flow => result,
					}
				};
				if let Err(error) = result {
					let _ = driver.emit_error(error).await;
				}
			});
			Ok(session)
		}
		.boxed()
	}
}

enum OAuthRefreshRuntime {
	Standard(OAuthClientSpec),
	Custom(OAuthCustomSpec),
}

/// Credential source that refreshes renewable stored credentials during
/// ordinary acquisition.
///
/// Expiry is evaluated with a 60-second pre-expiry skew. Refresh uses the
/// installed refresh engine's in-process and persistent single-flight
/// coordinator, then acquisition is replayed exactly once.
#[derive(Clone)]
pub struct RefreshingCredentialSource {
	stored:  Arc<dyn CredentialSource>,
	refresh: Arc<dyn AuthRefreshEngine>,
	skew:    time::Duration,
}

impl RefreshingCredentialSource {
	/// Wraps a stored credential source with routine OAuth refresh.
	pub fn new(stored: Arc<dyn CredentialSource>, refresh: Arc<dyn AuthRefreshEngine>) -> Self {
		Self { stored, refresh, skew: time::Duration::from_secs(60) }
	}

	#[cfg(test)]
	fn with_skew(
		stored: Arc<dyn CredentialSource>,
		refresh: Arc<dyn AuthRefreshEngine>,
		skew: time::Duration,
	) -> Self {
		Self { stored, refresh, skew }
	}

	fn apply_skew(&self, need: &mut CredentialNeed) {
		let now = SystemTime::now();
		let refresh_after = now.checked_add(self.skew).unwrap_or(now);
		if need.valid_after < refresh_after {
			need.valid_after = refresh_after;
		}
	}
}

impl fmt::Debug for RefreshingCredentialSource {
	fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
		formatter
			.debug_struct("RefreshingCredentialSource")
			.field("skew", &self.skew)
			.finish_non_exhaustive()
	}
}

impl RefreshingCredentialSource {
	/// Refreshes `account` through the engine, then leases the new
	/// generation once. This is the only path that performs I/O. An account
	/// the engine cannot renew fails as `unrenewable`
	/// ([`refresh_failure`]).
	fn refresh_then_lease(
		&self,
		account: AccountId,
		need: CredentialNeed,
		unrenewable: CredentialError,
	) -> CredentialFuture<'_, Result<CredentialLease, CredentialError>> {
		let stored = Arc::clone(&self.stored);
		let refresh = Arc::clone(&self.refresh);
		Either::Right(
			async move {
				refresh
					.refresh(account)
					.await
					.map_err(|error| refresh_failure(&error, unrenewable))?;
				stored.lease(need).await
			}
			.boxed(),
		)
	}
}

/// The credential error a failed refresh of the engine reports:
/// `unrenewable` when the engine says the account cannot be renewed (a
/// refresh asked for answers [`CredentialError::Unavailable`], as every
/// nonrenewable source does; an expired generation stays
/// [`CredentialError::Expired`]), a cancellation as such, and any other
/// failure as [`CredentialError::RefreshFailed`].
fn refresh_failure(error: &Error, unrenewable: CredentialError) -> CredentialError {
	match (error.kind, error.detail_ref()) {
		(_, Some(ErrorDetail::Credential { reason: CredentialFailure::NotRenewable, .. })) => {
			unrenewable
		},
		(
			_,
			Some(ErrorDetail::Credential { reason: CredentialFailure::RefreshOutcomeUnknown, .. }),
		) => CredentialError::RefreshOutcomeUnknown,
		(ErrorKind::Cancelled, _) => CredentialError::Cancelled,
		(
			ErrorKind::Connectivity
			| ErrorKind::Dns
			| ErrorKind::Tls
			| ErrorKind::DeadlineExceeded
			| ErrorKind::RateLimited,
			_,
		) => CredentialError::RefreshUnavailable,
		_ => CredentialError::RefreshFailed,
	}
}

impl CredentialSource for RefreshingCredentialSource {
	/// A stored lease that is still fresh is answered without allocating;
	/// only an expired generation boxes the refresh round trip.
	fn lease(
		&self,
		mut need: CredentialNeed,
	) -> CredentialFuture<'_, Result<CredentialLease, CredentialError>> {
		self.apply_skew(&mut need);
		let Some(account) = need.account.clone() else {
			return credential_ready(Err(CredentialError::Unavailable));
		};
		match self.stored.lease(need.clone()) {
			Either::Left(ready) => match ready.into_inner() {
				// A generation the engine cannot renew stays expired.
				Err(CredentialError::Expired) => {
					self.refresh_then_lease(account, need, CredentialError::Expired)
				},
				result => credential_ready(result),
			},
			Either::Right(pending) => {
				let stored = Arc::clone(&self.stored);
				let refresh = Arc::clone(&self.refresh);
				Either::Right(
					async move {
						match pending.await {
							Err(CredentialError::Expired) => {
								refresh
									.refresh(account)
									.await
									.map_err(|error| refresh_failure(&error, CredentialError::Expired))?;
								stored.lease(need).await
							},
							result => result,
						}
					}
					.boxed(),
				)
			},
		}
	}

	fn refresh_lease(
		&self,
		mut need: CredentialNeed,
	) -> CredentialFuture<'_, Result<CredentialLease, CredentialError>> {
		self.apply_skew(&mut need);
		let Some(account) = need.account.clone() else {
			return credential_ready(Err(CredentialError::Unavailable));
		};
		self.refresh_then_lease(account, need, CredentialError::Unavailable)
	}

	fn reject<'a>(
		&'a self,
		lease: &'a CredentialLease,
		evidence: AuthRejection,
	) -> CredentialFuture<'a, Result<(), CredentialError>> {
		self.stored.reject(lease, evidence)
	}
}

/// Owned refresh adapter for encrypted OAuth credentials.
pub struct StoredOAuthRefreshEngine<C, K> {
	catalog:     Arc<Catalog>,
	store:       Arc<CredentialStore>,
	accounts:    AccountPool,
	http:        Arc<C>,
	clock:       Arc<K>,
	custom:      Arc<OAuthCustomDispatcher>,
	coordinator: Arc<RefreshCoordinator>,
	hooks:       Arc<Mutex<ProviderResponseHooks>>,
}

impl<C, K> StoredOAuthRefreshEngine<C, K> {
	/// Constructs an OAuth refresh adapter over one shared coordinator.
	pub fn new(
		catalog: Arc<Catalog>,
		store: Arc<CredentialStore>,
		accounts: AccountPool,
		http: Arc<C>,
		clock: Arc<K>,
		custom: Arc<OAuthCustomDispatcher>,
		coordinator: Arc<RefreshCoordinator>,
	) -> Self {
		Self {
			catalog,
			store,
			accounts,
			http,
			clock,
			custom,
			coordinator,
			hooks: Arc::new(Mutex::new(ProviderResponseHooks::default())),
		}
	}
}

impl<C, K> AuthRefreshEngine for StoredOAuthRefreshEngine<C, K>
where
	C: OAuthHttpClient + 'static,
	K: OAuthClock + 'static,
{
	fn refresh(&self, account: AccountId) -> BoxFuture<'_, Result<AccountSummary, Error>> {
		let catalog = Arc::clone(&self.catalog);
		let store = Arc::clone(&self.store);
		let accounts = self.accounts.clone();
		let http = Arc::clone(&self.http);
		let clock = Arc::clone(&self.clock);
		let custom = Arc::clone(&self.custom);
		let coordinator = Arc::clone(&self.coordinator);
		let hooks = self.hooks.lock().clone();
		async move {
			let record = accounts.account(&account).ok_or_else(auth_not_found)?;
			let provider = catalog
				.provider(&record.provider)
				.ok_or_else(auth_not_found)?;
			if hooks.provider_refresh_subscribed(&record.provider) {
				let metadata = store
					.metadata(&account)
					.map_err(|_| auth_store_failure())?
					.ok_or_else(auth_not_found)?;
				if metadata.principal_id != record.principal {
					return Err(auth_store_failure());
				}
				let requested_at = clock.now();
				let expires_at = metadata
					.expires_at_ms
					.map(system_time_from_millis)
					.transpose()?;
				let request = RefreshRequest {
					account: account.clone(),
					principal: record.principal.clone(),
					rejected: CredentialFreshness {
						generation: metadata.generation,
						issued_at: Some(system_time_from_millis(metadata.updated_at_ms)?),
						expires_at,
						observed_at: requested_at,
					},
					requested_at,
				};
				let outcome = match OAuthEngine::new(http.as_ref(), clock.as_ref())
					.refresh_extension_persisted(
						&coordinator,
						Arc::clone(&store),
						hooks.clone(),
						record.provider.clone(),
						Some(Str::from(record.principal.as_str())),
						request,
						ProviderRefreshReason::Expiring,
						CredentialOrigin::Persistent,
					)
					.await
				{
					Ok(outcome) => outcome,
					Err(error) => {
						disable_after_terminal_refresh(&accounts, &hooks, &record, &error);
						return Err(refresh_manager_failure(&record.provider, error));
					},
				};
				if !accounts
					.update_credential_generation(
						&account,
						&record.principal,
						outcome.result.freshness.generation,
					)
					.map_err(|_| auth_store_failure())?
				{
					return Err(auth_store_failure());
				}
				return Ok(AccountSummary {
					account,
					provider: record.provider,
					principal: Some(record.principal),
					label: None,
					state: AccountState::Active,
				});
			}
			let metadata = store
				.metadata(&account)
				.map_err(|_| auth_store_failure())?
				.ok_or_else(auth_not_found)?;
			// Only an OAuth bundle renews: a static key, or an account of a
			// provider with no OAuth authentication, is typed as not renewable
			// so the caller can tell it from a refresh that failed.
			if metadata.kind.as_str() != OAUTH_RENEWABLE_KIND {
				return Err(not_renewable(record.provider));
			}
			let mut runtime = None;
			for id in &provider.auth {
				let auth = catalog.auth_spec(id).ok_or_else(auth_not_found)?;
				if auth.kind != AuthSpecKind::Oauth {
					continue;
				}
				let oauth_id = auth.oauth.as_ref().ok_or_else(auth_unavailable)?;
				let oauth = catalog.oauth_spec(oauth_id).ok_or_else(auth_unavailable)?;
				let candidate =
					AuthSpec::from_catalog(auth, Some(oauth), None).map_err(|_| auth_unavailable())?;
				runtime = match candidate {
					AuthSpec::OAuthCustom(spec) => Some(OAuthRefreshRuntime::Custom(spec)),
					candidate => oauth_client(&candidate).map(OAuthRefreshRuntime::Standard),
				};
				if runtime.is_some() {
					break;
				}
			}
			let runtime = runtime.ok_or_else(|| not_renewable(record.provider.clone()))?;
			if metadata.principal_id != record.principal {
				return Err(auth_store_failure());
			}
			let requested_at = clock.now();
			let expires_at = metadata
				.expires_at_ms
				.map(system_time_from_millis)
				.transpose()?;
			let engine = OAuthEngine::new(http.as_ref(), clock.as_ref());
			let request = RefreshRequest {
				account: account.clone(),
				principal: record.principal.clone(),
				rejected: CredentialFreshness {
					generation: metadata.generation,
					issued_at: Some(system_time_from_millis(metadata.updated_at_ms)?),
					expires_at,
					observed_at: requested_at,
				},
				requested_at,
			};
			let outcome = match runtime {
				OAuthRefreshRuntime::Standard(client) => {
					engine
						.refresh_persisted(
							&coordinator,
							Arc::clone(&store),
							client,
							request,
							CredentialOrigin::Persistent,
						)
						.await
				},
				OAuthRefreshRuntime::Custom(spec) => {
					engine
						.refresh_custom_persisted(
							&coordinator,
							Arc::clone(&store),
							custom,
							spec,
							request,
							CredentialOrigin::Persistent,
						)
						.await
				},
			}
			.map_err(|error| {
				disable_after_terminal_refresh(&accounts, &hooks, &record, &error);
				refresh_manager_failure(&record.provider, error)
			})?;
			if !accounts
				.update_credential_generation(
					&account,
					&record.principal,
					outcome.result.freshness.generation,
				)
				.map_err(|_| auth_store_failure())?
			{
				return Err(auth_store_failure());
			}
			Ok(AccountSummary {
				account,
				provider: record.provider,
				principal: Some(record.principal),
				label: None,
				state: AccountState::Active,
			})
		}
		.boxed()
	}

	fn bind_provider_hooks(&self, hooks: ProviderResponseHooks) {
		*self.hooks.lock() = hooks;
	}
}

/// Refresh engine of an [`AuthControlHandle::offline`] handle: offline
/// writers never renew credentials.
struct OfflineRefresh;

impl AuthRefreshEngine for OfflineRefresh {
	fn refresh(&self, _account: AccountId) -> BoxFuture<'_, Result<AccountSummary, Error>> {
		futures::future::ready(Err(auth_unavailable())).boxed()
	}
}

/// Typed failure constructing a complete direct authentication service.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum AuthManagerBuildError {
	/// The catalog advertises a login method with no constructed engine.
	#[error("catalog authentication method has no constructed login engine")]
	MissingLoginEngine(AuthMethod),
	/// A provider references an authentication specification absent from the
	/// catalog.
	#[error("provider references an unknown authentication specification")]
	UnknownAuthSpec(AuthSpecId),
}

/// Opaque Codex OAuth generation leased for one realtime live connection.
///
/// The bearer remains private to inference. Callers can only request a
/// sensitive `Authorization` header and inspect non-secret account identity.
#[derive(Clone)]
pub struct CodexLiveCredential {
	lease:      CredentialLease,
	account_id: Option<Str>,
}

impl CodexLiveCredential {
	/// Builds the sensitive bearer header consumed by Codex signaling and
	/// sideband handshakes.
	pub fn authorization_header(&self) -> Result<HeaderValue, CodexLiveCredentialError> {
		let token = self
			.lease
			.scalar_secret()
			.ok_or(CodexLiveCredentialError::WrongCredentialKind)?;
		let mut bearer =
			Zeroizing::new(String::with_capacity("Bearer ".len() + token.expose_secret().len()));
		bearer.push_str("Bearer ");
		bearer.push_str(token.expose_secret());
		let mut value = HeaderValue::from_str(&bearer)
			.map_err(|source| CodexLiveCredentialError::InvalidAuthorization { source })?;
		value.set_sensitive(true);
		Ok(value)
	}

	/// Provider-issued `ChatGPT` account identity recovered from the OAuth JWT.
	#[must_use]
	pub const fn account_id(&self) -> Option<&Str> {
		self.account_id.as_ref()
	}
}

impl fmt::Debug for CodexLiveCredential {
	fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
		formatter
			.debug_struct("CodexLiveCredential")
			.field("account", &self.lease.meta().account)
			.field("generation", &self.lease.meta().generation)
			.field("account_id", &self.account_id)
			.field("authorization", &"[REDACTED]")
			.finish()
	}
}

/// Failure to lease or represent the shared Codex OAuth generation.
#[derive(Debug, thiserror::Error)]
pub enum CodexLiveCredentialError {
	/// The compiled Codex provider is absent.
	#[error("the openai-codex provider is unavailable")]
	ProviderUnavailable,
	/// The compiled provider has no authentication specification.
	#[error("the openai-codex provider has no authentication specification")]
	AuthSpecUnavailable,
	/// No enabled Codex account is available.
	#[error("no enabled Codex OAuth account is available")]
	AccountUnavailable,
	/// Credential acquisition failed.
	#[error(transparent)]
	Credential {
		/// Typed credential source failure.
		#[from]
		source: CredentialError,
	},
	/// The selected credential was not a bearer generation.
	#[error("the selected Codex credential is not an OAuth bearer")]
	WrongCredentialKind,
	/// Bearer bytes could not be represented as an HTTP header.
	#[error("the Codex OAuth bearer is not a valid HTTP authorization value")]
	InvalidAuthorization {
		/// Typed HTTP header source.
		#[source]
		source: http::header::InvalidHeaderValue,
	},
}

/// Direct, route-independent authentication and account-management service.
#[derive(Clone)]
struct AuthSessionControl {
	responses:    Sender<AuthResponse>,
	cancellation: super::LoginCancellation,
}

/// Direct, route-independent authentication and account-management service.
///
/// Login engine selection is derived exclusively from typed catalog records.
/// Secret inputs move through bounded session channels and are never retained
/// by the manager. List, refresh, and logout bypass model routing and wire
/// codecs.
#[derive(Clone)]
pub struct AuthManager {
	catalog:        Arc<Catalog>,
	store:          Arc<CredentialStore>,
	broker:         CredentialBroker,
	accounts:       AccountPool,
	affinity:       Option<CredentialAffinityResolver>,
	login:          Arc<BTreeMap<AuthMethodKey, Vec<Arc<dyn AuthLoginEngine>>>>,
	refresh:        Arc<dyn AuthRefreshEngine>,
	sessions:       Arc<Mutex<BTreeMap<LoginSessionId, AuthSessionControl>>>,
	provider_hooks: Arc<Mutex<ProviderResponseHooks>>,
}

impl AuthManager {
	/// Constructs a complete manager, preserving registration order among
	/// engines for the same public method.
	pub fn new(
		catalog: Arc<Catalog>,
		store: Arc<CredentialStore>,
		broker: CredentialBroker,
		accounts: AccountPool,
		login_engines: Vec<Arc<dyn AuthLoginEngine>>,
		refresh: Arc<dyn AuthRefreshEngine>,
	) -> Result<Self, AuthManagerBuildError> {
		let mut login: BTreeMap<AuthMethodKey, Vec<Arc<dyn AuthLoginEngine>>> = BTreeMap::new();
		for engine in login_engines {
			login
				.entry(AuthMethodKey::from(engine.method()))
				.or_default()
				.push(engine);
		}
		let required = required_login_methods(&catalog)?;
		for method in required {
			if !login.contains_key(&method) {
				return Err(AuthManagerBuildError::MissingLoginEngine(method.into()));
			}
		}
		// Non-secret stored-kind probe for credential-pinned chain entries:
		// pool selection filters by kind before any decrypt-and-try
		// (ADR 0077 PRV-04).
		{
			let store = Arc::clone(&store);
			accounts.set_credential_kind_probe(Arc::new(crate::account::FnCredentialKindProbe(
				move |account: &AccountId<str>| {
					let metadata = store.metadata(account).ok()??;
					Some(match metadata.kind.as_str() {
						OAUTH_RENEWABLE_KIND => crate::account::StoredCredentialKind::OAuth,
						kind => match kind.parse::<CredentialKind>() {
							Ok(
								CredentialKind::ApiKey
								| CredentialKind::Bearer
								| CredentialKind::SessionToken,
							) => crate::account::StoredCredentialKind::ApiKey,
							_ => crate::account::StoredCredentialKind::Unknown,
						},
					})
				},
			)));
		}
		Ok(Self {
			catalog,
			store,
			broker,
			accounts,
			affinity: None,
			login: Arc::new(login),
			refresh,
			sessions: Arc::new(Mutex::new(BTreeMap::new())),
			provider_hooks: Arc::new(Mutex::new(ProviderResponseHooks::default())),
		})
	}

	/// Returns a narrow clone-cheap handle for authenticated lifecycle CONTROL.
	pub fn control_handle(&self) -> AuthControlHandle {
		AuthControlHandle { manager: self.clone() }
	}

	/// Binds the session-owned provider hook sink to credential lifecycle
	/// events.
	pub fn bind_provider_hooks(&self, hooks: ProviderResponseHooks) {
		*self.provider_hooks.lock() = hooks.clone();
		self.refresh.bind_provider_hooks(hooks);
	}

	/// Installs the credential-authority-owned opaque affinity resolver.
	pub fn with_affinity_resolver(mut self, resolver: CredentialAffinityResolver) -> Self {
		self.affinity = Some(resolver);
		self
	}

	/// Resolves a restored journal digest to one exact live account.
	///
	/// # Errors
	/// Returns `NotFound` when no resolver was installed or no live account
	/// matches, and `Ambiguous` when identity evidence is not unique.
	pub fn resolve_affinity(
		&self,
		provider: &omp_catalog::ProviderId<str>,
		affinity: &CredentialAffinityDigest,
	) -> Result<AccountRecord, CredentialAffinityError> {
		self
			.affinity
			.as_ref()
			.ok_or(CredentialAffinityError::NotFound)?
			.resolve(&self.accounts, provider, affinity)
	}

	/// The opaque journal-safe digest that pins `account` to a session, or
	/// `None` when no resolver was installed.
	pub fn affinity_digest(&self, account: &AccountRecord) -> Option<CredentialAffinityDigest> {
		self
			.affinity
			.as_ref()
			.map(|resolver| resolver.digest(account))
	}

	/// Resolves the session's recorded pins ([`AI_ACCOUNT_PINS`]) against the
	/// live account pool; see [`CredentialAffinityResolver::session_pins`].
	/// Without a resolver every recorded pin is unresolved.
	///
	/// [`AI_ACCOUNT_PINS`]: crate::account::AI_ACCOUNT_PINS
	pub fn session_pins(&self, recorded: &omp_con::Kv) -> SessionAccountPins {
		match &self.affinity {
			Some(resolver) => resolver.session_pins(&self.accounts, recorded),
			None => SessionAccountPins::new(
				crate::account::recorded_pins(recorded)
					.map(|(provider, _)| (provider, AccountPin::Unresolved)),
			),
		}
	}

	/// Executes one route-independent authentication operation.
	pub async fn execute(&self, request: AuthRequest) -> Result<AuthAnswer, Error> {
		match request {
			AuthRequest::Login(request) => self.login(request).await,
			AuthRequest::Submit { session, input } => {
				let control = self
					.sessions
					.lock()
					.get(&session)
					.cloned()
					.ok_or_else(auth_not_found)?;
				if matches!(input, crate::call::AuthInput::Cancel) {
					control.cancellation.cancel();
					self.sessions.lock().remove(&session);
					return Ok(AuthAnswer::Submitted(session));
				}
				if control
					.responses
					.send_async(AuthResponse { session: session.clone(), input })
					.await
					.is_err()
				{
					self.sessions.lock().remove(&session);
					return Err(auth_not_found());
				}
				Ok(AuthAnswer::Submitted(session))
			},
			AuthRequest::ListAccounts { provider } => {
				let mut accounts = Vec::new();
				for record in self.accounts.accounts() {
					if provider
						.as_ref()
						.is_some_and(|provider| provider != &record.provider)
					{
						continue;
					}
					// ADR 0078 S4: an enabled account whose refresh outcome is unknown
					// needs a new login; it is not active until then.
					let state = if !record.enabled {
						AccountState::Disabled
					} else if self
						.store
						.refresh_blocked(&record.account)
						.map_err(|_| auth_store_failure())?
					{
						AccountState::RefreshRequired
					} else {
						AccountState::Active
					};
					accounts.push(AccountSummary {
						label: self
							.accounts
							.name(&record.account)
							.map(AccountName::into_inner),
						account: record.account,
						provider: record.provider,
						principal: Some(record.principal),
						state,
					});
				}
				Ok(AuthAnswer::Accounts(accounts))
			},
			AuthRequest::Refresh { account } => self
				.refresh
				.refresh(account)
				.await
				.map(AuthAnswer::Refreshed),
			AuthRequest::Logout { account } => {
				let stored = self
					.store
					.delete(&account)
					.map_err(|_| auth_store_failure())?;
				let pooled = self
					.accounts
					.remove(&account)
					.map_err(|_| auth_store_failure())?
					.is_some();
				if !stored && !pooled {
					return Err(auth_not_found());
				}
				Ok(AuthAnswer::LoggedOut(account))
			},
		}
	}

	/// Returns the shared catalog-aware credential source used by route
	/// execution.
	pub const fn credential_broker(&self) -> &CredentialBroker {
		&self.broker
	}

	/// Leases the same renewable Codex OAuth generation used by normal
	/// inference routes for one realtime live connection.
	pub async fn lease_codex_live(&self) -> Result<CodexLiveCredential, CodexLiveCredentialError> {
		self.codex_live_credential(None).await
	}

	/// Forces the exact renewable source behind `rejected` to issue a fresh
	/// generation for a retried live signaling request.
	pub async fn refresh_codex_live(
		&self,
		rejected: &CodexLiveCredential,
	) -> Result<CodexLiveCredential, CodexLiveCredentialError> {
		self.codex_live_credential(Some(&rejected.lease)).await
	}

	async fn codex_live_credential(
		&self,
		rejected: Option<&CredentialLease>,
	) -> Result<CodexLiveCredential, CodexLiveCredentialError> {
		let provider_id = ProviderId::from("openai-codex");
		let provider = self
			.catalog
			.provider(&provider_id)
			.ok_or(CodexLiveCredentialError::ProviderUnavailable)?;
		let spec = provider
			.auth
			.first()
			.cloned()
			.ok_or(CodexLiveCredentialError::AuthSpecUnavailable)?;
		let account = self
			.accounts
			.accounts()
			.into_iter()
			.find(|record| record.enabled && record.provider == provider_id)
			.ok_or(CodexLiveCredentialError::AccountUnavailable)?;
		let need = CredentialNeed {
			spec,
			account: Some(account.account),
			principal: Some(account.principal),
			valid_after: SystemTime::now() + time::Duration::from_secs(30),
			credential: Default::default(),
		};
		let lease = if let Some(rejected) = rejected {
			self.broker.refresh_lease(rejected, need).await?
		} else {
			self.broker.lease(need).await?
		};
		if lease.kind() != super::CredentialKind::Bearer {
			return Err(CodexLiveCredentialError::WrongCredentialKind);
		}
		let token = lease
			.scalar_secret()
			.ok_or(CodexLiveCredentialError::WrongCredentialKind)?;
		let (account_id, _) =
			crate::operation::usage::openai_codex::parse_codex_jwt_identity(token.expose_secret());
		Ok(CodexLiveCredential { lease, account_id })
	}

	/// Rejects one live OAuth generation through the canonical refresh and
	/// account-rotation authority.
	pub async fn reject_codex_live(
		&self,
		credential: &CodexLiveCredential,
		status: u16,
	) -> Result<(), CredentialError> {
		self
			.broker
			.reject(&credential.lease, AuthRejection {
				kind:        if status == 401 {
					super::AuthRejectionKind::Invalid
				} else {
					super::AuthRejectionKind::Unauthorized
				},
				status:      Some(status),
				code:        None,
				refreshable: status == 401,
			})
			.await
	}

	async fn login(&self, request: LoginRequest) -> Result<AuthAnswer, Error> {
		let provider = self
			.catalog
			.provider(&request.provider)
			.ok_or_else(auth_not_found)?;
		let (spec, method) = select_auth_spec(&self.catalog, &provider.auth, request.method)?
			.ok_or_else(auth_not_found)?;
		let hooks = self.provider_hooks.lock().clone();
		if hooks.provider_login_subscribed(&request.provider) {
			let credential = hooks
				.provider_login(crate::codec::ProviderLoginHookRequest {
					provider: request.provider.clone(),
					method,
				})
				.await
				.map_err(|_| auth_unavailable())?;
			let identity = credential
				.identity
				.clone()
				.unwrap_or_else(|| sf!("extension"));
			let principal = PrincipalId::from(identity.as_str());
			let summary = if credential.kind.as_str() == "oauth" {
				let refresh_token = credential.refresh_token.ok_or_else(auth_unavailable)?;
				let (_, record) = self
					.control_handle()
					.import_oauth(OAuthControlImport {
						provider: request.provider.clone(),
						principal,
						identity: credential.identity,
						access_token: Some(credential.secret),
						refresh_token,
						expires_at_ms: credential.expires_at_ms,
						project: None,
						audit: None,
					})
					.map_err(auth_store_error)?;
				AccountSummary {
					account:   record.account,
					provider:  record.provider,
					principal: Some(record.principal),
					label:     None,
					state:     AccountState::Active,
				}
			} else {
				let secret = credential.secret.expose_secret().as_bytes().to_vec();
				let (_, record) = self
					.control_handle()
					.store(CredentialControlWrite {
						provider: request.provider.clone(),
						principal,
						identity: credential.identity,
						kind: credential.kind,
						secret: Secret::from(secret),
						expires_at_ms: credential.expires_at_ms,
					})
					.map_err(auth_store_error)?;
				AccountSummary {
					account:   record.account,
					provider:  record.provider,
					principal: Some(record.principal),
					label:     None,
					state:     AccountState::Active,
				}
			};
			return Ok(AuthAnswer::Refreshed(summary));
		}
		let engines = self
			.login
			.get(&AuthMethodKey::from(method))
			.ok_or_else(auth_unavailable)?;
		let engine = select_login_engine(engines, &request.provider).ok_or_else(auth_unavailable)?;
		let session = engine.begin(request, spec).await?;
		self
			.sessions
			.lock()
			.insert(session.id.clone(), AuthSessionControl {
				responses:    session.responses.clone(),
				cancellation: session.cancellation.clone(),
			});
		let sessions = Arc::downgrade(&self.sessions);
		let session_id = session.id.clone();
		tokio::spawn(async move {
			tokio::time::sleep(LOGIN_SESSION_TTL).await;
			if let Some(sessions) = sessions.upgrade()
				&& let Some(control) = sessions.lock().remove(&session_id)
			{
				control.cancellation.cancel();
			}
		});
		Ok(AuthAnswer::Session(session))
	}
}

impl fmt::Debug for AuthManager {
	fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
		formatter
			.debug_struct("AuthManager")
			.field("login_engines", &self.login.keys())
			.field("active_sessions", &self.sessions.lock().len())
			.field("credential_broker", &self.broker)
			.finish_non_exhaustive()
	}
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum AuthMethodKey {
	ApiKey,
	OAuthPkce,
	OAuthDevice,
	ApplicationDefault,
	AwsCredentialChain,
	SessionToken,
}

impl From<AuthMethod> for AuthMethodKey {
	fn from(method: AuthMethod) -> Self {
		match method {
			AuthMethod::ApiKey => Self::ApiKey,
			AuthMethod::OAuthPkce => Self::OAuthPkce,
			AuthMethod::OAuthDevice => Self::OAuthDevice,
			AuthMethod::ApplicationDefault => Self::ApplicationDefault,
			AuthMethod::AwsCredentialChain => Self::AwsCredentialChain,
			AuthMethod::SessionToken => Self::SessionToken,
		}
	}
}

fn select_auth_spec(
	catalog: &Catalog,
	auth: &[AuthSpecId],
	requested: Option<AuthMethod>,
) -> Result<Option<(AuthSpecId, AuthMethod)>, Error> {
	let mut fallback = None;
	for id in auth {
		let spec = catalog.auth_spec(id).ok_or_else(auth_not_found)?;
		let method = auth_method(catalog, spec)?;
		if let Some(requested) = requested {
			if requested == method {
				return Ok(Some((id.to_owned(), method)));
			}
		} else {
			fallback.get_or_insert_with(|| (id.to_owned(), method));
			if matches!(method, AuthMethod::OAuthPkce | AuthMethod::OAuthDevice) {
				return Ok(Some((id.to_owned(), method)));
			}
		}
	}
	Ok(fallback)
}

impl From<AuthMethodKey> for AuthMethod {
	fn from(method: AuthMethodKey) -> Self {
		match method {
			AuthMethodKey::ApiKey => Self::ApiKey,
			AuthMethodKey::OAuthPkce => Self::OAuthPkce,
			AuthMethodKey::OAuthDevice => Self::OAuthDevice,
			AuthMethodKey::ApplicationDefault => Self::ApplicationDefault,
			AuthMethodKey::AwsCredentialChain => Self::AwsCredentialChain,
			AuthMethodKey::SessionToken => Self::SessionToken,
		}
	}
}

fn required_login_methods(
	catalog: &Catalog,
) -> Result<BTreeSet<AuthMethodKey>, AuthManagerBuildError> {
	let mut required = BTreeSet::new();
	for provider in catalog.providers() {
		for id in &provider.auth {
			let spec = catalog
				.auth_spec(id)
				.ok_or_else(|| AuthManagerBuildError::UnknownAuthSpec(id.clone()))?;
			if spec.kind == AuthSpecKind::None {
				continue;
			}
			if spec.kind == AuthSpecKind::Basic {
				// RFC 7617 pairs are leased from declared environment names; no
				// interactive login engine exists or is required.
				continue;
			}
			required.insert(AuthMethodKey::from(
				auth_method(catalog, spec)
					.map_err(|_| AuthManagerBuildError::UnknownAuthSpec(id.clone()))?,
			));
		}
	}
	Ok(required)
}
fn select_login_engine<'a>(
	engines: &'a [Arc<dyn AuthLoginEngine>],
	provider: &omp_catalog::ProviderId<str>,
) -> Option<&'a Arc<dyn AuthLoginEngine>> {
	engines.iter().find(|engine| engine.supports(provider))
}

fn auth_method(
	catalog: &Catalog,
	spec: &omp_catalog::provider::AuthSpec,
) -> Result<AuthMethod, Error> {
	match spec.kind {
		AuthSpecKind::None => Err(auth_unavailable()),
		AuthSpecKind::ApiKey | AuthSpecKind::Bearer | AuthSpecKind::OptionalBearer => {
			Ok(AuthMethod::ApiKey)
		},
		AuthSpecKind::Basic => Err(auth_unavailable()),
		AuthSpecKind::AzureAd | AuthSpecKind::GithubApp => Ok(AuthMethod::SessionToken),
		AuthSpecKind::GcpAdc => Ok(AuthMethod::ApplicationDefault),
		AuthSpecKind::AwsSigv4 => Ok(AuthMethod::AwsCredentialChain),
		AuthSpecKind::OmpSession => Ok(AuthMethod::SessionToken),
		AuthSpecKind::Oauth => {
			let id = spec.oauth.as_ref().ok_or_else(auth_unavailable)?;
			let oauth = catalog.oauth_spec(id).ok_or_else(auth_unavailable)?;
			Ok(match &oauth.flow {
				OAuthFlowSpec::DeviceCode { .. } => AuthMethod::OAuthDevice,
				OAuthFlowSpec::Pkce { .. } | OAuthFlowSpec::Paste { .. } => AuthMethod::OAuthPkce,
				OAuthFlowSpec::Custom { polling: Some(_), .. } => AuthMethod::OAuthDevice,
				OAuthFlowSpec::Custom { polling: None, .. } => AuthMethod::OAuthPkce,
			})
		},
	}
}

fn auth_not_found() -> Error {
	Error::new(
		ErrorKind::TargetNotFound,
		ErrorPhase::Authentication,
		RetryAction::Never,
		ExecutionReceipt::default(),
	)
}

/// The refusal of a login that would store a static secret of `kind` no
/// route of `provider` leases ([`ErrorDetail::LoginKindNotLeased`]).
fn login_kind_not_leased(
	provider: ProviderId,
	kind: CredentialKind,
	remedy: crate::UnleasedLoginRemedy,
) -> Error {
	Error::new(
		ErrorKind::Authentication,
		ErrorPhase::Authentication,
		RetryAction::Never,
		ExecutionReceipt::default(),
	)
	.code(Str::new_static("login_kind_not_leased"))
	.detail(ErrorDetail::LoginKindNotLeased { provider, kind, remedy })
}

fn auth_unavailable() -> Error {
	Error::new(
		ErrorKind::Authentication,
		ErrorPhase::Authentication,
		RetryAction::Never,
		ExecutionReceipt::default(),
	)
}

/// The refresh engine's answer for an account it cannot renew.
fn not_renewable(provider: ProviderId) -> Error {
	Error::credential(
		provider,
		CredentialFailure::NotRenewable,
		RetryAction::Never,
		ExecutionReceipt::default(),
	)
}

fn auth_store_failure() -> Error {
	Error::new(
		ErrorKind::InternalInvariant,
		ErrorPhase::Authentication,
		RetryAction::Never,
		ExecutionReceipt::default(),
	)
}

fn auth_store_error(error: StoreError) -> Error {
	if matches!(error, StoreError::Key(KeyError::Unavailable | KeyError::OsCredential)) {
		Error::new(
			ErrorKind::CredentialStorageUnavailable,
			ErrorPhase::Authentication,
			RetryAction::Never,
			ExecutionReceipt::default(),
		)
	} else {
		auth_store_failure()
	}
}

static LOGIN_SESSION_SEQUENCE: AtomicU64 = AtomicU64::new(1);
const LOGIN_SESSION_TTL: time::Duration = time::Duration::from_hours(1);

fn next_login_session_id() -> LoginSessionId {
	let sequence = LOGIN_SESSION_SEQUENCE.fetch_add(1, Ordering::Relaxed);
	LoginSessionId::from(format!("auth-{sequence}"))
}

fn unix_millis(time: SystemTime) -> Result<u64, Error> {
	let millis = time
		.duration_since(UNIX_EPOCH)
		.map_err(|_| auth_store_failure())?
		.as_millis();
	u64::try_from(millis).map_err(|_| auth_store_failure())
}

fn login_channel_error(error: LoginChannelError) -> Error {
	match error {
		LoginChannelError::Cancelled => Error::new(
			ErrorKind::Cancelled,
			ErrorPhase::Authentication,
			RetryAction::Never,
			ExecutionReceipt::default(),
		),
		_ => auth_unavailable(),
	}
}

fn auth_invalid_request() -> Error {
	Error::new(
		ErrorKind::InvalidRequest,
		ErrorPhase::Authentication,
		RetryAction::Never,
		ExecutionReceipt::default(),
	)
}

fn oauth_client(spec: &AuthSpec) -> Option<OAuthClientSpec> {
	match spec {
		AuthSpec::OAuthPkce(spec) => Some(spec.client.clone()),
		AuthSpec::OAuthDevice(spec) => Some(spec.client.clone()),
		AuthSpec::OAuthPaste(spec) => Some(spec.client.clone()),
		AuthSpec::OAuthCustom(spec) => Some(spec.client.clone()),
		_ => None,
	}
}

fn system_time_from_millis(millis: u64) -> Result<SystemTime, Error> {
	UNIX_EPOCH
		.checked_add(time::Duration::from_millis(millis))
		.ok_or_else(auth_store_failure)
}

fn principal_unresolved() -> Error {
	Error::new(
		ErrorKind::Authentication,
		ErrorPhase::Authentication,
		RetryAction::Never,
		ExecutionReceipt::default(),
	)
}

fn oauth_error(error: OAuthError) -> Error {
	let detail = ErrorDetail::provider(Str::new(error.to_string()));
	match error {
		OAuthError::Cancelled => Error::new(
			ErrorKind::Cancelled,
			ErrorPhase::Authentication,
			RetryAction::Never,
			ExecutionReceipt::default(),
		),
		OAuthError::PrincipalUnresolved => principal_unresolved().detail(detail),
		OAuthError::Provider { status, code, .. } => auth_unavailable()
			.status(Some(status))
			.code(Str::new(code.as_str()))
			.detail(detail),
		OAuthError::ProvisioningRejected { status } => {
			auth_unavailable().status(Some(status)).detail(detail)
		},
		_ => auth_unavailable().detail(detail),
	}
}

fn oauth_custom_error(error: OAuthCustomDispatchError) -> Error {
	match error {
		OAuthCustomDispatchError::Protocol(error) => oauth_error(error),
		OAuthCustomDispatchError::Duplicate(_) | OAuthCustomDispatchError::Unavailable(_) => {
			auth_unavailable()
		},
	}
}

/// The terminal provider answer a refresh failed with, when it failed with one
/// (ADR 0078 Decision 3).
fn terminal_refresh_code(error: &OAuthCredentialManagerError) -> Option<TerminalRefreshCode> {
	let OAuthCredentialManagerError::Refresh(error) = error else {
		return None;
	};
	match &error.kind {
		RefreshErrorKind::Operation(operation) => operation.terminal,
		_ => None,
	}
}

tokio::task_local! {
	/// The child session whose in-process work the current task runs (ADR 0078 Q5).
	static CHILD_SESSION: Str;
}

/// Runs `future` as the work of child session `session`. A credential disable
/// it causes names that child when it reaches the parent's observer.
pub async fn with_child_session<F: std::future::Future>(session: Str, future: F) -> F::Output {
	CHILD_SESSION.scope(session, future).await
}

/// The child session the current task runs for, when one scopes it.
fn disabling_child() -> Option<Str> {
	CHILD_SESSION.try_with(Clone::clone).ok()
}

/// Disables the account and emits `credential_disabled` for a refresh the
/// provider answered with a terminal code. Every other refresh failure keeps
/// the account enabled, on both the built-in and the extension branch.
fn disable_after_terminal_refresh(
	accounts: &AccountPool,
	hooks: &ProviderResponseHooks,
	record: &AccountRecord,
	error: &OAuthCredentialManagerError,
) {
	let Some(terminal) = terminal_refresh_code(error) else {
		return;
	};
	let _ = accounts.set_enabled(&record.account, false);
	if hooks.credential_disabled_subscribed() {
		hooks.observe_credential_disabled(CredentialDisabledObservation {
			provider:      record.provider.clone(),
			account:       Some(record.account.clone()),
			cause:         Str::new(terminal.as_str()),
			child_session: disabling_child(),
		});
	}
}

/// The refresh failure as the request path reads it. A refresh whose outcome is
/// unknown carries its typed reason (ADR 0078 S4).
fn refresh_manager_failure(provider: &ProviderId, error: OAuthCredentialManagerError) -> Error {
	if let OAuthCredentialManagerError::Refresh(refresh) = &error
		&& matches!(refresh.kind, RefreshErrorKind::OutcomeUnknown { .. })
	{
		return Error::credential(
			provider.clone(),
			CredentialFailure::RefreshOutcomeUnknown,
			RetryAction::Never,
			ExecutionReceipt::default(),
		);
	}
	oauth_manager_error(error)
}

fn oauth_manager_error(error: OAuthCredentialManagerError) -> Error {
	match error {
		OAuthCredentialManagerError::OAuth(error) => oauth_error(*error),
		OAuthCredentialManagerError::Refresh(_) => auth_unavailable(),
		OAuthCredentialManagerError::Expired => Error::new(
			ErrorKind::Authentication,
			ErrorPhase::Authentication,
			RetryAction::RefreshCredential,
			ExecutionReceipt::default(),
		),
		OAuthCredentialManagerError::Store(error) => auth_store_error(*error),
		OAuthCredentialManagerError::InvalidTime => auth_store_failure(),
	}
}

fn credential_error(provider: &ProviderId, error: CredentialError) -> Error {
	match error {
		CredentialError::RefreshOutcomeUnknown => Error::credential(
			provider.clone(),
			CredentialFailure::RefreshOutcomeUnknown,
			RetryAction::Never,
			ExecutionReceipt::default(),
		),
		CredentialError::Cancelled => Error::new(
			ErrorKind::Cancelled,
			ErrorPhase::Authentication,
			RetryAction::Never,
			ExecutionReceipt::default(),
		),
		CredentialError::Expired => Error::new(
			ErrorKind::Authentication,
			ErrorPhase::Authentication,
			RetryAction::RefreshCredential,
			ExecutionReceipt::default(),
		),
		CredentialError::StorageLocked { .. } => Error::new(
			ErrorKind::CredentialStorageUnavailable,
			ErrorPhase::Authentication,
			RetryAction::Never,
			ExecutionReceipt::default(),
		),
		CredentialError::RefreshUnavailable => Error::credential(
			provider.clone(),
			CredentialFailure::RefreshUnavailable,
			RetryAction::ReselectRoute,
			ExecutionReceipt::default(),
		),
		CredentialError::InvocationConflict => Error::credential(
			provider.clone(),
			CredentialFailure::InvocationConflict,
			RetryAction::ReselectRoute,
			ExecutionReceipt::default(),
		),
		CredentialError::Unavailable
		| CredentialError::StaleGeneration
		| CredentialError::InvalidSource
		| CredentialError::SourceFailure
		| CredentialError::RefreshFailed
		| CredentialError::KindMismatch { .. } => auth_unavailable(),
	}
}
#[cfg(test)]
mod tests {
	use std::{
		collections::{BTreeSet, VecDeque},
		env, fs,
		sync::{
			Arc,
			atomic::{AtomicUsize, Ordering},
		},
		time::{Duration, SystemTime, UNIX_EPOCH},
	};

	use futures::future::{BoxFuture, FutureExt as _};
	use http::HeaderMap;
	use omp_catalog::{ProviderId, provider::AuthSpecKind, snapshot::Catalog};
	use omp_core::{ExposeSecret as _, SecretString, Str};
	use parking_lot::Mutex;
	use tokio::time;

	use super::{
		AuthLoginEngine, AuthManager, AuthRefreshEngine, CredentialAffinityError,
		CredentialAffinityResolver, OAuthLoginEngine, OfflineRefresh, RefreshingCredentialSource,
		StoredOAuthRefreshEngine, auth_method, auth_store_error, credential_error, select_auth_spec,
		select_login_engine,
	};
	use crate::{
		account::{AccountPin, AccountPool, AccountRecord, RefreshCoordinator, RefreshPolicy},
		answer::{AccountState, AccountSummary, AuthEvent, AuthResponse as AnswerAuthResponse},
		auth::{
			AlibabaCodingPlanLoginEngine, AlibabaTokenPlanLoginEngine, AuthRejection, CredentialError,
			CredentialFuture, CredentialLease, CredentialNeed, CredentialSource, CredentialStore,
			HeadlessKeySource, KeyError, KeyId, LeaseMeta, OAuthClock, OAuthCustomDispatcher,
			OAuthHttpClient, OAuthHttpRequest, OAuthHttpResponse, OAuthTransportError,
			SecretLoginEngine, StoreError, credential_ready,
		},
		call::{AccountRoutingContext, AuthInput, AuthMethod, LoginRequest},
		error::{Error, ErrorKind},
		id::{AccountId, PrincipalId},
	};

	/// A login engine that refuses every login. Listing accounts never starts
	/// one.
	#[derive(Clone, Copy)]
	struct InertLogin(AuthMethod);

	impl AuthLoginEngine for InertLogin {
		fn method(&self) -> AuthMethod {
			self.0
		}

		fn supports(&self, _provider: &omp_catalog::ProviderId<str>) -> bool {
			true
		}

		fn begin(
			&self,
			_request: LoginRequest,
			_spec: omp_catalog::AuthSpecId,
		) -> BoxFuture<'_, Result<crate::answer::AuthSession, Error>> {
			async {
				Err(Error::new(
					ErrorKind::InternalInvariant,
					crate::error::ErrorPhase::Authentication,
					crate::error::RetryAction::Never,
					crate::receipt::ExecutionReceipt::default(),
				))
			}
			.boxed()
		}
	}

	/// ADR 0078 S4: a refresh that reached `dispatching` and left no stored
	/// result reports `RefreshRequired` through the real `ListAccounts`
	/// request. A refresh that only reserved its lease stays `Active`.
	#[tokio::test]
	async fn list_accounts_reports_refresh_required_only_after_a_dispatch() {
		let directory = tempfile::tempdir().expect("temporary directory");
		let keys = Arc::new(HeadlessKeySource::new(KeyId::new("list-refresh-key"), [0x61; 32]));
		let store = Arc::new(
			CredentialStore::open_with(
				directory.path().join("credentials.sqlite"),
				keys,
				crate::auth::StoreOptions { refresh_send_marker: true },
			)
			.expect("credential store"),
		);
		let state = Arc::new(
			crate::account::AccountStateStore::open(directory.path().join("credentials.sqlite"))
				.expect("state"),
		);
		let pool = AccountPool::with_store(state).expect("pool");
		let account = AccountId::from("list-refresh:acct");
		let principal = PrincipalId::from("list-refresh-principal");
		let metadata = store
			.put(super::CredentialWrite {
				account_id:          &account,
				principal_id:        &principal,
				kind:                "oauth",
				secret:              &omp_core::SecretBox::new(Box::new(b"bundle".to_vec())),
				expires_at_ms:       None,
				origin:              super::CredentialOrigin::Persistent,
				now_ms:              1,
				expected_generation: None,
			})
			.expect("stored credential");
		pool
			.upsert(AccountRecord {
				account:               account.clone(),
				principal:             principal.clone(),
				provider:              ProviderId::from("provider"),
				routes:                BTreeSet::new(),
				enabled:               true,
				credential_generation: metadata.generation,
				routing:               AccountRoutingContext::default(),
			})
			.expect("register account");
		// The constructor requires a login engine for every method the catalog
		// names. Listing never starts a login, so each engine only refuses.
		let catalog = Arc::new(Catalog::embedded().clone());
		let engines = [
			AuthMethod::ApiKey,
			AuthMethod::OAuthPkce,
			AuthMethod::OAuthDevice,
			AuthMethod::ApplicationDefault,
			AuthMethod::AwsCredentialChain,
			AuthMethod::SessionToken,
		]
		.into_iter()
		.map(|method| Arc::new(InertLogin(method)) as Arc<dyn AuthLoginEngine>)
		.collect();
		let manager = AuthManager::new(
			Arc::clone(&catalog),
			Arc::clone(&store),
			crate::auth::CredentialBroker::system(
				&catalog,
				crate::auth::CredentialBrokerEngines::default(),
			)
			.expect("broker"),
			pool,
			engines,
			Arc::new(OfflineRefresh),
		)
		.expect("manager");
		let listed = |manager: &AuthManager| {
			let manager = manager.clone();
			async move {
				match manager
					.execute(crate::call::AuthRequest::ListAccounts { provider: None })
					.await
				{
					Ok(crate::answer::AuthAnswer::Accounts(accounts)) => accounts,
					Ok(_) => panic!("ListAccounts answers accounts"),
					Err(error) => panic!("ListAccounts succeeds: {error:?}"),
				}
			}
		};
		assert_eq!(listed(&manager).await[0].state, AccountState::Active);

		// A lease that only reserved, then expired, does not block.
		let lease = match store
			.try_acquire_refresh_lease(
				&account,
				"list-owner",
				SystemTime::now(),
				Duration::from_secs(30),
				metadata.generation,
			)
			.expect("acquire")
		{
			crate::auth::store::RefreshAcquireOutcome::Acquired(lease) => lease,
			other => panic!("the lease is acquired: {other:?}"),
		};
		assert_eq!(listed(&manager).await[0].state, AccountState::Active, "reserved never blocks");

		// Once the dispatch boundary is committed, the account needs a login.
		store
			.mark_refresh_dispatching(&lease, metadata.generation, SystemTime::now())
			.expect("dispatch commit");
		assert_eq!(listed(&manager).await[0].state, AccountState::RefreshRequired);
	}

	#[test]
	fn credential_affinity_restores_without_persisting_identity() {
		let pool = AccountPool::new();
		let provider = ProviderId::from("provider");
		let account = AccountRecord {
			account:               AccountId::from("raw-account-uuid"),
			principal:             PrincipalId::from("person@example.test"),
			provider:              provider.clone(),
			routes:                BTreeSet::new(),
			enabled:               true,
			credential_generation: 1,
			routing:               AccountRoutingContext::default(),
		};
		pool.upsert(account.clone()).expect("register account");
		let resolver = CredentialAffinityResolver::new([7; 32]);
		let digest = resolver.digest(&account);
		assert!(!digest.as_str().contains(account.account.as_str()));
		assert!(!digest.as_str().contains(account.principal.as_str()));
		assert_eq!(resolver.resolve(&pool, &provider, &digest).unwrap(), account);
		assert_eq!(
			CredentialAffinityResolver::new([8; 32]).resolve(&pool, &provider, &digest),
			Err(CredentialAffinityError::NotFound)
		);
	}

	#[test]
	fn session_pins_resolve_to_live_accounts_and_fail_closed_otherwise() {
		let pool = AccountPool::new();
		let provider = ProviderId::from("provider");
		let account = AccountRecord {
			account:               AccountId::from("raw-account-uuid"),
			principal:             PrincipalId::from("person@example.test"),
			provider:              provider.clone(),
			routes:                BTreeSet::new(),
			enabled:               true,
			credential_generation: 1,
			routing:               AccountRoutingContext::default(),
		};
		pool.upsert(account.clone()).expect("register account");
		let resolver = CredentialAffinityResolver::new([7; 32]);
		let digest = resolver.digest(&account);
		let recorded = crate::account::with_pin(&omp_con::Kv::new(), &provider, &digest);
		assert!(
			!format!("{recorded:?}").contains("raw-account-uuid"),
			"the recorded pin carries no account identity"
		);
		assert_eq!(
			resolver
				.session_pins(&pool, &recorded)
				.for_provider(&provider),
			Some(&AccountPin::Account(account.account.clone()))
		);
		let malformed = omp_con::Kv(
			recorded
				.iter()
				.map(|(key, _)| (key.clone(), omp_con::Value::Str(omp_core::Str::new("not-a-digest"))))
				.collect(),
		);
		assert_eq!(
			resolver
				.session_pins(&pool, &malformed)
				.for_provider(&provider),
			Some(&AccountPin::Unresolved)
		);
		pool.remove(&account.account).expect("remove account");
		assert_eq!(
			resolver
				.session_pins(&pool, &recorded)
				.for_provider(&provider),
			Some(&AccountPin::Unresolved)
		);
		let cleared = crate::account::without_pin(&recorded, &provider);
		assert!(resolver.session_pins(&pool, &cleared).is_empty());
	}

	#[test]
	fn naming_an_account_never_changes_its_pin_digest_or_reaches_the_recorded_pin() {
		let pool = AccountPool::new();
		let provider = ProviderId::from("provider");
		let account = AccountRecord {
			account:               AccountId::from("provider:raw"),
			principal:             PrincipalId::from("raw"),
			provider:              provider.clone(),
			routes:                BTreeSet::new(),
			enabled:               true,
			credential_generation: 1,
			routing:               AccountRoutingContext::default(),
		};
		pool.upsert(account.clone()).expect("register account");
		let resolver = CredentialAffinityResolver::new([7; 32]);
		let before = resolver.digest(&account);
		pool
			.set_name(&account.account, crate::account::AccountName::parse("work-name").unwrap())
			.expect("name");
		let digest = resolver.digest(&pool.account(&account.account).expect("account"));
		assert_eq!(digest, before);
		let recorded = crate::account::with_pin(&omp_con::Kv::new(), &provider, &digest);
		assert!(!format!("{recorded:?}").contains("work-name"));
		assert_eq!(
			resolver
				.session_pins(&pool, &recorded)
				.for_provider(&provider),
			Some(&AccountPin::Account(account.account))
		);
	}

	#[tokio::test]
	async fn logout_releases_the_account_name() {
		let directory = tempfile::tempdir().expect("data dir");
		let database = directory.path().join("credentials.db");
		let store = Arc::new(
			CredentialStore::open(
				&database,
				Arc::new(HeadlessKeySource::new(KeyId::new("account-names"), [3; 32])),
			)
			.expect("credential store"),
		);
		let state = Arc::new(crate::account::AccountStateStore::open(&database).expect("state"));
		let pool = AccountPool::with_store(Arc::clone(&state)).expect("pool");
		let account = AccountId::from("provider:raw");
		pool
			.upsert(AccountRecord {
				account:               account.clone(),
				principal:             PrincipalId::from("raw"),
				provider:              ProviderId::from("provider"),
				routes:                BTreeSet::new(),
				enabled:               true,
				credential_generation: 1,
				routing:               AccountRoutingContext::default(),
			})
			.expect("register account");
		let name = crate::account::AccountName::parse("work").unwrap();
		pool.set_name(&account, name.clone()).expect("name");
		let control = super::AuthControlHandle::offline(
			Arc::new(omp_catalog::Catalog::embedded().clone()),
			store,
			pool.clone(),
		)
		.expect("control");
		assert_eq!(control.account_name(&account), Some(name));
		control.delete(account.clone()).await.expect("logout");
		assert_eq!(control.account_name(&account), None);
		assert!(state.load_names().expect("names").is_empty(), "the stored name is released too");
		assert!(pool.account(&account).is_none());
		assert!(state.load_accounts().expect("stored accounts").is_empty());
		let reloaded = AccountPool::with_store(state).expect("reloaded pool");
		assert!(reloaded.account(&account).is_none(), "logout survives reload");
	}

	/// Opens the encrypted store and account pool of `database` behind an
	/// offline control handle over the embedded catalog.
	fn kind_control(
		database: &std::path::Path,
	) -> (Arc<Catalog>, Arc<CredentialStore>, AccountPool, super::AuthControlHandle) {
		let store = Arc::new(
			CredentialStore::open(
				database,
				Arc::new(HeadlessKeySource::new(KeyId::new("kind-repair"), [4; 32])),
			)
			.expect("credential store"),
		);
		let state = Arc::new(crate::account::AccountStateStore::open(database).expect("state"));
		let pool = AccountPool::with_store(state).expect("pool");
		let catalog = Arc::new(Catalog::embedded().clone());
		let control =
			super::AuthControlHandle::offline(Arc::clone(&catalog), Arc::clone(&store), pool.clone())
				.expect("control");
		(catalog, store, pool, control)
	}

	/// Writes a row the way earlier writers did, under `kind` exactly as
	/// given, and registers its account.
	fn write_earlier_row(
		store: &CredentialStore,
		pool: &AccountPool,
		provider: &str,
		identity: &str,
		kind: &str,
		secret: &[u8],
		expires_at_ms: Option<u64>,
	) -> super::CredentialMetadata {
		let account = AccountId::from(format!("{provider}:{identity}"));
		let principal = PrincipalId::from(identity);
		let metadata = store
			.put(super::CredentialWrite {
				account_id: &account,
				principal_id: &principal,
				kind,
				secret: &omp_core::SecretBox::new(Box::new(secret.to_vec())),
				expires_at_ms,
				origin: super::CredentialOrigin::Persistent,
				now_ms: 1,
				expected_generation: None,
			})
			.expect("earlier row");
		pool
			.upsert(AccountRecord {
				account,
				principal,
				provider: ProviderId::from(provider),
				routes: BTreeSet::new(),
				enabled: true,
				credential_generation: metadata.generation,
				routing: AccountRoutingContext::default(),
			})
			.expect("earlier account");
		metadata
	}

	/// Under the bundled catalog no API-key or session-token login is
	/// refused: the kind each provider's login stores is one some route of the
	/// provider leases. Only a `models.toml` auth can make a login's kind one
	/// no route takes.
	#[test]
	fn bundled_logins_store_a_kind_some_route_leases() {
		let catalog = Catalog::embedded();
		let mut logins = 0_usize;
		for provider in catalog.providers() {
			for method in [AuthMethod::ApiKey, AuthMethod::SessionToken] {
				let Ok(Some((spec, _))) = select_auth_spec(catalog, &provider.auth, Some(method))
				else {
					continue;
				};
				let Some(kind) =
					super::static_secret_kind(catalog.auth_spec(&spec).expect("declared auth").kind)
				else {
					continue;
				};
				let stored = super::leased_static_secret_kind(catalog, &provider.id, kind)
					.expect("a static secret");
				assert_eq!(
					super::unleased_login_remedy(catalog, &provider.id, stored),
					None,
					"{}: a {method:?} login stores {stored}",
					provider.id
				);
				logins += 1;
			}
		}
		assert!(logins > 0, "some bundled provider takes a key login");
	}

	/// Every control-plane write stores a static secret under the kind its
	/// provider leases: an API key for a bearer-only provider as `bearer`,
	/// and the extension SDK spellings as the store's; OAuth material and
	/// kinds the provider leases are stored as written.
	#[test]
	fn control_writes_store_static_secrets_under_the_leased_kind() {
		let directory = tempfile::tempdir().expect("data dir");
		let (_, _, _, control) = kind_control(&directory.path().join("credentials.db"));
		let write = |provider: &str, identity: &str, kind: &'static str| {
			control
				.store(super::CredentialControlWrite {
					provider:      ProviderId::from(provider),
					principal:     PrincipalId::from(identity),
					identity:      Some(omp_core::Str::new(identity)),
					kind:          omp_core::Str::new_static(kind),
					secret:        omp_core::Secret::from(b"fake-written-secret".to_vec()),
					expires_at_ms: None,
				})
				.expect("write")
				.0
				.kind
		};
		assert_eq!(write("huggingface", "import", "api-key").as_str(), "bearer");
		assert_eq!(write("huggingface", "extension", "api_key").as_str(), "bearer");
		assert_eq!(write("anthropic", "import", "api-key").as_str(), "api-key");
		assert_eq!(write("anthropic", "extension", "api_key").as_str(), "api-key");
		assert_eq!(write("anthropic", "bearer", "bearer").as_str(), "bearer");
		assert_eq!(write("anthropic", "session", "session").as_str(), "session-token");
		assert_eq!(write("anthropic", "oauth", "oauth").as_str(), "oauth");
		// A bearer token for a provider whose routes take its key in a query
		// parameter keeps its kind, which those routes refuse, instead of
		// being sent as `?key=`.
		assert_eq!(write("google", "extension", "bearer").as_str(), "bearer");
	}

	/// Rows earlier writers stored under a kind their provider's routes do not
	/// lease are re-stored once under the kind a write stores now,
	/// re-encrypted with the same secret, principal, and expiry. Only the pool
	/// generation moves, so a change another process made to the account
	/// after this handle loaded it survives. Rows already right are kept.
	#[tokio::test]
	async fn repair_restores_mismatched_static_secrets_under_the_provider_kind() {
		let directory = tempfile::tempdir().expect("data dir");
		let database = directory.path().join("credentials.db");
		let (catalog, store, pool, control) = kind_control(&database);
		// A Kilo-style static key imported with its v1 expiry.
		let expires_at_ms = Some(4_102_444_800_000);
		let hf = write_earlier_row(
			&store,
			&pool,
			"huggingface",
			"agent-db",
			"api-key",
			b"hf-fake-repair-token",
			expires_at_ms,
		);
		let extension = write_earlier_row(
			&store,
			&pool,
			"anthropic",
			"extension",
			"api_key",
			b"sk-ant-fake-sdk",
			None,
		);
		let session =
			write_earlier_row(&store, &pool, "anthropic", "session", "session", b"fake-session", None);
		let kept = [
			write_earlier_row(&store, &pool, "anthropic", "api-key", "api-key", b"sk-ant-kept", None),
			write_earlier_row(&store, &pool, "anthropic", "oauth", "oauth", b"fake-oauth", None),
			// A bearer token for a provider whose routes take its key in a query
			// parameter: moving it would send it as `?key=`.
			write_earlier_row(&store, &pool, "google", "extension", "bearer", b"fake-google", None),
		];
		// Another process disables the account after this handle loaded it.
		AccountPool::with_store(Arc::new(
			crate::account::AccountStateStore::open(&database).expect("state"),
		))
		.expect("other process")
		.set_enabled(&hf.account_id, false)
		.expect("disabled elsewhere");
		// A process whose key source is unavailable cannot decrypt a row to
		// re-store it.
		let locked = super::AuthControlHandle::offline(
			Arc::clone(&catalog),
			Arc::new(
				CredentialStore::open(&database, Arc::new(crate::auth::UnavailableKeySource))
					.expect("locked store"),
			),
			pool.clone(),
		)
		.expect("locked control");
		let locked = locked.repair_static_secret_kinds().expect("metadata lists");
		assert!(locked.repaired.is_empty(), "a locked store repairs nothing");
		assert_eq!(
			locked
				.failed
				.iter()
				.map(|failure| {
					assert!(
						matches!(
							failure.error,
							super::SecretKindRepairError::NotRestored(StoreError::Key(
								KeyError::Unavailable
							))
						),
						"{failure:?}"
					);
					failure.repair.account.as_str()
				})
				.collect::<Vec<_>>(),
			[extension.account_id.as_str(), session.account_id.as_str(), hf.account_id.as_str()],
			"every row that needs re-storing is tried"
		);
		assert_eq!(
			store.metadata(&hf.account_id).expect("metadata"),
			Some(hf.clone()),
			"a failed repair leaves the row"
		);

		let outcome = control.repair_static_secret_kinds().expect("repair");
		assert!(outcome.failed.is_empty(), "{:?}", outcome.failed);
		let repairs = outcome.repaired;

		let repaired = |account: &AccountId, stored: &'static str, kind| super::SecretKindRepair {
			account:  account.clone(),
			provider: pool.account(account).expect("account").provider,
			stored:   omp_core::Str::new_static(stored),
			repaired: kind,
		};
		assert_eq!(repairs, [
			repaired(&extension.account_id, "api_key", crate::auth::CredentialKind::ApiKey),
			repaired(&session.account_id, "session", crate::auth::CredentialKind::SessionToken),
			repaired(&hf.account_id, "api-key", crate::auth::CredentialKind::Bearer),
		]);
		let metadata = |account: &AccountId| {
			control
				.metadata(account)
				.expect("metadata")
				.expect("stored")
		};
		let restored = metadata(&hf.account_id);
		assert_eq!(restored.kind.as_str(), "bearer");
		assert_eq!(restored.generation, hf.generation + 1);
		assert_eq!(restored.principal_id, hf.principal_id);
		assert_eq!(restored.expires_at_ms, expires_at_ms, "the repair keeps the expiry");
		assert_eq!(metadata(&extension.account_id).kind.as_str(), "api-key");
		assert_eq!(metadata(&session.account_id).kind.as_str(), "session-token");
		for row in kept {
			assert_eq!(metadata(&row.account_id), row);
		}
		assert_eq!(
			pool
				.account(&hf.account_id)
				.expect("account")
				.credential_generation,
			restored.generation
		);
		let reloaded = AccountPool::with_store(Arc::new(
			crate::account::AccountStateStore::open(&database).expect("state"),
		))
		.expect("reloaded pool")
		.account(&hf.account_id)
		.expect("account kept");
		assert!(!reloaded.enabled, "the disable made after the handle opened survives");
		assert_eq!(reloaded.credential_generation, restored.generation);
		// The repaired row leases on the provider's bearer authentication with
		// the secret it held before.
		let spec = catalog
			.provider(ProviderId::from_ref("huggingface"))
			.expect("huggingface")
			.auth[0]
			.clone();
		let broker = crate::auth::CredentialBroker::from_catalog(
			&catalog,
			Arc::new(NoEnvironment),
			crate::auth::CredentialBrokerEngines {
				stored: Some(Arc::new(crate::auth::StoredCredentialSource::new(store))),
				..Default::default()
			},
		)
		.expect("broker");
		let lease = broker
			.lease(CredentialNeed {
				spec,
				account: Some(hf.account_id.clone()),
				principal: None,
				valid_after: SystemTime::now(),
				credential: Default::default(),
			})
			.await
			.expect("bearer lease");
		assert_eq!(lease.kind(), crate::auth::CredentialKind::Bearer);
		assert_eq!(lease.scalar_secret().expect("scalar").expose_secret(), "hf-fake-repair-token");
		let again = control.repair_static_secret_kinds().expect("again");
		assert!(again.repaired.is_empty() && again.failed.is_empty(), "{again:?}");
	}

	/// A row the repair cannot decrypt (sealed under a key the active key
	/// source does not hold) is reported with its account and left as it was,
	/// and a mismatched row listed after it is still re-stored.
	#[test]
	fn repair_continues_past_a_row_it_cannot_decrypt() {
		let directory = tempfile::tempdir().expect("data dir");
		let database = directory.path().join("credentials.db");
		let (_, store, pool, control) = kind_control(&database);
		// Sealed under a key another key source held, and listed first
		// (`anthropic:…` sorts before `huggingface:…`).
		let foreign = CredentialStore::open(
			&database,
			Arc::new(HeadlessKeySource::new(KeyId::new("other-source"), [9; 32])),
		)
		.expect("other store");
		let sealed =
			write_earlier_row(&foreign, &pool, "anthropic", "sealed", "api_key", b"sk-ant-fake", None);
		let hf = write_earlier_row(
			&store,
			&pool,
			"huggingface",
			"agent-db",
			"api-key",
			b"hf-fake-after",
			None,
		);

		let outcome = control
			.repair_static_secret_kinds()
			.expect("metadata lists");

		assert_eq!(
			outcome
				.repaired
				.iter()
				.map(|repair| (repair.account.as_str(), repair.repaired))
				.collect::<Vec<_>>(),
			[(hf.account_id.as_str(), crate::auth::CredentialKind::Bearer)]
		);
		let [failure] = outcome.failed.as_slice() else {
			panic!("one row cannot be re-stored: {:?}", outcome.failed);
		};
		assert_eq!(failure.repair.account, sealed.account_id);
		assert_eq!(failure.repair.stored.as_str(), "api_key");
		assert_eq!(failure.repair.repaired, crate::auth::CredentialKind::ApiKey);
		assert!(
			matches!(
				failure.error,
				super::SecretKindRepairError::NotRestored(StoreError::Key(KeyError::NotFound(_)))
			),
			"{failure:?}"
		);
		assert!(outcome.restored_elsewhere.is_empty(), "{outcome:?}");
		assert_eq!(store.metadata(&sealed.account_id).expect("metadata"), Some(sealed));
		assert_eq!(
			store
				.metadata(&hf.account_id)
				.expect("metadata")
				.expect("row")
				.kind
				.as_str(),
			"bearer"
		);
	}

	/// Two launches that start together race to re-store a row: the one whose
	/// write loses the generation check finds the row already under the kind
	/// and reports it as re-stored elsewhere, not as a failure. A row another
	/// writer left under a kind the routes still do not lease is a failure that
	/// keeps its kind, and a later pass re-stores it.
	#[test]
	fn a_row_another_writer_restored_first_is_not_a_failure() {
		let directory = tempfile::tempdir().expect("data dir");
		let database = directory.path().join("credentials.db");
		let (catalog, store, pool, control) = kind_control(&database);
		let raced = write_earlier_row(
			&store,
			&pool,
			"huggingface",
			"raced",
			"api-key",
			b"hf-fake-raced",
			None,
		);
		let record = pool.account(&raced.account_id).expect("account");
		// Another launch over the same stores re-stores the row first.
		let other = super::AuthControlHandle::offline(
			Arc::clone(&catalog),
			Arc::clone(&store),
			AccountPool::with_store(Arc::new(
				crate::account::AccountStateStore::open(&database).expect("state"),
			))
			.expect("other pool"),
		)
		.expect("other launch");
		let first = other
			.repair_static_secret_kinds()
			.expect("other launch repairs");
		assert_eq!(first.repaired.len(), 1, "{first:?}");

		assert!(matches!(
			control.restore_static_secret(&raced, &record, crate::auth::CredentialKind::Bearer),
			Ok(super::RestoredBy::AnotherWriter)
		));
		let restored = store
			.metadata(&raced.account_id)
			.expect("metadata")
			.expect("row");
		assert_eq!(
			(restored.kind.as_str(), restored.generation),
			("bearer", raced.generation + 1),
			"the first writer's row stays"
		);

		// Another writer stores the key again under the kind the routes refuse.
		let rewritten = write_earlier_row(
			&store,
			&pool,
			"huggingface",
			"rewritten",
			"api-key",
			b"hf-fake-rewritten",
			None,
		);
		let record = pool.account(&rewritten.account_id).expect("account");
		store
			.put(super::CredentialWrite {
				account_id:          &rewritten.account_id,
				principal_id:        &rewritten.principal_id,
				kind:                "api-key",
				secret:              &omp_core::SecretBox::new(Box::new(b"hf-fake-again".to_vec())),
				expires_at_ms:       None,
				origin:              super::CredentialOrigin::Persistent,
				now_ms:              2,
				expected_generation: Some(rewritten.generation),
			})
			.expect("rewritten elsewhere");
		let failure =
			control.restore_static_secret(&rewritten, &record, crate::auth::CredentialKind::Bearer);
		assert!(
			matches!(
				failure,
				Err(super::SecretKindRepairError::NotRestored(StoreError::GenerationConflict))
			),
			"{:?}",
			failure.err()
		);
		let later = control.repair_static_secret_kinds().expect("later pass");
		assert!(later.failed.is_empty(), "{later:?}");
		assert_eq!(
			later
				.repaired
				.iter()
				.map(|repair| repair.account.as_str())
				.collect::<Vec<_>>(),
			[rewritten.account_id.as_str()]
		);
	}

	/// A row re-stored after another process removed its account from the
	/// account state is reported with the generation the pool did not take,
	/// not as a row left for a later pass: its kind is right now, and a later
	/// pass finds nothing to re-store.
	#[test]
	fn a_restored_row_the_pool_refuses_is_reported_as_restored() {
		let directory = tempfile::tempdir().expect("data dir");
		let database = directory.path().join("credentials.db");
		let (_, store, pool, control) = kind_control(&database);
		let removed = write_earlier_row(
			&store,
			&pool,
			"huggingface",
			"removed",
			"api-key",
			b"hf-fake-removed",
			None,
		);
		crate::account::AccountStateStore::open(&database)
			.expect("state")
			.purge_account(&removed.account_id)
			.expect("removed elsewhere");

		let outcome = control.repair_static_secret_kinds().expect("repair");

		assert!(outcome.repaired.is_empty() && outcome.restored_elsewhere.is_empty(), "{outcome:?}");
		let [failure] = outcome.failed.as_slice() else {
			panic!("the pool refuses one row: {:?}", outcome.failed);
		};
		assert_eq!(failure.repair.account, removed.account_id);
		let generation = removed.generation + 1;
		assert!(
			matches!(
				failure.error,
				super::SecretKindRepairError::PoolRefused { generation: refused } if refused == generation
			),
			"{failure:?}"
		);
		assert_eq!(
			failure.error.to_string(),
			format!(
				"the credential was re-stored as generation {generation}, but the account pool did \
				 not take that generation"
			)
		);
		let row = store
			.metadata(&removed.account_id)
			.expect("metadata")
			.expect("row");
		assert_eq!((row.kind.as_str(), row.generation), ("bearer", generation));
		let again = control.repair_static_secret_kinds().expect("again");
		assert!(
			again.repaired.is_empty()
				&& again.failed.is_empty()
				&& again.restored_elsewhere.is_empty(),
			"{again:?}"
		);
	}

	/// The stored refresh engine names a static key as not renewable instead
	/// of failing like a refresh that ran; the refreshing source then answers
	/// a refresh as unavailable (as every nonrenewable source does) and keeps
	/// an expired static key expired.
	#[tokio::test]
	async fn static_keys_are_not_renewable() {
		let directory = tempfile::tempdir().expect("data dir");
		let database = directory.path().join("credentials.db");
		let (catalog, store, pool, _) = kind_control(&database);
		// GitHub Copilot renews OAuth bundles, so only the row's kind makes
		// this key unrenewable.
		let key = write_earlier_row(
			&store,
			&pool,
			"github-copilot",
			"agent-db",
			"bearer",
			b"fake-static-token",
			Some(2),
		);
		let http = Arc::new(super::super::SystemOAuthHttpClient::new());
		let clock = Arc::new(super::super::SystemOAuthClock);
		let engine = Arc::new(StoredOAuthRefreshEngine::new(
			catalog,
			Arc::clone(&store),
			pool,
			Arc::clone(&http),
			Arc::clone(&clock),
			Arc::new(OAuthCustomDispatcher::builtin(http, clock).expect("dispatcher")),
			Arc::new(
				RefreshCoordinator::new("static-refresh-test", RefreshPolicy::default())
					.expect("coordinator"),
			),
		));
		let error = engine
			.refresh(key.account_id.clone())
			.await
			.expect_err("a static key does not renew");
		assert_eq!(error.code.as_deref(), Some("not_renewable"));
		assert!(matches!(
			error.detail_ref(),
			Some(crate::error::ErrorDetail::Credential {
				reason: crate::error::CredentialFailure::NotRenewable,
				..
			})
		));
		let source = RefreshingCredentialSource::new(
			Arc::new(crate::auth::StoredCredentialSource::new(store)),
			engine,
		);
		let need = || CredentialNeed {
			spec:        omp_catalog::AuthSpecId::new("github-copilot"),
			account:     Some(key.account_id.clone()),
			principal:   None,
			valid_after: SystemTime::now(),
			credential:  Default::default(),
		};
		assert_eq!(
			source.refresh_lease(need()).await.expect_err("no renewal"),
			CredentialError::Unavailable
		);
		assert_eq!(source.lease(need()).await.expect_err("expired"), CredentialError::Expired);
	}

	/// A refresh engine failure other than an unrenewable account is a failed
	/// refresh, whether a refresh was asked for or an expired generation was
	/// being renewed, and a cancelled refresh stays a cancellation.
	#[tokio::test]
	async fn failed_refreshes_are_refresh_failures() {
		struct Failing(ErrorKind);

		impl AuthRefreshEngine for Failing {
			fn refresh(&self, _: AccountId) -> BoxFuture<'_, Result<AccountSummary, Error>> {
				let error = Error::new(
					self.0,
					crate::error::ErrorPhase::Authentication,
					crate::error::RetryAction::Never,
					crate::receipt::ExecutionReceipt::default(),
				);
				futures::future::ready(Err(error)).boxed()
			}
		}

		let directory = tempfile::tempdir().expect("data dir");
		let (_, store, pool, _) = kind_control(&directory.path().join("credentials.db"));
		let key =
			write_earlier_row(&store, &pool, "github-copilot", "oauth", "bearer", b"fake-token", None);
		let expired = write_earlier_row(
			&store,
			&pool,
			"github-copilot",
			"expired",
			"bearer",
			b"fake-expired-token",
			Some(2),
		);
		let need = |account: &AccountId| CredentialNeed {
			spec:        omp_catalog::AuthSpecId::new("github-copilot"),
			account:     Some(account.clone()),
			principal:   None,
			valid_after: SystemTime::now(),
			credential:  Default::default(),
		};
		for (kind, expected) in [
			(ErrorKind::Connectivity, CredentialError::RefreshUnavailable),
			(ErrorKind::Cancelled, CredentialError::Cancelled),
		] {
			let source = RefreshingCredentialSource::new(
				Arc::new(crate::auth::StoredCredentialSource::new(Arc::clone(&store))),
				Arc::new(Failing(kind)),
			);
			let error = source
				.refresh_lease(need(&key.account_id))
				.await
				.expect_err("the refresh fails");
			assert_eq!(error, expected, "{kind:?}");
			let error = source
				.lease(need(&expired.account_id))
				.await
				.expect_err("the renewal fails");
			assert_eq!(error, expected, "renewing an expired generation, {kind:?}");
		}
	}

	use crate::{
		account::TerminalRefreshCode,
		codec::{
			CredentialDisabledObservation, ProviderHookCredential, ProviderHookError,
			ProviderHookObserver, ProviderRefreshHookRequest, ProviderResponseHooks,
			ProviderResponseObservation, ProviderResponseObserver,
		},
	};

	/// Stands in for an extension: its `provider_refresh` fails with a fixed
	/// answer, and every `credential_disabled` fact it is offered is recorded.
	struct RefreshHookAnswer {
		subscribed: bool,
		answer:     ProviderHookError,
		disabled:   Mutex<Vec<CredentialDisabledObservation>>,
		calls:      std::sync::atomic::AtomicUsize,
	}

	impl RefreshHookAnswer {
		fn new(subscribed: bool, answer: ProviderHookError) -> Self {
			Self {
				subscribed,
				answer,
				disabled: Mutex::new(Vec::new()),
				calls: std::sync::atomic::AtomicUsize::new(0),
			}
		}

		fn causes(&self) -> Vec<String> {
			self
				.disabled
				.lock()
				.iter()
				.map(|observation| observation.cause.as_str().to_owned())
				.collect()
		}

		/// Returns the child session each recorded disable names, in arrival
		/// order.
		fn child_sessions(&self) -> Vec<Option<String>> {
			self
				.disabled
				.lock()
				.iter()
				.map(|observation| {
					observation
						.child_session
						.as_ref()
						.map(|session| session.as_str().to_owned())
				})
				.collect()
		}

		/// Returns how many `provider_refresh` calls the extension received.
		fn calls(&self) -> usize {
			self.calls.load(std::sync::atomic::Ordering::SeqCst)
		}
	}

	impl ProviderHookObserver for RefreshHookAnswer {
		fn provider_refresh_subscribed(&self, _provider: &ProviderId<str>) -> bool {
			self.subscribed
		}

		fn provider_refresh<'a>(
			&'a self,
			_request: ProviderRefreshHookRequest,
		) -> std::pin::Pin<
			Box<dyn Future<Output = Result<ProviderHookCredential, ProviderHookError>> + Send + 'a>,
		> {
			self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
			let answer = self.answer;
			Box::pin(async move { Err(answer) })
		}
	}

	impl ProviderResponseObserver for RefreshHookAnswer {
		fn subscribed(&self) -> bool {
			true
		}

		fn observe(&self, _observation: ProviderResponseObservation) {}

		fn credential_disabled_subscribed(&self) -> bool {
			true
		}

		fn observe_credential_disabled(&self, observation: CredentialDisabledObservation) {
			self.disabled.lock().push(observation);
		}
	}

	/// Answers every request with the token endpoint's refusal of a revoked
	/// grant.
	struct RevokedGrant;

	impl OAuthHttpClient for RevokedGrant {
		fn execute(
			&self,
			_request: OAuthHttpRequest,
		) -> BoxFuture<'_, Result<OAuthHttpResponse, OAuthTransportError>> {
			async {
				Ok(OAuthHttpResponse {
					status:  400,
					headers: HeaderMap::new(),
					body:    SecretString::from(r#"{"error":"invalid_grant"}"#.to_owned()),
				})
			}
			.boxed()
		}
	}

	/// Fails every request before a response arrives.
	struct Unreachable;

	impl OAuthHttpClient for Unreachable {
		fn execute(
			&self,
			_request: OAuthHttpRequest,
		) -> BoxFuture<'_, Result<OAuthHttpResponse, OAuthTransportError>> {
			async { Err(OAuthTransportError) }.boxed()
		}
	}

	/// Imports a renewable Kimi OAuth grant into a fresh store and returns the
	/// pool holding it, its account, and an engine refreshing it over `http`.
	fn renewable_refresh_fixture<C>(
		name: &'static str,
		http: Arc<C>,
	) -> (AccountPool, AccountId, StoredOAuthRefreshEngine<C, ImmediateClock>)
	where
		C: OAuthHttpClient + 'static,
	{
		renewable_refresh_fixture_with(name, http, crate::auth::StoreOptions::default())
	}

	/// The renewable-refresh fixture over a credential store opened with
	/// `options`.
	fn renewable_refresh_fixture_with<C>(
		name: &'static str,
		http: Arc<C>,
		options: crate::auth::StoreOptions,
	) -> (AccountPool, AccountId, StoredOAuthRefreshEngine<C, ImmediateClock>)
	where
		C: OAuthHttpClient + 'static,
	{
		let suffix = SystemTime::now()
			.duration_since(UNIX_EPOCH)
			.unwrap()
			.as_nanos();
		let store_path =
			env::temp_dir().join(format!("omp-{name}-{}-{suffix}.sqlite", std::process::id()));
		let store = Arc::new(
			CredentialStore::open_with(
				&store_path,
				Arc::new(HeadlessKeySource::new(KeyId::new(name), [12; 32])),
				options,
			)
			.expect("credential store"),
		);
		let catalog = Arc::new(Catalog::embedded().clone());
		let accounts = AccountPool::new();
		let control = super::AuthControlHandle::offline(
			Arc::clone(&catalog),
			Arc::clone(&store),
			accounts.clone(),
		)
		.expect("control");
		let (_, record) = control
			.import_oauth(super::OAuthControlImport {
				provider:      ProviderId::from("kimi-code"),
				principal:     PrincipalId::from("kimi-user-42"),
				identity:      Some(Str::from(format!("account:{name}").as_str())),
				access_token:  Some(SecretString::from("old-access")),
				refresh_token: SecretString::from("old-refresh"),
				expires_at_ms: Some(60_000),
				project:       None,
				audit:         None,
			})
			.expect("imported account");
		let engine = StoredOAuthRefreshEngine::new(
			catalog,
			store,
			accounts.clone(),
			http,
			Arc::new(ImmediateClock(SystemTime::UNIX_EPOCH)),
			Arc::new(OAuthCustomDispatcher::new()),
			Arc::new(
				RefreshCoordinator::new(name, RefreshPolicy::default()).expect("refresh coordinator"),
			),
		);
		(accounts, record.account, engine)
	}

	#[tokio::test]
	async fn builtin_refresh_disables_on_invalid_grant_and_emits_once() {
		let (accounts, account, engine) =
			renewable_refresh_fixture("refresh-rule-builtin-invalid-grant", Arc::new(RevokedGrant));
		let observer = Arc::new(RefreshHookAnswer::new(false, ProviderHookError::Failed));
		engine.bind_provider_hooks(ProviderResponseHooks::new(observer.clone()));
		engine
			.refresh(account.clone())
			.await
			.expect_err("a revoked grant does not renew");
		assert!(!accounts.account(&account).expect("account").enabled);
		assert_eq!(observer.causes(), vec!["invalid_grant".to_owned()]);
	}

	#[tokio::test]
	async fn child_refresh_failure_names_the_child_that_caused_it() {
		let (_accounts, account, engine) =
			renewable_refresh_fixture("refresh-child-attribution", Arc::new(RevokedGrant));
		let observer = Arc::new(RefreshHookAnswer::new(false, ProviderHookError::Failed));
		engine.bind_provider_hooks(ProviderResponseHooks::new(observer.clone()));
		let _ = crate::auth::manager::with_child_session(
			Str::new("child-a"),
			engine.refresh(account.clone()),
		)
		.await;
		assert_eq!(observer.child_sessions(), vec![Some("child-a".to_owned())]);
	}

	#[tokio::test]
	async fn refresh_outside_a_child_names_no_child() {
		let (_accounts, account, engine) =
			renewable_refresh_fixture("refresh-owner-attribution", Arc::new(RevokedGrant));
		let observer = Arc::new(RefreshHookAnswer::new(false, ProviderHookError::Failed));
		engine.bind_provider_hooks(ProviderResponseHooks::new(observer.clone()));
		let _ = engine.refresh(account.clone()).await;
		assert_eq!(observer.child_sessions(), vec![None]);
	}

	#[tokio::test]
	async fn every_child_sharing_one_refresh_is_named() {
		let (_accounts, account, engine) =
			renewable_refresh_fixture("refresh-shared-attribution", Arc::new(RevokedGrant));
		let observer = Arc::new(RefreshHookAnswer::new(false, ProviderHookError::Failed));
		engine.bind_provider_hooks(ProviderResponseHooks::new(observer.clone()));
		let (first, second) = tokio::join!(
			crate::auth::manager::with_child_session(
				Str::new("child-a"),
				engine.refresh(account.clone()),
			),
			crate::auth::manager::with_child_session(
				Str::new("child-b"),
				engine.refresh(account.clone()),
			),
		);
		first.expect_err("the shared refresh fails");
		second.expect_err("the shared refresh fails");
		let mut named = observer.child_sessions();
		named.sort();
		assert_eq!(named, vec![Some("child-a".to_owned()), Some("child-b".to_owned())]);
	}

	/// A control handle over a fresh store holding two renewable accounts, with
	/// `observer` bound as the manager's provider hooks.
	fn control_with_observer(
		name: &'static str,
		observer: &Arc<RefreshHookAnswer>,
	) -> (super::AuthControlHandle, AccountId, AccountId) {
		let suffix = SystemTime::now()
			.duration_since(UNIX_EPOCH)
			.unwrap()
			.as_nanos();
		let store_path =
			env::temp_dir().join(format!("omp-{name}-{}-{suffix}.sqlite", std::process::id()));
		let store = Arc::new(
			CredentialStore::open_with(
				&store_path,
				Arc::new(HeadlessKeySource::new(KeyId::new(name), [13; 32])),
				crate::auth::StoreOptions::default(),
			)
			.expect("credential store"),
		);
		let control = super::AuthControlHandle::offline(
			Arc::new(Catalog::embedded().clone()),
			store,
			AccountPool::new(),
		)
		.expect("control");
		control
			.manager
			.bind_provider_hooks(ProviderResponseHooks::new(observer.clone()));
		let import = |label: &str| {
			let (_, record) = control
				.import_oauth(super::OAuthControlImport {
					provider:      ProviderId::from("kimi-code"),
					principal:     PrincipalId::from(format!("kimi-user-{label}").as_str()),
					identity:      Some(Str::from(format!("account:{name}:{label}").as_str())),
					access_token:  Some(SecretString::from("old-access")),
					refresh_token: SecretString::from("old-refresh"),
					expires_at_ms: Some(60_000),
					project:       None,
					audit:         None,
				})
				.expect("imported account");
			record.account
		};
		let first = import("a");
		let second = import("b");
		(control, first, second)
	}

	#[tokio::test]
	async fn set_enabled_inside_a_child_scope_names_that_child() {
		let observer = Arc::new(RefreshHookAnswer::new(false, ProviderHookError::Failed));
		let (control, account, _) = control_with_observer("set-enabled-child", &observer);
		let record = crate::auth::manager::with_child_session(Str::new("child-a"), async {
			control.set_enabled(&account, false, Some("operator"))
		})
		.await
		.expect("the account is disabled");
		assert!(!record.enabled);
		assert_eq!(observer.child_sessions(), vec![Some("child-a".to_owned())]);
		assert_eq!(observer.causes(), vec!["operator".to_owned()]);

		// Enabling emits no `credential_disabled`, whichever child does it.
		crate::auth::manager::with_child_session(Str::new("child-b"), async {
			control.set_enabled(&account, true, None)
		})
		.await
		.expect("the account is enabled again");
		assert_eq!(observer.child_sessions(), vec![Some("child-a".to_owned())]);
	}

	#[tokio::test]
	async fn set_enabled_outside_a_child_scope_names_no_child() {
		let observer = Arc::new(RefreshHookAnswer::new(false, ProviderHookError::Failed));
		let (control, account, _) = control_with_observer("set-enabled-owner", &observer);
		control
			.set_enabled(&account, false, None)
			.expect("the account is disabled");
		assert_eq!(observer.child_sessions(), vec![None]);
		assert_eq!(observer.causes(), vec!["disabled".to_owned()]);
	}

	#[tokio::test]
	async fn concurrent_children_disabling_accounts_are_each_named() {
		let observer = Arc::new(RefreshHookAnswer::new(false, ProviderHookError::Failed));
		let (control, first, second) = control_with_observer("set-enabled-siblings", &observer);
		let (a, b) = tokio::join!(
			crate::auth::manager::with_child_session(Str::new("child-a"), async {
				control.set_enabled(&first, false, None)
			}),
			crate::auth::manager::with_child_session(Str::new("child-b"), async {
				control.set_enabled(&second, false, None)
			}),
		);
		a.expect("the first account is disabled");
		b.expect("the second account is disabled");
		let mut named = observer.child_sessions();
		named.sort();
		assert_eq!(named, vec![Some("child-a".to_owned()), Some("child-b".to_owned())]);
	}

	#[tokio::test]
	async fn builtin_refresh_keeps_the_account_enabled_on_transport_failure() {
		let (accounts, account, engine) =
			renewable_refresh_fixture("refresh-rule-builtin-transport", Arc::new(Unreachable));
		let observer = Arc::new(RefreshHookAnswer::new(false, ProviderHookError::Failed));
		engine.bind_provider_hooks(ProviderResponseHooks::new(observer.clone()));
		engine
			.refresh(account.clone())
			.await
			.expect_err("the refresh fails");
		assert!(accounts.account(&account).expect("account").enabled);
		assert!(observer.causes().is_empty());
	}

	#[tokio::test]
	async fn extension_refresh_disables_on_a_terminal_invalid_grant() {
		let (accounts, account, engine) =
			renewable_refresh_fixture("refresh-rule-extension-terminal", Arc::new(Unreachable));
		let observer = Arc::new(RefreshHookAnswer::new(
			true,
			ProviderHookError::TerminalRefresh(TerminalRefreshCode::InvalidGrant),
		));
		engine.bind_provider_hooks(ProviderResponseHooks::new(observer.clone()));
		engine
			.refresh(account.clone())
			.await
			.expect_err("the extension refresh fails");
		assert!(!accounts.account(&account).expect("account").enabled);
		assert_eq!(observer.causes(), vec!["invalid_grant".to_owned()]);
	}

	#[tokio::test]
	async fn extension_refresh_without_a_terminal_code_keeps_the_account_enabled() {
		let (accounts, account, engine) =
			renewable_refresh_fixture("refresh-rule-extension-no-code", Arc::new(Unreachable));
		let observer = Arc::new(RefreshHookAnswer::new(true, ProviderHookError::Failed));
		engine.bind_provider_hooks(ProviderResponseHooks::new(observer.clone()));
		engine
			.refresh(account.clone())
			.await
			.expect_err("the extension refresh fails");
		assert!(accounts.account(&account).expect("account").enabled);
		assert!(observer.causes().is_empty());
	}

	#[tokio::test]
	async fn an_extension_refresh_sent_once_is_not_sent_again() {
		/// The extension path never reaches the token endpoint.
		struct NoEndpoint;

		impl OAuthHttpClient for NoEndpoint {
			fn execute(
				&self,
				_request: OAuthHttpRequest,
			) -> BoxFuture<'_, Result<OAuthHttpResponse, OAuthTransportError>> {
				async { Err(OAuthTransportError) }.boxed()
			}
		}

		let (accounts, account, engine) = renewable_refresh_fixture_with(
			"refresh-marker-extension",
			Arc::new(NoEndpoint),
			crate::auth::StoreOptions { refresh_send_marker: true },
		);
		let observer = Arc::new(RefreshHookAnswer::new(true, ProviderHookError::Failed));
		engine.bind_provider_hooks(ProviderResponseHooks::new(observer.clone()));
		let first = engine
			.refresh(account.clone())
			.await
			.expect_err("the first refresh fails");
		assert_ne!(first.code.as_deref(), Some("refresh_outcome_unknown"));
		let second = engine
			.refresh(account.clone())
			.await
			.expect_err("the second refresh is refused");
		assert_eq!(second.code.as_deref(), Some("refresh_outcome_unknown"));
		// The hook ran once: its grant for the stored generation was already sent.
		assert_eq!(observer.calls(), 1);
		assert!(accounts.account(&account).expect("account").enabled);
		assert!(observer.causes().is_empty());
	}

	/// Stands in for an extension whose `provider_refresh` reads the account's
	/// marker at the instant it is called, then fails.
	struct MarkerProbeHook {
		store:    Arc<CredentialStore>,
		account:  AccountId,
		observed: Mutex<Vec<bool>>,
	}

	impl ProviderHookObserver for MarkerProbeHook {
		fn provider_refresh_subscribed(&self, _provider: &ProviderId<str>) -> bool {
			true
		}

		fn provider_refresh<'a>(
			&'a self,
			_request: ProviderRefreshHookRequest,
		) -> std::pin::Pin<
			Box<dyn Future<Output = Result<ProviderHookCredential, ProviderHookError>> + Send + 'a>,
		> {
			let blocked = self
				.store
				.refresh_blocked(&self.account)
				.expect("marker read");
			self.observed.lock().push(blocked);
			Box::pin(async { Err(ProviderHookError::Failed) })
		}
	}

	impl ProviderResponseObserver for MarkerProbeHook {
		fn subscribed(&self) -> bool {
			true
		}

		fn observe(&self, _observation: ProviderResponseObservation) {}
	}

	/// The extension path commits `dispatching` before it hands the grant to the
	/// hook, because a hook is never provably unsent (ADR 0078 S4). The hook
	/// reads the marker from inside its own call.
	#[tokio::test]
	async fn extension_hook_path_writes_marker_before_calling_hook() {
		let (_accounts, account, engine) = renewable_refresh_fixture_with(
			"refresh-marker-hook-order",
			Arc::new(Unreachable),
			crate::auth::StoreOptions { refresh_send_marker: true },
		);
		let probe = Arc::new(MarkerProbeHook {
			store:    Arc::clone(&engine.store),
			account:  account.clone(),
			observed: Mutex::new(Vec::new()),
		});
		engine.bind_provider_hooks(ProviderResponseHooks::new(probe.clone()));
		assert!(
			!engine.store.refresh_blocked(&account).expect("marker read"),
			"no marker before the refresh"
		);
		engine
			.refresh(account.clone())
			.await
			.expect_err("the hook fails the refresh");
		assert_eq!(
			*probe.observed.lock(),
			[true],
			"the hook ran once and found `dispatching` already committed"
		);
		assert!(
			engine.store.refresh_blocked(&account).expect("marker read"),
			"a failed hook never proves the grant unsent, so the marker stays"
		);
	}

	/// The unknown-outcome failure names the login that replaces the stored
	/// grant, for the provider whose refresh it is, and keeps its own code (ADR
	/// 0078 S4, Decision 3). It used to surface as the generic unavailable
	/// error.
	#[test]
	fn unknown_refresh_outcome_names_the_login_for_its_provider() {
		let error =
			credential_error(&ProviderId::from("kimi-code"), CredentialError::RefreshOutcomeUnknown);
		assert_eq!(error.code.as_deref(), Some("refresh_outcome_unknown"));
		let text = error.to_string();
		assert!(text.contains("omp auth login kimi-code"), "{text}");
	}

	#[tokio::test]
	async fn refresh_failure_disable_rule_is_identical_on_both_paths() {
		/// The token endpoint the built-in branch refreshes against.
		enum Endpoint {
			Rejects(&'static str),
			Down,
		}

		impl OAuthHttpClient for Endpoint {
			fn execute(
				&self,
				_request: OAuthHttpRequest,
			) -> BoxFuture<'_, Result<OAuthHttpResponse, OAuthTransportError>> {
				async move {
					match self {
						Self::Rejects(code) => Ok(OAuthHttpResponse {
							status:  400,
							headers: HeaderMap::new(),
							body:    SecretString::from(format!(r#"{{"error":"{code}"}}"#)),
						}),
						Self::Down => Err(OAuthTransportError),
					}
				}
				.boxed()
			}
		}

		/// Fails one fresh account's refresh and returns whether it is still
		/// enabled and the causes of the `credential_disabled` facts emitted. An
		/// `extension` answer routes the refresh through `provider_refresh`.
		async fn refresh_failing(
			name: &'static str,
			endpoint: Endpoint,
			extension: Option<ProviderHookError>,
		) -> (bool, Vec<String>) {
			let (accounts, account, engine) = renewable_refresh_fixture(name, Arc::new(endpoint));
			let observer = Arc::new(match extension {
				Some(answer) => RefreshHookAnswer::new(true, answer),
				None => RefreshHookAnswer::new(false, ProviderHookError::Failed),
			});
			engine.bind_provider_hooks(ProviderResponseHooks::new(observer.clone()));
			engine
				.refresh(account.clone())
				.await
				.expect_err("the refresh fails");
			(accounts.account(&account).expect("account").enabled, observer.causes())
		}

		let cases = [
			(
				"terminal invalid_grant",
				["refresh-parity-terminal-builtin", "refresh-parity-terminal-extension"],
				Endpoint::Rejects("invalid_grant"),
				ProviderHookError::TerminalRefresh(TerminalRefreshCode::InvalidGrant),
				(false, &["invalid_grant"][..]),
			),
			(
				"non-terminal rejection",
				["refresh-parity-rejected-builtin", "refresh-parity-rejected-extension"],
				Endpoint::Rejects("invalid_client"),
				ProviderHookError::Failed,
				(true, &[][..]),
			),
			(
				"transport failure",
				["refresh-parity-transport-builtin", "refresh-parity-transport-extension"],
				Endpoint::Down,
				ProviderHookError::Unavailable,
				(true, &[][..]),
			),
		];
		for (label, [builtin_name, extension_name], endpoint, answer, (enabled, causes)) in cases {
			let builtin = refresh_failing(builtin_name, endpoint, None).await;
			let extension = refresh_failing(extension_name, Endpoint::Down, Some(answer)).await;
			assert_eq!(builtin, extension, "{label}: the two paths end differently");
			let expected = (enabled, causes.iter().map(|cause| (*cause).to_owned()).collect());
			assert_eq!(builtin, expected, "{label}: the shared rule");
		}
	}

	/// A process environment with no credential variable set.
	struct NoEnvironment;

	impl crate::auth::CredentialEnvironment for NoEnvironment {
		fn read(&self, _: &str) -> Result<Option<SecretString>, CredentialError> {
			Ok(None)
		}
	}

	#[test]
	fn unavailable_credential_key_has_distinct_error_kind() {
		let error = auth_store_error(StoreError::Key(KeyError::Unavailable));
		assert_eq!(error.kind, ErrorKind::CredentialStorageUnavailable);
	}

	struct ExpiringThenFresh {
		calls: AtomicUsize,
	}

	impl CredentialSource for ExpiringThenFresh {
		fn lease(
			&self,
			need: CredentialNeed,
		) -> CredentialFuture<'_, Result<CredentialLease, CredentialError>> {
			let call = self.calls.fetch_add(1, Ordering::SeqCst);
			if call == 0 {
				return credential_ready(Err(CredentialError::Expired));
			}
			credential_ready(Ok(CredentialLease::bearer(
				LeaseMeta {
					account:    need.account.expect("account"),
					principal:  need.principal.expect("principal"),
					generation: 2,
					expires_at: need.valid_after.checked_add(Duration::from_secs(3600)),
				},
				SecretString::from("refreshed"),
			)))
		}

		fn reject<'a>(
			&'a self,
			_: &'a CredentialLease,
			_: AuthRejection,
		) -> CredentialFuture<'a, Result<(), CredentialError>> {
			credential_ready(Ok(()))
		}
	}

	struct SuccessfulRefresh {
		calls: AtomicUsize,
	}

	impl AuthRefreshEngine for SuccessfulRefresh {
		fn refresh(&self, account: AccountId) -> BoxFuture<'_, Result<AccountSummary, Error>> {
			self.calls.fetch_add(1, Ordering::SeqCst);
			async move {
				Ok(AccountSummary {
					account,
					provider: ProviderId::from("provider"),
					principal: Some(PrincipalId::from("principal")),
					label: None,
					state: AccountState::Active,
				})
			}
			.boxed()
		}
	}

	#[tokio::test]
	async fn forced_refresh_runs_before_leasing_and_never_reuses_rejected_generation() {
		let stored = Arc::new(ExpiringThenFresh { calls: AtomicUsize::new(1) });
		let refresh = Arc::new(SuccessfulRefresh { calls: AtomicUsize::new(0) });
		let source =
			RefreshingCredentialSource::with_skew(stored.clone(), refresh.clone(), Duration::ZERO);
		let lease = source
			.refresh_lease(CredentialNeed {
				spec:        omp_catalog::AuthSpecId::new("oauth"),
				account:     Some(AccountId::from("account")),
				principal:   Some(PrincipalId::from("principal")),
				valid_after: SystemTime::now(),
				credential:  Default::default(),
			})
			.await
			.expect("forced refreshed lease");
		assert_eq!(lease.meta().generation, 2);
		assert_eq!(stored.calls.load(Ordering::SeqCst), 2);
		assert_eq!(refresh.calls.load(Ordering::SeqCst), 1);
	}

	#[tokio::test]
	async fn routine_acquisition_refreshes_and_replays_expired_oauth_once() {
		let stored = Arc::new(ExpiringThenFresh { calls: AtomicUsize::new(0) });
		let refresh = Arc::new(SuccessfulRefresh { calls: AtomicUsize::new(0) });
		let source =
			RefreshingCredentialSource::with_skew(stored.clone(), refresh.clone(), Duration::ZERO);
		let lease = source
			.lease(CredentialNeed {
				spec:        omp_catalog::AuthSpecId::new("oauth"),
				account:     Some(AccountId::from("account")),
				principal:   Some(PrincipalId::from("principal")),
				valid_after: SystemTime::now(),
				credential:  Default::default(),
			})
			.await
			.expect("refreshed lease");
		assert_eq!(lease.meta().generation, 2);
		assert_eq!(stored.calls.load(Ordering::SeqCst), 2);
		assert_eq!(refresh.calls.load(Ordering::SeqCst), 1);
	}

	struct ImmediateClock(SystemTime);

	impl OAuthClock for ImmediateClock {
		fn now(&self) -> SystemTime {
			self.0
		}

		fn sleep(&self, _duration: Duration) -> BoxFuture<'_, ()> {
			async {}.boxed()
		}
	}

	#[test]
	fn embedded_copilot_bearer_then_device_prefers_interactive_login() {
		let catalog = Catalog::embedded();
		let provider = catalog
			.provider(ProviderId::from_ref("github-copilot"))
			.expect("GitHub Copilot provider");
		let spec_for = |method| {
			provider
				.auth
				.iter()
				.find(|id| {
					catalog.auth_spec(id).is_some_and(|spec| {
						auth_method(catalog, spec).is_ok_and(|actual| actual == method)
					})
				})
				.cloned()
				.expect("Copilot auth method")
		};
		let bearer = spec_for(AuthMethod::ApiKey);
		let device = spec_for(AuthMethod::OAuthDevice);
		let auth = [bearer.clone(), device.clone()];

		let default = select_auth_spec(catalog, &auth, None)
			.expect("valid Copilot auth specs")
			.expect("default Copilot auth spec");
		assert_eq!(default, (device, AuthMethod::OAuthDevice));

		let api_key = select_auth_spec(catalog, &auth, Some(AuthMethod::ApiKey))
			.expect("valid Copilot auth specs")
			.expect("Copilot bearer auth spec");
		assert_eq!(api_key, (bearer, AuthMethod::ApiKey));
	}

	#[test]
	fn plain_bearer_auth_is_an_api_key_login_method() {
		let catalog = Catalog::embedded();
		let provider = catalog
			.provider(ProviderId::from_ref("alibaba-token-plan"))
			.expect("Alibaba Token Plan provider");
		let spec = catalog
			.auth_spec(provider.auth.first().expect("Alibaba auth spec id"))
			.expect("Alibaba auth spec");
		assert_eq!(spec.kind, AuthSpecKind::Bearer);
		assert_eq!(auth_method(catalog, spec).expect("login method"), AuthMethod::ApiKey);
	}

	#[test]
	fn alibaba_scoped_api_key_engine_precedes_generic_engine() {
		let catalog = Arc::new(Catalog::embedded().clone());
		let provider = ProviderId::from("alibaba-token-plan");
		let suffix = SystemTime::now()
			.duration_since(UNIX_EPOCH)
			.expect("current timestamp")
			.as_nanos();
		let path = env::temp_dir()
			.join(format!("omp-alibaba-dispatch-{}-{suffix}.sqlite", std::process::id()));
		let store = Arc::new(
			CredentialStore::open(
				&path,
				Arc::new(HeadlessKeySource::new(KeyId::new("alibaba-dispatch"), [8; 32])),
			)
			.expect("credential store"),
		);
		let http: Arc<dyn OAuthHttpClient> = Arc::new(FixtureHttp {
			responses: Mutex::new(VecDeque::new()),
			requests:  Mutex::new(Vec::new()),
		});
		let scoped: Arc<dyn AuthLoginEngine> = Arc::new(AlibabaTokenPlanLoginEngine::new(
			Arc::clone(&catalog),
			Arc::clone(&store),
			AccountPool::new(),
			http,
		));
		let generic: Arc<dyn AuthLoginEngine> = Arc::new(
			SecretLoginEngine::new(
				AuthMethod::ApiKey,
				"generic".into(),
				catalog,
				store,
				AccountPool::new(),
			)
			.expect("generic API-key engine"),
		);
		let engines = vec![Arc::clone(&scoped), generic];
		let selected = select_login_engine(&engines, &provider).expect("supporting engine");
		assert!(Arc::ptr_eq(selected, &scoped));
		drop(engines);
		drop(scoped);
		let _ = fs::remove_file(path);
	}

	#[test]
	fn alibaba_coding_plan_scoped_api_key_engine_precedes_generic_engine() {
		let catalog = Arc::new(Catalog::embedded().clone());
		let provider = ProviderId::from("alibaba-coding-plan");
		let suffix = SystemTime::now()
			.duration_since(UNIX_EPOCH)
			.expect("current timestamp")
			.as_nanos();
		let path = env::temp_dir()
			.join(format!("omp-alibaba-coding-dispatch-{}-{suffix}.sqlite", std::process::id()));
		let store = Arc::new(
			CredentialStore::open(
				&path,
				Arc::new(HeadlessKeySource::new(KeyId::new("alibaba-coding-dispatch"), [8; 32])),
			)
			.expect("credential store"),
		);
		let http: Arc<dyn OAuthHttpClient> = Arc::new(FixtureHttp {
			responses: Mutex::new(VecDeque::new()),
			requests:  Mutex::new(Vec::new()),
		});
		let scoped: Arc<dyn AuthLoginEngine> = Arc::new(AlibabaCodingPlanLoginEngine::new(
			Arc::clone(&catalog),
			Arc::clone(&store),
			AccountPool::new(),
			http,
		));
		let generic: Arc<dyn AuthLoginEngine> = Arc::new(
			SecretLoginEngine::new(
				AuthMethod::ApiKey,
				"api-key".into(),
				catalog,
				store,
				AccountPool::new(),
			)
			.expect("generic API-key engine"),
		);
		let engines = vec![Arc::clone(&scoped), generic];
		let selected = select_login_engine(&engines, &provider).expect("supporting engine");
		assert!(Arc::ptr_eq(selected, &scoped));
		drop(engines);
		drop(scoped);
		let _ = fs::remove_file(path);
	}

	struct FixtureHttp {
		responses: Mutex<VecDeque<OAuthHttpResponse>>,
		requests:  Mutex<Vec<(String, String)>>,
	}

	impl OAuthHttpClient for FixtureHttp {
		fn execute(
			&self,
			request: OAuthHttpRequest,
		) -> BoxFuture<'_, Result<OAuthHttpResponse, OAuthTransportError>> {
			let (_, url, _, body) = request.into_parts();
			self.requests.lock().push((
				url.to_string(),
				body.map_or_else(String::new, |body| body.expose_secret().to_owned()),
			));
			let response = self.responses.lock().pop_front().expect("fixture response");
			async move { Ok(response) }.boxed()
		}
	}

	#[tokio::test]
	async fn embedded_kimi_login_starts_and_resolves_its_principal() {
		let catalog = Arc::new(Catalog::embedded().clone());
		let provider = ProviderId::from("kimi-code");
		let auth = catalog
			.provider(&provider)
			.and_then(|provider| provider.auth.first())
			.cloned()
			.expect("Kimi OAuth auth spec");
		let suffix = SystemTime::now()
			.duration_since(UNIX_EPOCH)
			.unwrap()
			.as_nanos();
		let store_path =
			env::temp_dir().join(format!("omp-kimi-login-{}-{suffix}.sqlite", std::process::id()));
		let store = Arc::new(
			CredentialStore::open(
				&store_path,
				Arc::new(HeadlessKeySource::new(KeyId::new("kimi-login-test"), [9; 32])),
			)
			.unwrap(),
		);
		let http = Arc::new(FixtureHttp {
			responses: Mutex::new(VecDeque::from([
				OAuthHttpResponse {
					status:  200,
					headers: HeaderMap::new(),
					body:    SecretString::from(
						r#"{"device_code":"device","user_code":"ABCD-EFGH","verification_uri":"https://www.kimi.com/code/authorize_device","verification_uri_complete":"https://www.kimi.com/code/authorize_device?user_code=ABCD-EFGH","expires_in":1800,"interval":5}"#
							.to_owned(),
					),
				},
				OAuthHttpResponse {
					status:  200,
					headers: HeaderMap::new(),
					body:    SecretString::from(
						r#"{"access_token":"header.eyJ1c2VyX2lkIjoia2ltaS11c2VyLTQyIiwic3ViIjoiZmFsbGJhY2sifQ.signature","refresh_token":"refresh","token_type":"Bearer","expires_in":3600}"#
							.to_owned(),
					),
				},
				OAuthHttpResponse {
					status:  200,
					headers: HeaderMap::new(),
					body:    SecretString::from(
						r#"{"access_token":"header.eyJ1c2VyX2lkIjoia2ltaS11c2VyLTQyIiwic3ViIjoiZmFsbGJhY2sifQ.signature","refresh_token":"refresh-2","token_type":"Bearer","expires_in":3600}"#
							.to_owned(),
					),
				},
			])),
			requests:  Mutex::new(Vec::new()),
		});
		let accounts = AccountPool::new();
		let custom = Arc::new(OAuthCustomDispatcher::new());
		let clock = Arc::new(ImmediateClock(SystemTime::UNIX_EPOCH));
		let imported_account = AccountId::from("kimi-code:account:legacy-kimi-user");
		let control = super::AuthControlHandle::offline(
			Arc::clone(&catalog),
			Arc::clone(&store),
			accounts.clone(),
		)
		.expect("control");
		let (imported, _) = control
			.import_oauth(super::OAuthControlImport {
				provider:      provider.clone(),
				principal:     PrincipalId::from("kimi-user-42"),
				identity:      Some(Str::new_static("account:legacy-kimi-user")),
				access_token:  Some(SecretString::from("old-access")),
				refresh_token: SecretString::from("old-refresh"),
				expires_at_ms: Some(60_000),
				project:       None,
				audit:         None,
			})
			.expect("imported account");
		let engine = OAuthLoginEngine::new(
			AuthMethod::OAuthDevice,
			Arc::clone(&catalog),
			Arc::clone(&store),
			accounts.clone(),
			Arc::clone(&http),
			Arc::clone(&clock),
			Arc::clone(&custom),
		)
		.unwrap();
		let session = engine
			.begin(LoginRequest { provider, method: None }, auth)
			.await
			.unwrap();
		let mut saw_code = false;
		let completed = loop {
			let event = time::timeout(Duration::from_secs(1), session.events.recv_async())
				.await
				.expect("Kimi login event")
				.expect("Kimi login event channel")
				.expect("successful Kimi login event");
			match event {
				AuthEvent::ShowDeviceCode { code, verification_url } => {
					assert_eq!(code.expose_secret(), "ABCD-EFGH");
					assert_eq!(verification_url, "https://www.kimi.com/code/authorize_device");
					saw_code = true;
				},
				AuthEvent::Complete(account) => {
					assert_eq!(account.account, imported_account);
					assert_eq!(
						account
							.principal
							.as_ref()
							.map(|principal| principal.as_str()),
						Some("kimi-user-42")
					);
					break account;
				},
				AuthEvent::OpenUrl { .. } | AuthEvent::Waiting => {},
				AuthEvent::Prompt(_) => panic!("Kimi device flow must not request private input"),
			}
		};
		assert_eq!(
			accounts.accounts().len(),
			1,
			"native login does not duplicate the imported principal"
		);
		assert_eq!(completed.account, imported_account);
		assert!(
			store
				.metadata(&completed.account)
				.unwrap()
				.unwrap()
				.generation
				> imported.generation
		);
		let refreshed = StoredOAuthRefreshEngine::new(
			catalog,
			store,
			accounts,
			http.clone(),
			clock,
			custom,
			Arc::new(
				RefreshCoordinator::new("kimi-refresh-test", RefreshPolicy::default())
					.expect("refresh coordinator"),
			),
		)
		.refresh(completed.account.clone())
		.await
		.expect("Kimi refresh");
		assert_eq!(refreshed.account, completed.account);
		assert_eq!(refreshed.principal, completed.principal);
		assert!(saw_code);
		let requests = http.requests.lock();
		assert_eq!(requests.len(), 3);
		assert_eq!(requests[0].0, "https://auth.kimi.com/api/oauth/device_authorization");
		assert!(
			requests[0]
				.1
				.contains("client_id=17e5f671-d194-4dfb-9706-5516cb48c098")
		);
		assert!(!requests[0].1.contains("scope="));
		assert!(
			requests[1]
				.1
				.contains("grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Adevice_code")
		);
		assert!(requests[1].1.contains("device_code=device"));
		assert!(requests[2].1.contains("grant_type=refresh_token"));
		assert!(requests[2].1.contains("refresh_token=refresh"));
		drop(requests);
		drop(session);
		drop(engine);
		let _ = fs::remove_file(store_path);
	}

	#[tokio::test]
	async fn embedded_opencode_go_login_prompt_names_the_selected_provider() {
		let catalog = Arc::new(Catalog::embedded().clone());
		let provider = ProviderId::from("opencode-go");
		// opencode-go and opencode-zen share one console (opencode.ai/auth), so
		// the paste prompt must name the selected provider: choose the custom
		// api-key-paste OAuth spec, not the plain bearer spec.
		let auth = catalog
			.provider(&provider)
			.expect("OpenCode Go provider")
			.auth
			.iter()
			.find(|id| {
				catalog.auth_spec(id).is_some_and(|spec| {
					auth_method(&catalog, spec).is_ok_and(|method| method == AuthMethod::OAuthPkce)
				})
			})
			.cloned()
			.expect("OpenCode Go paste auth spec");
		let suffix = SystemTime::now()
			.duration_since(UNIX_EPOCH)
			.unwrap()
			.as_nanos();
		let store_path =
			env::temp_dir().join(format!("omp-opencode-login-{}-{suffix}.sqlite", std::process::id()));
		let store = Arc::new(
			CredentialStore::open(
				&store_path,
				Arc::new(HeadlessKeySource::new(KeyId::new("opencode-login-test"), [7; 32])),
			)
			.unwrap(),
		);
		let http = Arc::new(FixtureHttp {
			responses: Mutex::new(VecDeque::new()),
			requests:  Mutex::new(Vec::new()),
		});
		let clock = Arc::new(ImmediateClock(SystemTime::UNIX_EPOCH));
		let custom = Arc::new(
			OAuthCustomDispatcher::builtin(http.clone(), clock.clone())
				.expect("builtin custom dispatcher"),
		);
		let engine = OAuthLoginEngine::new(
			AuthMethod::OAuthPkce,
			catalog,
			store,
			AccountPool::new(),
			http,
			clock,
			custom,
		)
		.unwrap();
		let session = engine
			.begin(LoginRequest { provider, method: None }, auth)
			.await
			.unwrap();
		let mut saw_prompt = false;
		loop {
			let event = time::timeout(Duration::from_secs(1), session.events.recv_async())
				.await
				.expect("OpenCode login event")
				.expect("OpenCode login event channel")
				.expect("successful OpenCode login event");
			match event {
				AuthEvent::OpenUrl { url, launch } => {
					assert_eq!(url, "https://opencode.ai/auth");
					assert_eq!(launch, None);
				},
				AuthEvent::Prompt(prompt) => {
					assert_eq!(prompt.message, "Paste your Opencode Go API key");
					saw_prompt = true;
					session
						.responses
						.send_async(AnswerAuthResponse {
							session: session.id.clone(),
							input:   AuthInput::ApiKey(SecretString::from("sk-opencode".to_owned())),
						})
						.await
						.expect("API key response");
				},
				AuthEvent::Complete(account) => {
					assert_eq!(account.account.as_str(), "opencode-go:opencode");
					break;
				},
				AuthEvent::Waiting | AuthEvent::ShowDeviceCode { .. } => {},
			}
		}
		assert!(saw_prompt);
		drop(session);
		drop(engine);
		let _ = fs::remove_file(store_path);
	}

	#[tokio::test]
	async fn logout_removes_encrypted_material_and_durable_pool_ownership() {
		let directory = tempfile::tempdir().unwrap();
		let database = directory.path().join("credentials.db");
		let (_, store, pool, control) = kind_control(&database);
		let removed =
			write_earlier_row(&store, &pool, "anthropic", "removed", "api-key", b"secret", None);
		let kept = write_earlier_row(&store, &pool, "anthropic", "kept", "api-key", b"sibling", None);
		control.delete(removed.account_id.clone()).await.unwrap();
		assert!(store.metadata(&removed.account_id).unwrap().is_none());
		assert!(pool.account(&removed.account_id).is_none());
		let (_, reopened, reloaded, _) = kind_control(&database);
		assert!(reopened.metadata(&removed.account_id).unwrap().is_none());
		assert!(reloaded.account(&removed.account_id).is_none());
		assert!(reloaded.account(&kept.account_id).is_some());
	}
}

/// Name of the Snowflake provider, whose grants are bound to one account.
const SNOWFLAKE_PROVIDER_ID: &str = "snowflake";

/// Disables every other Snowflake account whose stored grant predates account
/// binding (ADR 0059 S5). Such a grant is refused on every use, so leaving it
/// selectable only sends requests into that refusal. The record and its history
/// are kept; selection skips it. Other providers and bound accounts are
/// untouched.
fn retire_pre_binding_snowflake_accounts(
	accounts: &AccountPool,
	store: &CredentialStore,
	keep: &AccountId<str>,
) -> bool {
	accounts
		.accounts()
		.into_iter()
		.filter(|record| {
			record.provider.as_str() == SNOWFLAKE_PROVIDER_ID
				&& record.account.as_str() != keep.as_str()
				&& super::oauth::stored_grant_is_unbound(store, &record.account)
		})
		.all(|record| accounts.set_enabled(&record.account, false).is_ok())
}

#[cfg(test)]
mod snowflake_sign_in_tests {
	use super::*;

	#[test]
	fn snowflake_sign_in_retires_only_pre_binding_snowflake_accounts() {
		let directory = tempfile::tempdir().expect("temporary directory");
		let keys = std::sync::Arc::new(crate::auth::HeadlessKeySource::new(
			crate::auth::KeyId::new("retire-test-key"),
			[0x2d; 32],
		));
		let store = CredentialStore::open(directory.path().join("credentials.sqlite"), keys)
			.expect("credential store");
		let accounts = AccountPool::new();
		let origin =
			|host: &str| crate::auth::AccountBinding::Origin(format!("https://{host}").into());
		let rows = [
			("snowflake:snowflake", "snowflake", crate::auth::AccountBinding::Unbound),
			(
				"snowflake:myorg-myaccount",
				"snowflake",
				origin("myorg-myaccount.snowflakecomputing.com"),
			),
			("snowflake:otherorg", "snowflake", origin("otherorg.snowflakecomputing.com")),
			("kimi-code:kept", "kimi-code", crate::auth::AccountBinding::Unbound),
		];
		for (account, provider, binding) in rows.iter().cloned() {
			crate::auth::oauth::persist_test_grant(
				&store,
				&AccountId::from(account),
				&PrincipalId::from(account),
				"marker",
				binding,
			);
			accounts
				.upsert(AccountRecord {
					account:               AccountId::from(account),
					principal:             PrincipalId::from(account),
					provider:              ProviderId::from(provider),
					routes:                std::collections::BTreeSet::new(),
					enabled:               true,
					credential_generation: 1,
					routing:               AccountRoutingContext::default(),
				})
				.expect("register account");
		}
		assert!(retire_pre_binding_snowflake_accounts(
			&accounts,
			&store,
			&AccountId::from("snowflake:myorg-myaccount"),
		));
		let enabled = |account: &str| {
			accounts
				.account(&AccountId::from(account))
				.map(|r| r.enabled)
		};
		assert_eq!(enabled("snowflake:snowflake"), Some(false), "the pre-binding grant is retired");
		assert!(
			accounts
				.account(&AccountId::from("snowflake:snowflake"))
				.is_some(),
			"history is kept"
		);
		assert_eq!(
			enabled("snowflake:myorg-myaccount"),
			Some(true),
			"the account signed in again stays"
		);
		assert_eq!(enabled("snowflake:otherorg"), Some(true), "another bound tenant stays usable");
		assert_eq!(enabled("kimi-code:kept"), Some(true), "other providers are untouched");
	}
}
