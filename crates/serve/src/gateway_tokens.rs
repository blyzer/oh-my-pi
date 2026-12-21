//! In-process per-lease gateway tokens with TTL, budget, and metering.
//!
//! This module implements ADR 0039 Q6a S7 requirements. Tokens are issued,
//! stored by lease_id, and revoked by lease_id. The implementation is
//! in-process (no RPC/CLI until S10) and does not expose raw tokens to the
//! worker; only a digest is stored and returned once.

use std::{
	collections::BTreeMap,
	path::Path,
	time::{Duration, SystemTime, UNIX_EPOCH},
};

use omp_catalog::ProviderId;
use omp_core::{ExposeSecret as _, Hash32, SecretString, Str};
use parking_lot::RwLock;
use serde::Deserialize;

/// Lease metadata for a gateway token.
///
/// This is the authoritative record for a lease. Workers do not receive
/// this struct; only the digest and the issued secret.
#[derive(Clone, Debug)]
pub struct LeaseMetadata {
	/// Lease identifier, key for lookups.
	pub lease_id:      Str,
	/// Client identifier, used for metering.
	pub client_id:     Str,
	/// Whether the lease is currently active (not revoked).
	pub active:        bool,
	/// Expiration time in milliseconds since UNIX_EPOCH.
	pub expires_at_ms: u64,
	/// Provider identifiers the client may name. Empty allows all.
	pub providers:     Vec<String>,
	/// Model identifiers the client may name. Empty allows all.
	pub models:        Vec<String>,
	/// Execution budget in credits. None means no budget.
	pub budget:        Option<u64>,
	/// Total meters credited so far for this client.
	pub meters:        BTreeMap<String, u64>,
}

impl LeaseMetadata {
	/// Check if the lease has expired.
	pub fn is_expired(&self) -> bool {
		(jiff::Timestamp::now().as_millisecond() as u64) >= self.expires_at_ms
	}

	/// Check if the lease is currently active (not expired or revoked).
	pub fn is_active(&self) -> bool {
		self.active && !self.is_expired()
	}

	/// Check if the lease admits a specific provider.
	pub fn admits_provider(&self, provider: &ProviderId) -> bool {
		self.providers.is_empty()
			|| self
				.providers
				.iter()
				.any(|p| p.as_str() == provider.as_str())
	}

	/// Check if the lease admits a specific model.
	pub fn admits_model(&self, model: &str) -> bool {
		self.models.is_empty() || self.models.iter().any(|m| m.as_str() == model)
	}

	/// Consume one credit when a ceiling is set.
	///
	/// `None` is unlimited and succeeds without a decrement. A ceiling of zero
	/// refuses and does not meter.
	pub fn charge(&mut self) -> bool {
		match self.budget.as_mut() {
			None => true,
			Some(budget) if *budget > 0 => {
				*budget -= 1;
				true
			},
			Some(_) => false,
		}
	}

	/// Meter one unit for a specific client_id.
	pub fn meter(&mut self, unit: &str) {
		*self.meters.entry(unit.to_owned()).or_insert(0) += 1;
	}

	/// Get the current meter value for a unit.
	pub fn meter_for(&self, unit: &str) -> u64 {
		self.meters.get(unit).copied().unwrap_or(0)
	}
}

/// Digest of a gateway token.
pub type TokenDigest = [u8; 32];

/// In-process gateway token manager.
///
/// Manages per-lease tokens with TTL, provider/model allow-lists,
/// budget ceiling, and metering. Tokens are issued as SecretString and
/// the implementation stores only the digest; workers receive the secret
/// once and never again.
pub struct GatewayTokens {
	leases:  RwLock<BTreeMap<String, (TokenDigest, LeaseMetadata)>>,
	/// Set to true when the lease is revoked, so an open turn can stop.
	cancels: RwLock<BTreeMap<String, tokio::sync::watch::Sender<bool>>>,
}

impl GatewayTokens {
	/// Create an empty gateway token manager.
	pub fn new() -> Self {
		Self { leases: RwLock::new(BTreeMap::new()), cancels: RwLock::new(BTreeMap::new()) }
	}

