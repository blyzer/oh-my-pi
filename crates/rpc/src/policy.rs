//! Transport-security policy shared by every TCP gRPC listener and dialer.
//!
//! Loopback TCP may stay plaintext behind a bearer token. Every other address
//! requires TLS, and no flag, environment variable or config key turns that
//! off (ADR 0039 item 12). The rule has one home so the gateway daemon, its
//! CLI and later listeners cannot drift apart.

use std::net::SocketAddr;

use omp_core::net::is_loopback_socket_addr;

use crate::tls::TlsConfig;

/// How a TCP listener must secure its connections.
#[derive(Clone, Copy, Debug)]
pub enum ListenerSecurity<'a> {
	/// A loopback listener without TLS.
	Plain,
	/// Serve TLS with this certificate material.
	Tls(&'a TlsConfig),
}

/// A TCP listener or dialer the policy refuses.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum PolicyError {
	/// A non-loopback address was named without TLS, so a bearer token would
	/// cross the network in plaintext.
	#[error(
		"TCP address {0} is not loopback and TLS is not configured: its bearer token would cross \
		 the network in plaintext"
	)]
	TlsRequired(SocketAddr),
}

/// The single decision function for TCP transport security.
#[derive(Clone, Copy, Debug)]
pub struct ListenerPolicy;

impl ListenerPolicy {
	/// Decides how a listener bound to `address` is secured.
	///
	/// | address      | TLS config | result              |
	/// |--------------|------------|---------------------|
	/// | loopback     | none       | [`ListenerSecurity::Plain`] |
	/// | loopback     | given      | [`ListenerSecurity::Tls`]   |
	/// | non-loopback | none       | [`PolicyError::TlsRequired`] |
	/// | non-loopback | given      | [`ListenerSecurity::Tls`]   |
	///
	/// Run it before any side effect: blob store, key file, token file or bind.
	pub const fn for_bind(
		address: SocketAddr,
		tls: Option<&TlsConfig>,
	) -> Result<ListenerSecurity<'_>, PolicyError> {
		match tls {
			Some(config) => Ok(ListenerSecurity::Tls(config)),
			None if is_loopback_socket_addr(address) => Ok(ListenerSecurity::Plain),
			None => Err(PolicyError::TlsRequired(address)),
		}
	}

	/// Decides whether a client may dial `address`, with or without TLS.
	///
	/// A non-loopback address needs TLS for the client as well, so a bearer
	/// token is never sent in plaintext over the network.
	pub const fn for_dial(address: SocketAddr, tls: bool) -> Result<(), PolicyError> {
		if tls || is_loopback_socket_addr(address) {
			Ok(())
		} else {
			Err(PolicyError::TlsRequired(address))
		}
	}
}

#[cfg(test)]
mod tests {
	use std::{net::SocketAddr, path::PathBuf};

	use super::{ListenerPolicy, ListenerSecurity, PolicyError};
	use crate::tls::TlsConfig;

	const LOOPBACK: [&str; 3] = ["127.0.0.1:4000", "127.0.0.2:4000", "[::1]:4000"];
	const NON_LOOPBACK: [&str; 9] = [
		"0.0.0.0:4000",
		"[::]:4000",
		"192.168.1.10:4000",
		"169.254.1.1:4000",
		"100.64.0.1:4000",
		"[fe80::1]:4000",
		// IPv4-mapped loopback stays refused by design (see `omp_core::net`).
		"[::ffff:127.0.0.1]:4000",
		"[::ffff:0.0.0.0]:4000",
		"[::127.0.0.1]:4000",
	];

	fn address(text: &str) -> SocketAddr {
		text.parse().expect("socket address")
	}

	fn tls() -> TlsConfig {
		TlsConfig {
			cert:      PathBuf::from("server.pem"),
			key:       PathBuf::from("server.key"),
			client_ca: None,
		}
	}

	#[test]
	fn loopback_without_tls_is_plain() {
		for text in LOOPBACK {
			assert!(
				matches!(ListenerPolicy::for_bind(address(text), None), Ok(ListenerSecurity::Plain)),
				"{text}"
			);
		}
	}

