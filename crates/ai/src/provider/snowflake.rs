//! Snowflake account coordinate (ADR 0059 D2).
//!
//! `OMP_SNOWFLAKE_ACCOUNT` names the account host that the Snowflake sign-in
//! and the Cortex routes share. The value is validated before any URL is built,
//! following upstream's `normalizeSnowflakeAccountUrl` for identifiers and
//! `https` URLs. Snowsight links are refused: a deliberate narrowing.

/// The environment variable that names the Snowflake account (ADR 0059 D2).
pub const ACCOUNT_ENV: &str = "OMP_SNOWFLAKE_ACCOUNT";

/// Refusal of the environment value. It names the variable and never echoes the
/// value.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[error("OMP_SNOWFLAKE_ACCOUNT is invalid: {source}")]
pub struct SnowflakeAccountEnvError {
	source: SnowflakeAccountError,
}

/// Validated Snowflake account origin, always `https://<account>.snowflakecomputing.com`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SnowflakeAccountConfig {
	account_url: String,
}

/// Refusal of an account value. It never carries any part of the value.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum SnowflakeAccountError {
	/// The account value is empty after trimming.
	#[error("Snowflake account is required")]
	Empty,
	/// A URL names a scheme other than https.
	#[error("Snowflake account URL must use https")]
	Scheme,
	/// The value is neither an identifier nor an https account URL.
	#[error("Snowflake account is not a valid identifier or https URL")]
	Invalid,
	/// China-region accounts do not serve the Cortex REST API.
	#[error("Snowflake Cortex REST API is not available in China-region accounts")]
	ChinaRegion,
}

const SNOWFLAKE_SUFFIX: &str = ".snowflakecomputing.com";
const CHINA_SUFFIX: &str = ".snowflakecomputing.cn";

impl SnowflakeAccountConfig {
	/// Validates an identifier (`orgname-accountname`) or an https account URL.
	pub fn new(input: &str) -> Result<Self, SnowflakeAccountError> {
		let value = input.trim();
		if value.is_empty() {
			return Err(SnowflakeAccountError::Empty);
		}
		if value.contains('\\') {
			return Err(SnowflakeAccountError::Invalid);
		}
		let host = if let Some((scheme, rest)) = value.split_once("://") {
			if !scheme.eq_ignore_ascii_case("https") {
				return Err(SnowflakeAccountError::Scheme);
			}
			// Only the authority matters; any path or query is dropped, as upstream does.
			let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
			let host = normalize_host(authority);
			if !host.ends_with(SNOWFLAKE_SUFFIX) {
				return Err(if host.ends_with(CHINA_SUFFIX) {
					SnowflakeAccountError::ChinaRegion
				} else {
					SnowflakeAccountError::Invalid
				});
			}
			host
		} else {
			if value.contains(['/', '?', '#']) {
				return Err(SnowflakeAccountError::Invalid);
			}
			let host = normalize_host(value);
			if host.ends_with(CHINA_SUFFIX) {
				return Err(SnowflakeAccountError::ChinaRegion);
			}
			if host.ends_with(SNOWFLAKE_SUFFIX) {
				host
			} else {
				format!("{host}{SNOWFLAKE_SUFFIX}")
			}
		};
		let account_present = host
			.strip_suffix(SNOWFLAKE_SUFFIX)
			.is_some_and(|account| !account.is_empty());
		if !account_present || !host.split('.').all(is_dns_label) {
			return Err(SnowflakeAccountError::Invalid);
		}
		Ok(Self { account_url: format!("https://{host}") })
	}

	/// Reads `OMP_SNOWFLAKE_ACCOUNT` once, at startup, through the same
	/// validation as `new`. An absent value leaves the provider dormant.
	pub fn from_env_value(value: Option<&str>) -> Result<Option<Self>, SnowflakeAccountEnvError> {
		value
			.map(|value| Self::new(value).map_err(|source| SnowflakeAccountEnvError { source }))
			.transpose()
	}