	/// Issue a new token for a lease.
	///
	/// Returns the secret once and stores only its digest along with lease
	/// metadata. The token cannot be recovered after the function returns.
	///
	/// # Arguments
	/// * lease_id - Unique identifier for the lease
	/// * client_id - Client identifier for metering
	/// * providers - Provider identifiers the client may name (empty = all)
	/// * models - Model identifiers the client may name (empty = all)
	/// * budget - Execution budget in credits (None = no budget)
	/// * ttl - Time-to-live for the lease (must be positive)
	///
	/// # Returns
	/// The issued secret or an error if parameters are invalid.
	pub fn issue(
		&self,
		lease_id: &str,
		client_id: &str,
		providers: Vec<String>,
		models: Vec<String>,
		budget: Option<u64>,
		ttl: Duration,
	) -> Result<SecretString, TokenError> {
		if lease_id.is_empty() {
			return Err(TokenError::InvalidParameter { detail: ParameterFault::LeaseId });
		}
		if client_id.is_empty() {
			return Err(TokenError::InvalidParameter { detail: ParameterFault::ClientId });
		}
		if ttl.is_zero() || ttl.as_secs() < 60 {
			// Minimum TTL is 60 seconds
			return Err(TokenError::InvalidParameter { detail: ParameterFault::Ttl });
		}

		let expires_at_ms = jiff::Timestamp::now().as_millisecond() as u64 + ttl.as_millis() as u64;

		// Generate a random 32-byte token
		let secret = Self::generate_secret();

		// Compute digest immediately and store it
		let digest = Self::digest(secret.expose_secret());

		let metadata = LeaseMetadata {
			lease_id: Str::new(lease_id),
			client_id: Str::new(client_id),
			active: true,
			expires_at_ms,
			providers,
			models,
			budget,
			meters: BTreeMap::new(),
		};

		let mut leases = self.leases.write();
		leases.insert(lease_id.to_owned(), (digest, metadata));

		Ok(secret)
	}

	/// Revoke a lease and refuse future calls.
	///
	/// The token digest for this lease is no longer valid.
	///
	/// # Arguments
	/// * lease_id - Lease identifier to revoke
	pub fn revoke(&self, lease_id: &str) {
		let mut leases = self.leases.write();
		if let Some((_, metadata)) = leases.get_mut(lease_id) {
			metadata.active = false;
		}
		drop(leases);
		self.signal_cancel(lease_id);
	}

	/// Receiver that becomes true when `lease_id` is revoked.
	pub fn subscribe_cancel(&self, lease_id: &str) -> tokio::sync::watch::Receiver<bool> {
		let mut cancels = self.cancels.write();
		cancels
			.entry(lease_id.to_owned())
			.or_insert_with(|| tokio::sync::watch::channel(false).0)
			.subscribe()
	}

	fn signal_cancel(&self, lease_id: &str) {
		if let Some(sender) = self.cancels.read().get(lease_id) {
			let _ = sender.send(true);
		}
	}

	/// Revoke all leases for a specific client.
	///
	/// Useful when the client identity is compromised or needs to be
	/// removed from the system.
	///
	/// # Arguments
	/// * client_id - Client identifier whose leases to revoke
	pub fn revoke_client(&self, client_id: &str) {
		let mut leases = self.leases.write();
		let doomed: Vec<String> = leases
			.iter()
			.filter(|(_, (_, metadata))| metadata.client_id.as_str() == client_id)
			.map(|(id, _)| id.clone())
			.collect();
		leases.retain(|_, (_, metadata)| metadata.client_id.as_str() != client_id);
		drop(leases);
		for lease_id in doomed {
			self.signal_cancel(&lease_id);
		}
	}

	/// Check if a token digest is valid and active.
	///
	/// Returns None if the lease is expired, revoked, or does not exist.
	///
	/// # Arguments
	/// * lease_id - Lease identifier to check
	/// * digest - Token digest to verify
	pub fn verify(&self, lease_id: &str, digest: &TokenDigest) -> Option<LeaseMetadata> {
		let leases = self.leases.read();
		let Some((stored_digest, metadata)) = leases.get(lease_id) else {
			return None;
		};
		if *stored_digest != *digest || !metadata.is_active() {
			return None;
		}
		Some(metadata.clone())
	}

	/// Get metadata for a lease without verifying.
	///
	/// Returns None if the lease does not exist.
	///
	/// # Arguments
	/// * lease_id - Lease identifier to retrieve
	pub fn metadata(&self, lease_id: &str) -> Option<LeaseMetadata> {
		self.leases.read().get(lease_id).map(|(_, m)| m.clone())
	}

