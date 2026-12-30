//! The rights a phase asks for beyond the user's sandbox settings.
//!
//! A [`Requirement`](crate::profile::Requirement) is a ceiling: the phase
//! refuses a host that permits more. [`Needs`] is the opposite, a request to
//! permit more for this one phase. Declaring it grants nothing; the user does
//! that for the whole workflow before its first phase runs.

use std::{fmt, str::FromStr};

use omp_core::Str;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// The port of an [`Endpoint`] that names none.
const DEFAULT_PORT: u16 = 443;

/// What one phase asks for, as its workflow file declares it (`needs.*`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Needs {
	/// Directories to write in, relative to the project or absolute.
	#[serde(default)]
	pub write:   Vec<Str>,
	/// Hosts to connect to.
	#[serde(default)]
	pub network: Vec<Endpoint>,
	/// Whether to commit in the project's repository. Its hooks and settings
	/// stay closed, and it gives no network and no credentials.
	#[serde(default)]
	pub git:     bool,
	/// Tools that keep their downloads for the next run. Each gets a directory
	/// of this project alone, never the one of the user.
	#[serde(default)]
	pub cache:   Vec<ToolCache>,
}

impl Needs {
	/// Whether nothing is asked for.
	#[inline]
	pub const fn is_empty(&self) -> bool {
		self.write.is_empty() && self.network.is_empty() && !self.git && self.cache.is_empty()
	}
}

/// A tool that `needs.cache` can name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolCache {
	/// The registries and sources of Cargo.
	Cargo,
	/// The package cache of npm.
	Npm,
}

impl ToolCache {
	/// Every tool with a cache.
	pub const ALL: [Self; 2] = [Self::Cargo, Self::Npm];

	/// The tool's name in a workflow file, which is also that of its directory.
	#[must_use]
	pub const fn name(self) -> &'static str {
		match self {
			Self::Cargo => "cargo",
			Self::Npm => "npm",
		}
	}

	/// The tool with the exact name `name`.
	#[must_use]
	pub fn named(name: &str) -> Option<Self> {
		Self::ALL.into_iter().find(|tool| tool.name() == name)
	}

	/// The environment variables that tell the tool where its cache is. npm
	/// ignores the case of a name, so the user's own spelling must not remain.
	#[must_use]
	pub const fn variables(self) -> &'static [&'static str] {
		match self {
			Self::Cargo => &["CARGO_HOME"],
			Self::Npm => &["npm_config_cache", "NPM_CONFIG_CACHE"],
		}
	}
}

impl fmt::Display for ToolCache {
	fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
		formatter.write_str(self.name())
	}
}

/// One exact host and one TCP port, written `host` or `host:port`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Endpoint {
	host: Str,
	port: u16,
}

impl Endpoint {
	/// The host name, in lower case.
	#[inline]
	pub const fn host(&self) -> &Str {
		&self.host
	}

	/// The TCP port.
	#[inline]
	pub const fn port(&self) -> u16 {
		self.port
	}
}

impl fmt::Display for Endpoint {
	fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(formatter, "{}:{}", self.host, self.port)
	}
}

/// Text that names no [`Endpoint`].
#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
pub enum EndpointError {
	/// The port is not a number from 1 to 65535.
	#[error("`{endpoint}` has no valid port")]
	Port {
		/// The rejected endpoint, as written.
		endpoint: Str,
	},
	/// The host is not one exact public name.
	#[error(
		"`{endpoint}` is not one exact host name: write it without a scheme, a path or a wildcard; \
		 an IP address or this machine cannot be named"
	)]
	Host {
		/// The rejected endpoint, as written.
		endpoint: Str,
	},
}

impl FromStr for Endpoint {
	type Err = EndpointError;

	fn from_str(text: &str) -> Result<Self, Self::Err> {
		let (host, port) = match text.split_once(':') {
			Some((host, port)) => {
				let port = Some(port)
					.filter(|port| port.bytes().all(|byte| byte.is_ascii_digit()))
					.and_then(|port| port.parse().ok())
					.filter(|port| *port != 0)
					.ok_or_else(|| EndpointError::Port { endpoint: Str::new(text) })?;
				(host, port)
			},
			None => (text, DEFAULT_PORT),
		};
		if !is_public_name(host) {
			return Err(EndpointError::Host { endpoint: Str::new(text) });
		}
		Ok(Self { host: Str::from(host.to_ascii_lowercase()), port })
	}
}

/// Whether `host` is a full DNS name. A name whose last label is a number is
/// an IP address to a resolver, and `localhost` is this machine.
fn is_public_name(host: &str) -> bool {
	let label = |label: &str| {
		(1..=63).contains(&label.len())
			&& !label.starts_with('-')
			&& !label.ends_with('-')
			&& label
				.bytes()
				.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
	};
	let last = host.rsplit('.').next().unwrap_or_default();
	host.len() <= 253
		&& host.contains('.')
		&& host.split('.').all(label)
		&& last.starts_with(|first: char| first.is_ascii_alphabetic())
		&& !last.eq_ignore_ascii_case("localhost")
}

impl Serialize for Endpoint {
	fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
		serializer.collect_str(self)
	}
}

impl<'de> Deserialize<'de> for Endpoint {
	fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
		Str::deserialize(deserializer)?
			.parse()
			.map_err(serde::de::Error::custom)
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn a_cache_is_read_by_the_name_it_is_written_with() {
		use serde::de::{IntoDeserializer, value};

		let read = |name: &str| {
			let text: value::StrDeserializer<'_, value::Error> = name.into_deserializer();
			ToolCache::deserialize(text).ok()
		};
		for tool in ToolCache::ALL {
			assert_eq!(read(tool.name()), Some(tool));
			assert_eq!(ToolCache::named(tool.name()), Some(tool));
		}
		for name in ["", "pip", "Cargo", "../cargo", "cargo/.."] {
			assert_eq!((read(name), ToolCache::named(name)), (None, None), "{name:?}");
		}
	}

	#[test]
	fn an_endpoint_is_one_exact_public_host_and_one_port() {
		for (text, shown) in [
			("registry.npmjs.org", "registry.npmjs.org:443"),
			("Registry.NPMJS.org:8443", "registry.npmjs.org:8443"),
			("xn--bcher-kva.example:1", "xn--bcher-kva.example:1"),
		] {
			let endpoint: Endpoint = text.parse().expect(text);
			assert_eq!(endpoint.to_string(), shown);
			assert_eq!(shown.parse(), Ok(endpoint), "the shown form reads back");
		}
		for text in [
			"",
			"*",
			"*.npmjs.org",
			"npmjs",
			"localhost",
			"db.localhost",
			"127.0.0.1",
			"127.1",
			"10.0.0.7:443",
			"0x7f.0x1",
			"[::1]",
			"https://npmjs.org",
			"npmjs.org/path",
			"npmjs.org.",
			"user@npmjs.org",
			"npmjs.org ",
			"-a.org",
		] {
			assert!(text.parse::<Endpoint>().is_err(), "{text:?}");
		}
		for text in ["npmjs.org:", "npmjs.org:0", "npmjs.org:65536", "npmjs.org:+80", "npmjs.org:*"] {
			assert!(matches!(text.parse::<Endpoint>(), Err(EndpointError::Port { .. })), "{text:?}");
		}
	}
}