	/// The https origin under which the sign-in endpoints and Cortex routes
	/// live.
	pub fn account_url(&self) -> &str {
		&self.account_url
	}
}

/// Lowercases, maps `_` to `-` as upstream does, and drops a `:443` port.
fn normalize_host(authority: &str) -> String {
	let host = authority.to_ascii_lowercase().replace('_', "-");
	host.strip_suffix(":443").unwrap_or(&host).to_owned()
}

fn is_dns_label(label: &str) -> bool {
	!label.is_empty()
		&& label.len() <= 63
		&& !label.starts_with('-')
		&& !label.ends_with('-')
		&& label
			.bytes()
			.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn account_accepts_identifiers_and_https_urls_and_normalises_them() {
		assert_eq!(
			SnowflakeAccountConfig::new("myorg-myaccount")
				.expect("identifier")
				.account_url(),
			"https://myorg-myaccount.snowflakecomputing.com"
		);
		assert_eq!(
			SnowflakeAccountConfig::new(" MyOrg_MyAccount ")
				.expect("trimmed")
				.account_url(),
			"https://myorg-myaccount.snowflakecomputing.com"
		);
		assert_eq!(
			SnowflakeAccountConfig::new("https://myorg-myaccount.snowflakecomputing.com:443/")
				.expect("https URL")
				.account_url(),
			"https://myorg-myaccount.snowflakecomputing.com"
		);
	}

	#[test]
	fn account_refuses_values_that_could_reach_a_foreign_host_or_malform_the_url() {
		for (bad, expected) in [
			("", SnowflakeAccountError::Empty),
			("   ", SnowflakeAccountError::Empty),
			("http://myorg-myaccount.snowflakecomputing.com", SnowflakeAccountError::Scheme),
			("https://evil.example", SnowflakeAccountError::Invalid),
			("myorg/myaccount", SnowflakeAccountError::Invalid),
			("myorg myaccount", SnowflakeAccountError::Invalid),
			("myorg\\myaccount", SnowflakeAccountError::Invalid),
			("{account}", SnowflakeAccountError::Invalid),
			("https://myorg.snowflakecomputing.cn", SnowflakeAccountError::ChinaRegion),
		] {
			assert_eq!(SnowflakeAccountConfig::new(bad), Err(expected), "{bad:?}");
		}
	}

	#[test]
	fn account_refuses_userinfo_foreign_ports_trailing_dots_smuggling_and_snowsight() {
		for bad in [
			"https://a@myorg-myaccount.snowflakecomputing.com",
			"https://myorg-myaccount@evil.example",
			"https://myorg-myaccount.snowflakecomputing.com:8443",
			"https://myorg-myaccount.snowflakecomputing.com.evil.example",
			"myorg-myaccount.",
			"https://evil.example#.snowflakecomputing.com",
			"https://evil.example?.snowflakecomputing.com",
			"https://app.snowflake.com",
		] {
			assert_eq!(
				SnowflakeAccountConfig::new(bad),
				Err(SnowflakeAccountError::Invalid),
				"{bad:?}"
			);
		}
	}

	#[test]
	fn the_environment_value_is_read_in_one_place_and_its_error_names_the_variable() {
		assert_eq!(ACCOUNT_ENV, "OMP_SNOWFLAKE_ACCOUNT");
		assert!(
			SnowflakeAccountConfig::from_env_value(None)
				.expect("unset is dormant")
				.is_none()
		);
		let configured = SnowflakeAccountConfig::from_env_value(Some("myorg-myaccount"))
			.expect("valid")
			.expect("configured");
		assert_eq!(configured.account_url(), "https://myorg-myaccount.snowflakecomputing.com");
		let error =
			SnowflakeAccountConfig::from_env_value(Some("https://evil.example")).expect_err("refused");
		let message = error.to_string();
		assert!(message.contains("OMP_SNOWFLAKE_ACCOUNT"), "{message}");
		assert!(!message.contains("evil.example"), "the message must not echo the value: {message}");
	}
}