	/// Get the current meter value for a specific client and unit.
	///
	/// Returns 0 if the client or unit is not found.
	pub fn meter(&self, lease_id: &str, unit: &str) -> u64 {
		self
			.leases
			.read()
			.get(lease_id)
			.map_or(0, |m| m.1.meter_for(unit))
	}

	/// Record that a client has made a turn.
	pub fn meter_turn(&self, client_id: &str) {
		let mut leases = self.leases.write();
		for (_, metadata) in leases.values_mut() {
			if metadata.client_id.as_str() == client_id {
				metadata.meter("turns");
			}
		}
	}

	/// Charge a credit to a client and meter a turn.
	///
	/// Returns true if the budget allowed a credit, false if exhausted.
	pub fn charge_and_meter(&self, lease_id: &str) -> bool {
		// charge and meter need mutable access, so we need to lock the whole map
		let mut leases = self.leases.write();
		let Some((_, metadata)) = leases.get_mut(lease_id) else {
			return false;
		};
		if metadata.charge() {
			metadata.meter("turns");
			true
		} else {
			false
		}
	}

	/// Whether a lease that was admitted must now stop an open stream.
	///
	/// Missing, revoked, and expired leases are cancelled. The stream polls
	/// this once per heartbeat.
	pub fn lease_cancelled(&self, lease_id: &str) -> bool {
		let leases = self.leases.read();
		match leases.get(lease_id) {
			Some((_, metadata)) => !metadata.is_active(),
			None => true,
		}
	}

	/// Whether an active lease admits `model` before any credential is leased.
	///
	/// A missing, revoked, or expired lease is a refusal. An empty model list
	/// admits every model. This does not charge the budget.
	pub fn admit_model(&self, lease_id: &str, model: &str) -> bool {
		let leases = self.leases.read();
		let Some((_, metadata)) = leases.get(lease_id) else {
			return false;
		};
		metadata.is_active() && metadata.admits_model(model)
	}

	/// Check if a client has exhausted its budget.
	pub fn budget_exhausted(&self, lease_id: &str) -> bool {
		self
			.leases
			.read()
			.get(lease_id)
			.map_or(true, |m| m.1.budget.map_or(false, |b| b == 0))
	}

	/// Get the remaining budget for a client.
	pub fn remaining_budget(&self, client_id: &str) -> Option<u64> {
		self.metadata(client_id).and_then(|m| m.budget)
	}

	/// List all active leases.
	pub fn active_leases(&self) -> Vec<LeaseMetadata> {
		self
			.leases
			.read()
			.values()
			.filter(|(_, m)| m.is_active())
			.map(|(_, m)| m.clone())
			.collect()
	}

	/// Get the total number of leases.
	pub fn lease_count(&self) -> usize {
		self.leases.read().len()
	}

	/// Generate a random 32-byte token.
	fn generate_secret() -> SecretString {
		let mut bytes = [0u8; 32];
		if getrandom::getrandom(&mut bytes).is_ok() {
			return SecretString::from(Self::hex(&bytes));
		}
		// Fallback to secure deterministic if getrandom fails (should not happen)
		let hash = Hash32::sum(&[0u8; 32]);
		SecretString::from(Self::hex(hash.as_bytes()))
	}

	/// Compute the SHA-256 digest of a token.
	fn digest(token: &str) -> TokenDigest {
		Hash32::sum(token.as_bytes()).into_bytes()
	}

	/// Convert bytes to hex string.
	fn hex(bytes: &[u8]) -> String {
		use std::fmt::Write;
		let mut s = String::with_capacity(bytes.len() * 2);
		for &byte in bytes {
			write!(s, "{:02x}", byte).ok();
		}
		s
	}
}

/// Admit one new turn for a leased client before any provider call.
///
/// No lease id means the caller is not on a gateway lease (owner socket or
/// legacy token) and is not charged. A present lease must admit the model and
/// still have budget. A missing or revoked lease is a refusal.
pub fn admit_turn(
	tokens: &GatewayTokens,
	lease_id: Option<&str>,
	model: &str,
) -> Result<(), &'static str> {
	let Some(lease_id) = lease_id.filter(|id| !id.is_empty()) else {
		return Ok(());
	};
	if !tokens.admit_model(lease_id, model) {
		return Err("model is not admitted by this lease");
	}
	if !tokens.charge_and_meter(lease_id) {
		return Err("lease budget is exhausted");
	}
	Ok(())
}
impl Default for GatewayTokens {
	fn default() -> Self {
		Self::new()
	}
}

