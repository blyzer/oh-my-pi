//! Network address policy shared by every loopback-only listener.
//!
//! One predicate decides whether an address counts as loopback, so the daemon
//! gateway, the auth-gateway CLI and the browser relay cannot drift apart.

use std::net::{IpAddr, SocketAddr};

/// Whether `ip` is loopback (127.0.0.0/8 or `::1`).
///
/// IPv4-mapped IPv6 loopback (`::ffff:127.0.0.1`) is refused on purpose: the
/// policy fails closed. Canonicalising the address first would change that, so
/// do it only as a deliberate decision;
/// `ipv4_mapped_loopback_is_refused_by_design` pins the current behaviour.
#[must_use]
pub const fn is_loopback_ip(ip: IpAddr) -> bool {
	ip.is_loopback()
}

/// Whether the IP of `address` is loopback; see [`is_loopback_ip`].
#[must_use]
pub const fn is_loopback_socket_addr(address: SocketAddr) -> bool {
	is_loopback_ip(address.ip())
}

/// Whether `addresses` is non-empty and every address is loopback.
///
/// A hostname can resolve to several addresses; the policy holds only if all of
/// them pass. An empty set is refused, since nothing proves it is loopback.
#[must_use]
pub fn all_loopback(addresses: impl IntoIterator<Item = SocketAddr>) -> bool {
	let mut any = false;
	for address in addresses {
		if !is_loopback_socket_addr(address) {
			return false;
		}
		any = true;
	}
	any
}

#[cfg(test)]
mod tests {
	use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6};

	use super::{all_loopback, is_loopback_ip, is_loopback_socket_addr};

	fn parse(address: &str) -> SocketAddr {
		address.parse().expect("socket address")
	}

	#[test]
	fn loopback_ip_table_accepts_loopback_only() {
		for address in ["127.0.0.1:4000", "127.0.0.2:4000", "127.255.255.255:4000", "[::1]:4000"] {
			assert!(is_loopback_socket_addr(parse(address)), "{address} is loopback");
		}
		for address in [
			"0.0.0.0:4000",
			"[::]:4000",
			"192.168.1.10:4000",
			"169.254.1.1:4000",
			"100.64.0.1:4000",
			"[fe80::1]:4000",
			"[::ffff:0.0.0.0]:4000",
			"[::127.0.0.1]:4000",
		] {
			assert!(!is_loopback_socket_addr(parse(address)), "{address} is not loopback");
		}
	}

	/// A scoped `::1` is built with `SocketAddrV6::new` rather than parsed from
	/// text, so the test does not depend on the `%scope` parser.
	#[test]
	fn scoped_ipv6_loopback_is_loopback() {
		let scoped = SocketAddr::V6(SocketAddrV6::new(Ipv6Addr::LOCALHOST, 4000, 0, 1));
		assert!(is_loopback_socket_addr(scoped));
		assert!(is_loopback_ip(Ipv4Addr::LOCALHOST.into()));
	}

	#[test]
	fn ipv4_mapped_loopback_is_refused_by_design() {
		let mapped = SocketAddr::new(Ipv4Addr::LOCALHOST.to_ipv6_mapped().into(), 4000);
		assert!(!is_loopback_socket_addr(mapped), "{mapped} is refused: fail closed");
	}

	#[test]
	fn all_loopback_requires_every_address() {
		assert!(all_loopback([parse("127.0.0.1:1"), parse("[::1]:1")]));
		assert!(!all_loopback([parse("127.0.0.1:1"), parse("192.168.1.10:1")]));
		assert!(!all_loopback([parse("192.168.1.10:1"), parse("127.0.0.1:1")]));
		assert!(!all_loopback(Vec::<SocketAddr>::new()), "an empty set proves nothing");
	}
}
