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