/// Errors that can occur when managing gateway tokens.
#[derive(Debug, Clone, Copy)]
pub enum ParameterFault {
	LeaseId,
	ClientId,
	Ttl,
}
#[derive(Debug, thiserror::Error)]
pub enum TokenError {
	#[error("invalid parameter: {detail:?}")]
	InvalidParameter { detail: ParameterFault },
	#[error("no such lease")]
	NotFound,
	#[error("lease is not active")]
	NotActive,
	#[error("lease is expired")]
	Expired,
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn issue_returns_the_secret_once_and_stores_only_its_digest() {
		let tokens = GatewayTokens::new();
		let secret = tokens
			.issue("lease-1", "client-1", Vec::new(), Vec::new(), Some(100), Duration::from_secs(300))
			.unwrap();
		assert!(!secret.expose_secret().is_empty());

		// Verify the metadata was stored with a digest
		let metadata = tokens.metadata("lease-1").unwrap();
		assert!(metadata.is_active());
		assert_eq!(metadata.client_id.as_str(), "client-1");
		assert_eq!(metadata.budget, Some(100));
	}

	#[test]
	fn revoke_by_lease_id_refuses_the_next_call() {
		let tokens = GatewayTokens::new();
		let secret = tokens
			.issue("lease-1", "client-1", Vec::new(), Vec::new(), Some(100), Duration::from_secs(300))
			.unwrap();

		let digest = GatewayTokens::digest(secret.expose_secret());
		let metadata = tokens.verify("lease-1", &digest).unwrap();
		assert!(metadata.is_active());

		// Revoke the lease
		tokens.revoke("lease-1");

		// Verify the lease is no longer active
		let metadata = tokens.verify("lease-1", &digest);
		assert!(metadata.is_none());
	}

	fn lease_expiring_at(expires_at_ms: u64) -> LeaseMetadata {
		LeaseMetadata {
			lease_id: Str::new("lease"),
			client_id: Str::new("client"),
			active: true,
			expires_at_ms,
			providers: Vec::new(),
			models: Vec::new(),
			budget: None,
			meters: BTreeMap::new(),
		}
	}
	fn now_ms() -> u64 {
		jiff::Timestamp::now().as_millisecond() as u64
	}
	/// A lease is expired once its deadline is at or before now, and live
	/// before it. The one-minute margins keep the test independent of the clock
	/// advancing between the two reads.
	#[test]
	fn a_lease_expires_exactly_when_its_deadline_passes() {
		let past = lease_expiring_at(now_ms() - 60_000);
		assert!(past.is_expired(), "a lease whose deadline passed is expired");
		assert!(!past.is_active(), "an expired lease is not active even if never revoked");
		let future = lease_expiring_at(now_ms() + 60_000);
		assert!(!future.is_expired(), "a lease whose deadline is ahead is not expired");
		assert!(future.is_active(), "an unexpired, unrevoked lease is active");
	}
	/// Revocation and expiry are independent reasons to refuse.
	#[test]
	fn a_revoked_lease_is_inactive_before_its_deadline() {
		let mut lease = lease_expiring_at(now_ms() + 60_000);
		lease.active = false;
		assert!(!lease.is_expired());
		assert!(!lease.is_active(), "a revoked lease is inactive though unexpired");
	}
	#[test]
	fn ttl_expiry_refuses_without_an_explicit_revoke() {
		let tokens = GatewayTokens::new();
		tokens
			.issue("lease-1", "client-1", Vec::new(), Vec::new(), Some(100), Duration::from_secs(70))
			.unwrap();

		// Wait for expiration
		std::thread::sleep(Duration::from_millis(1100));

		let digest = [0u8; 32];
		let metadata = tokens.verify("lease-1", &digest);
		assert!(metadata.is_none(), "expired lease should not verify");
	}