	#[test]
	fn loopback_with_tls_uses_tls() {
		let config = tls();
		for text in LOOPBACK {
			assert!(
				matches!(
					ListenerPolicy::for_bind(address(text), Some(&config)),
					Ok(ListenerSecurity::Tls(_))
				),
				"{text}"
			);
		}
	}

	#[test]
	fn non_loopback_without_tls_requires_tls() {
		for text in NON_LOOPBACK {
			let refused = address(text);
			assert!(
				matches!(
					ListenerPolicy::for_bind(refused, None),
					Err(PolicyError::TlsRequired(named)) if named == refused
				),
				"{text}"
			);
		}
	}

	#[test]
	fn non_loopback_with_tls_uses_tls() {
		let config = tls();
		for text in NON_LOOPBACK {
			assert!(
				matches!(
					ListenerPolicy::for_bind(address(text), Some(&config)),
					Ok(ListenerSecurity::Tls(_))
				),
				"{text}"
			);
		}
	}

	#[test]
	fn policy_matrix_has_no_plaintext_path_off_loopback() {
		let config = tls();
		for (text, loopback) in LOOPBACK
			.iter()
			.map(|text| (*text, true))
			.chain(NON_LOOPBACK.iter().map(|text| (*text, false)))
		{
			let bind = address(text);
			let plain = ListenerPolicy::for_bind(bind, None);
			let secured = ListenerPolicy::for_bind(bind, Some(&config));
			assert_eq!(matches!(plain, Ok(ListenerSecurity::Plain)), loopback, "{text}");
			assert_eq!(plain.is_ok(), loopback, "{text}");
			assert!(matches!(secured, Ok(ListenerSecurity::Tls(_))), "{text}");
		}
	}

	#[test]
	fn dial_requires_tls_off_loopback() {
		for text in LOOPBACK {
			assert_eq!(ListenerPolicy::for_dial(address(text), false), Ok(()), "{text}");
			assert_eq!(ListenerPolicy::for_dial(address(text), true), Ok(()), "{text}");
		}
		for text in NON_LOOPBACK {
			let refused = address(text);
			assert_eq!(
				ListenerPolicy::for_dial(refused, false),
				Err(PolicyError::TlsRequired(refused)),
				"{text}"
			);
			assert_eq!(ListenerPolicy::for_dial(refused, true), Ok(()), "{text}");
		}
	}

	#[test]
	fn tls_required_error_names_only_the_address() {
		let refused = address("192.168.1.10:4000");
		let message = PolicyError::TlsRequired(refused).to_string();
		assert!(message.contains("192.168.1.10:4000"), "{message}");
		assert!(!message.contains("server.pem") && !message.contains("server.key"), "{message}");
	}
}

/// Authority an RPC requires, from ADR 0039 Q6a.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RpcClass {
	/// Inference, blob and gateway surface, safe for a per-client token.
	Inference,
	/// Credential administration and session control, owner authority only.
	Operator,
}

/// The policy one RPC carries.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RpcPolicy {
	/// Authority the caller must hold.
	pub class: RpcClass,
	/// Whether any TCP listener may serve this RPC to an admitted caller.
	pub tcp:   bool,
}

/// Who is calling, as established by the transport before any handler runs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Caller {
	/// The owner: the owner UDS, or the legacy loopback token.
	Owner,
	/// A per-client token holding inference class only.
	Inference,
}

/// The listener a call arrived on.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Transport {
	/// The owner-only Unix-domain socket.
	OwnerUds,
	/// A loopback TCP listener, plaintext behind a bearer token.
	LoopbackTcp,
	/// A TLS TCP listener, which may be non-loopback.
	TlsTcp,
}

/// A call the class policy refuses or cannot classify.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum RpcAuthorizationError {
	/// The gRPC path names no service or method the policy classifies.
	#[error("RPC is not classified by the class policy")]
	Unclassified,
	/// The caller or the listener lacks the authority the RPC requires.
	#[error("RPC denied by the class policy")]
	Denied,
}

const OPERATOR: RpcPolicy = RpcPolicy { class: RpcClass::Operator, tcp: true };
const OPERATOR_LOCAL: RpcPolicy = RpcPolicy { class: RpcClass::Operator, tcp: false };
const INFERENCE: RpcPolicy = RpcPolicy { class: RpcClass::Inference, tcp: true };

