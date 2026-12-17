//! Core-owned credential rules.

use omp_core::Str;

use crate::{
	rule::{SecretKind, SecretMode, SecretRule, SecretRuleError},
	scan::PublishScanPattern,
};

const CREDENTIAL_PATTERN: &str = concat!(
	"(?:gh[opusr]_[A-Za-z0-9_*]{36,}",
	"|github_pat_[A-Za-z0-9_*]{36,}",
	"|glpat-[A-Za-z0-9_*-]{20,}",
	"|sk-proj-[A-Za-z0-9_*-]{36,}",
	"|sk-ant-[A-Za-z0-9_*-]{36,}",
	"|sk-[A-Za-z0-9_*-]{48,})"
);

/// Returns built-in reversible GitHub, GitLab, `OpenAI`, and Anthropic token
/// rules.
pub fn credential_rules() -> Result<Vec<SecretRule>, SecretRuleError> {
	Ok(vec![
		SecretRule::new(
			SecretKind::Regex,
			SecretMode::Obfuscate,
			CREDENTIAL_PATTERN,
			None,
			Some("i"),
			Some(Str::new_static("Credential")),
		)?
		.with_boundary_guard(),
	])
}

/// Returns a one-way rule protecting the persisted placeholder key itself.
pub fn placeholder_key_rule(key: &str) -> Result<SecretRule, SecretRuleError> {
	SecretRule::new(
		SecretKind::Plain,
		SecretMode::Replace,
		key,
		None,
		None,
		Some(Str::new_static("Placeholder key")),
	)
}

/// Builds the persisted-key-only fallback used when no other rule is active.
pub fn persisted_key_fallback(key: Option<&str>) -> Result<Vec<SecretRule>, SecretRuleError> {
	key.map(placeholder_key_rule)
		.transpose()
		.map(Option::into_iter)
		.map(Iterator::collect)
}

/// The upstream private-key block: armor, optional algorithm label, lazy body,
/// matching end armor.
const PEM_PRIVATE_KEY_PATTERN: &str =
	concat!("-----BEGIN [A-Z ]*PRIVATE KEY-----", r"[\s\S]*?", "-----END [A-Z ]*PRIVATE KEY-----");

/// Returns the credential shapes `omp ext publish --scan-secrets` looks for
/// (ADR 0061 S1).
///
/// The first is [`credential_rules`]'s masking pattern, reused verbatim. The
/// rest are the upstream `secrets/patterns.ts` shapes it does not cover: AWS,
/// Google, Slack, npm, Stripe, Hugging Face, `SendGrid`, JWT, Bearer and PEM
/// private keys. There is no generic keyword or entropy rule: a coding agent
/// must still read identifiers like `tokenizer`. Additive: `credential_rules`
/// and its masking behaviour are unchanged.
pub fn publish_scan_patterns() -> Result<Vec<PublishScanPattern>, SecretRuleError> {
	Ok(vec![
		PublishScanPattern::new("Credential", CREDENTIAL_PATTERN, Some("i"), true)?,
		PublishScanPattern::new("AwsAccessKey", "(?:AKIA|ASIA)[A-Z0-9]{16}", None, true)?,
		PublishScanPattern::new("GoogleApiKey", "AIza[A-Za-z0-9_-]{30,}", None, true)?,
		PublishScanPattern::new("SlackToken", "xox[abprs]-[A-Za-z0-9-]{10,}", None, true)?,
		PublishScanPattern::new("NpmToken", "npm_[A-Za-z0-9]{30,}", None, true)?,
		PublishScanPattern::new("StripeKey", "(?:sk|rk)_(?:live|test)_[A-Za-z0-9]{20,}", None, true)?,
		PublishScanPattern::new("StripeWebhookSecret", "whsec_[A-Za-z0-9]{20,}", None, true)?,
		PublishScanPattern::new("HuggingFaceToken", "hf_[A-Za-z0-9]{30,}", None, true)?,
		PublishScanPattern::new(
			"SendGridKey",
			concat!(r"SG\.[A-Za-z0-9_-]{22}", r"\.[A-Za-z0-9_-]{43}"),
			None,
			true,
		)?,
		PublishScanPattern::new(
			"Jwt",
			concat!(r"eyJ[A-Za-z0-9_-]{10,}", r"\.eyJ[A-Za-z0-9_-]{10,}", r"\.[A-Za-z0-9_-]{10,}"),
			None,
			true,
		)?,
		PublishScanPattern::new(
			"BearerToken",
			r"\bBearer [A-Za-z0-9._~+/=-]{20,}",
			Some("i"),
			false,
		)?,
		PublishScanPattern::new("PrivateKey", PEM_PRIVATE_KEY_PATTERN, None, false)?,
	])
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::obfuscator::SecretObfuscator;

	#[test]
	fn builtin_shapes_round_trip_reversibly() {
		for token in [
			"ghp_abcdefghijklmnopqrstuvwxyzABCDEFGHIJ",
			"github_pat_abcdefghijklmnopqrstuvwxyzABCDEFGHIJ",
			"glpat-abcdefghijklmnopqrst",
			"sk-proj-abcdefghijklmnopqrstuvwxyzABCDEFGHIJ",
			"sk-ant-abcdefghijklmnopqrstuvwxyzABCDEFGHIJ",
			"sk-abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUV",
		] {
			let mut obfuscator =
				SecretObfuscator::new(credential_rules().expect("rules"), "K".repeat(43));
			let masked = obfuscator.obfuscate(token);
			assert_ne!(masked, token);
			assert_eq!(obfuscator.deobfuscate(&masked), token);
		}
	}
}