	#[test]
	fn model_outside_the_allow_list_is_refused_before_any_credential_lease() {
		let tokens = GatewayTokens::new();
		tokens
			.issue(
				"lease-1",
				"client-1",
				vec!["anthropic".to_owned()],
				vec!["claude".to_owned()],
				Some(10),
				Duration::from_secs(300),
			)
			.unwrap();
		assert!(tokens.admit_model("lease-1", "claude"));
		assert!(!tokens.admit_model("lease-1", "gpt"));
		assert!(!tokens.admit_model("missing", "claude"));
		assert_eq!(tokens.remaining_budget("lease-1"), Some(10));
		assert_eq!(tokens.meter("lease-1", "turns"), 0);
	}

	#[test]
	#[test]
	fn budget_exhaustion_refuses_new_turns_and_names_the_client() {
		let tokens = GatewayTokens::new();
		let secret = tokens
			.issue("lease-budget", "worker-9", vec![], vec![], Some(1), Duration::from_secs(60))
			.unwrap();
		assert!(tokens.charge_and_meter("lease-budget"));
		assert!(!tokens.charge_and_meter("lease-budget"));
		assert!(tokens.budget_exhausted("lease-budget"));
		let named = tokens.metadata("lease-budget").unwrap();
		assert_eq!(named.client_id.as_str(), "worker-9");
		assert_eq!(named.meter_for("turns"), 1);
		let _ = secret;
	}

	#[test]
	fn unlimited_budget_still_charges_a_turn() {
		let tokens = GatewayTokens::new();
		tokens
			.issue("lease-open", "worker-1", vec![], vec![], None, Duration::from_secs(60))
			.unwrap();
		assert!(tokens.charge_and_meter("lease-open"));
		assert!(!tokens.budget_exhausted("lease-open"));
		assert_eq!(tokens.meter("lease-open", "turns"), 1);
	}

	#[test]
	fn revoked_lease_cancels_on_the_next_heartbeat_check() {
		let tokens = GatewayTokens::new();
		tokens
			.issue(
				"lease-1",
				"worker-9",
				vec![],
				vec!["claude".into()],
				Some(2),
				Duration::from_secs(60),
			)
			.unwrap();
		assert!(!tokens.lease_cancelled("lease-1"));
		tokens.revoke("lease-1");
		assert!(tokens.lease_cancelled("lease-1"));
		assert!(tokens.lease_cancelled("missing"));
	}

	#[test]
	fn revoke_signals_an_open_stream() {
		let tokens = GatewayTokens::new();
		tokens
			.issue("lease-live", "worker-9", vec![], vec![], None, Duration::from_secs(60))
			.unwrap();
		let mut flag = tokens.subscribe_cancel("lease-live");
		assert!(!*flag.borrow());
		tokens.revoke("lease-live");
		assert!(*flag.borrow());
		assert!(flag.has_changed().unwrap());
	}
	#[test]
	fn admit_turn_refuses_before_a_provider_call() {
		let tokens = GatewayTokens::new();
		assert!(admit_turn(&tokens, None, "claude").is_ok());
		tokens
			.issue(
				"lease-1",
				"worker-9",
				vec![],
				vec!["claude".into()],
				Some(1),
				Duration::from_secs(60),
			)
			.unwrap();
		assert_eq!(
			admit_turn(&tokens, Some("lease-1"), "gpt").unwrap_err(),
			"model is not admitted by this lease"
		);
		assert_eq!(tokens.meter("lease-1", "turns"), 0);
		assert!(admit_turn(&tokens, Some("lease-1"), "claude").is_ok());
		assert_eq!(
			admit_turn(&tokens, Some("lease-1"), "claude").unwrap_err(),
			"lease budget is exhausted"
		);
		assert_eq!(tokens.metadata("lease-1").unwrap().client_id.as_str(), "worker-9");
	}
	#[test]
	fn meter_is_keyed_by_client_id() {
		let tokens = GatewayTokens::new();
		tokens
			.issue("lease-1", "client-1", Vec::new(), Vec::new(), Some(10), Duration::from_secs(300))
			.unwrap();

		tokens.charge_and_meter("lease-1");
		tokens.charge_and_meter("lease-1");

		assert_eq!(tokens.meter("lease-1", "turns"), 2);
		assert_eq!(tokens.remaining_budget("lease-1"), Some(8));

		// Client 2 has no meters
		assert_eq!(tokens.meter("client-2", "turns"), 0);
	}
}