/// Service-level policy for services where every method shares one class.
const SERVICES: &[(&str, RpcPolicy)] = &[
	("omp.gateway.v1.Gateway", INFERENCE),
	("omp.gateway.v1.ForwardProxy", INFERENCE),
	("omp.inference.v1.Inference", INFERENCE),
	("omp.blob.v1.Blob", INFERENCE),
	("omp.session.v1.SessionControl", OPERATOR),
];

const AUTH_SERVICE: &str = "omp.auth.v1.Auth";

/// Per-method policy for omp.auth.v1.Auth. Every method appears here, so a
/// new RPC fails closed until it is classified.
const AUTH_METHODS: &[(&str, RpcPolicy)] = &[
	("ListCredentials", OPERATOR),
	("WatchCredentials", OPERATOR),
	("BeginLogin", OPERATOR),
	("SubmitCode", OPERATOR),
	("WaitLogin", OPERATOR),
	("PutApiKey", OPERATOR),
	("PutAwsCredential", OPERATOR),
	("ImportOAuth", OPERATOR),
	("RefreshCredential", OPERATOR),
	("DisableCredential", OPERATOR),
	("EnableCredential", OPERATOR),
	("DeleteCredential", OPERATOR),
	("RevealCredential", OPERATOR_LOCAL),
	("ReportBlock", OPERATOR),
	("ClearBlocks", OPERATOR),
	("GetUsage", INFERENCE),
	("MarkUsageStale", OPERATOR),
	("GetUsageHistory", OPERATOR),
	("GetClientUsage", OPERATOR),
	("ProbeCredentials", OPERATOR),
	("MintScopedToken", INFERENCE),
];

/// Splits a gRPC path /package.Service/Method into its service and method.
fn split_path(path: &str) -> Option<(&str, &str)> {
	let (service, method) = path.strip_prefix('/')?.split_once('/')?;
	(!service.is_empty() && !method.is_empty()).then_some((service, method))
}

/// Classifies the RPC named by a gRPC path. Unknown paths are refused.
pub fn classify(path: &str) -> Result<RpcPolicy, RpcAuthorizationError> {
	let (service, method) = split_path(path).ok_or(RpcAuthorizationError::Unclassified)?;
	if service == AUTH_SERVICE {
		return AUTH_METHODS
			.iter()
			.find(|(name, _)| *name == method)
			.map(|(_, policy)| *policy)
			.ok_or(RpcAuthorizationError::Unclassified);
	}
	SERVICES
		.iter()
		.find(|(name, _)| *name == service)
		.map(|(_, policy)| *policy)
		.ok_or(RpcAuthorizationError::Unclassified)
}

/// Decides whether caller may call the RPC at path over transport.
///
/// Owner authority reaches every classified RPC on the owner UDS. On loopback
/// TCP it reaches every RPC not marked local-only. A per-client token reaches
/// inference-class RPCs only. Operator authority never crosses to TLS TCP.
pub fn authorize(
	caller: Caller,
	transport: Transport,
	path: &str,
) -> Result<RpcPolicy, RpcAuthorizationError> {
	let policy = classify(path)?;
	let class_granted = match caller {
		Caller::Owner => true,
		Caller::Inference => policy.class == RpcClass::Inference,
	};
	let transport_granted = match transport {
		Transport::OwnerUds => true,
		Transport::LoopbackTcp => policy.tcp,
		Transport::TlsTcp => policy.tcp && caller == Caller::Inference,
	};
	if class_granted && transport_granted {
		Ok(policy)
	} else {
		Err(RpcAuthorizationError::Denied)
	}
}

#[cfg(test)]
mod rpc_class_tests {
	use super::{
		AUTH_METHODS, AUTH_SERVICE, Caller, RpcAuthorizationError, RpcClass, Transport, authorize,
		classify,
	};

	const AUTH_PROTO: &str = include_str!("../../proto/proto/omp/auth/v1/auth.proto");

	fn auth_path(method: &str) -> String {
		format!("/{AUTH_SERVICE}/{method}")
	}

	/// Method names declared by the Auth service in the proto source.
	fn proto_auth_methods() -> Vec<String> {
		let mut inside = false;
		let mut names = Vec::new();
		for line in AUTH_PROTO.lines().map(str::trim) {
			if line == "service Auth {" {
				inside = true;
			} else if inside && line == "}" {
				break;
			} else if inside
				&& let Some(rest) = line.strip_prefix("rpc ")
				&& let Some((name, _)) = rest.split_once('(')
			{
				names.push(name.trim().to_owned());
			}
		}
		names
	}

	#[test]
	fn every_auth_rpc_has_an_explicit_class_policy() {
		let declared = proto_auth_methods();
		assert!(!declared.is_empty(), "auth.proto must declare Auth methods");
		for name in &declared {
			assert!(
				AUTH_METHODS.iter().any(|(method, _)| method == name),
				"{name} has no explicit class policy"
			);
		}
		assert_eq!(declared.len(), AUTH_METHODS.len(), "class table and proto disagree");
	}

	#[test]
	fn inference_client_cannot_reach_credential_administration() {
		for (method, policy) in AUTH_METHODS {
			if policy.class == RpcClass::Operator {
				assert_eq!(
					authorize(Caller::Inference, Transport::OwnerUds, &auth_path(method)),
					Err(RpcAuthorizationError::Denied),
					"{method}"
				);
			}
		}
	}

	#[test]
	fn reveal_is_not_registered_on_any_tcp_listener() {
		let reveal = auth_path("RevealCredential");
		assert_eq!(
			authorize(Caller::Owner, Transport::OwnerUds, &reveal).map(|p| p.class),
			Ok(RpcClass::Operator)
		);
		for transport in [Transport::LoopbackTcp, Transport::TlsTcp] {
			for caller in [Caller::Owner, Caller::Inference] {
				assert_eq!(
					authorize(caller, transport, &reveal),
					Err(RpcAuthorizationError::Denied),
					"{caller:?} over {transport:?}"
				);
			}
		}
	}

	#[test]
	fn legacy_owner_client_on_loopback_keeps_its_current_surface() {
		for (method, policy) in AUTH_METHODS {
			if method != &"RevealCredential" {
				assert!(
					authorize(Caller::Owner, Transport::LoopbackTcp, &auth_path(method)).is_ok(),
					"{method} lost on loopback"
				);
			}
			assert!(policy.class == RpcClass::Inference || policy.class == RpcClass::Operator);
		}
	}

	#[test]
	fn tls_tcp_serves_inference_class_only() {
		assert!(
			authorize(Caller::Inference, Transport::TlsTcp, "/omp.inference.v1.Inference/Turn")
				.is_ok()
		);
		assert!(
			authorize(Caller::Inference, Transport::TlsTcp, &auth_path("MintScopedToken")).is_ok()
		);
		assert_eq!(
			authorize(Caller::Inference, Transport::TlsTcp, &auth_path("ListCredentials")),
			Err(RpcAuthorizationError::Denied)
		);
		for (method, _) in AUTH_METHODS {
			assert_eq!(
				authorize(Caller::Owner, Transport::TlsTcp, &auth_path(method)),
				Err(RpcAuthorizationError::Denied),
				"owner over TLS: {method}"
			);
		}
	}

	#[test]
	fn session_control_is_operator_class() {
		let submit = "/omp.session.v1.SessionControl/Submit";
		assert_eq!(
			authorize(Caller::Inference, Transport::OwnerUds, submit),
			Err(RpcAuthorizationError::Denied)
		);
		assert!(authorize(Caller::Owner, Transport::LoopbackTcp, submit).is_ok());
		assert_eq!(
			authorize(Caller::Owner, Transport::TlsTcp, submit),
			Err(RpcAuthorizationError::Denied)
		);
	}

	#[test]
	fn unclassified_paths_are_refused() {
		for path in [
			"/omp.auth.v1.Auth/NewUnreviewedRpc",
			"/omp.control.v1.Control/Anything",
			"/omp.inference.v1.Inference/",
			"no-leading-slash/Method",
			"",
		] {
			assert_eq!(classify(path), Err(RpcAuthorizationError::Unclassified), "{path}");
			assert_eq!(
				authorize(Caller::Owner, Transport::OwnerUds, path),
				Err(RpcAuthorizationError::Unclassified),
				"{path}"
			);
		}
	}
}
