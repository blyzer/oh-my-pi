//! ADR 0061 S1: the publish-time credential scan set.
//!
//! Token-shaped samples are assembled at run time from a prefix and filler so
//! this file holds no literal that a secret scanner would mistake for a real
//! credential.

use omp_secrets::{
	builtins::{credential_rules, publish_scan_patterns},
	obfuscator::SecretObfuscator,
	rule::{SecretKind, SecretMode},
	scan::{PublishScanPattern, ScanFinding, scan_text},
};

/// The pattern `credential_rules()` has masked with since before S1. Pinned
/// verbatim: S1 is additive, so this text and its behaviour must not move.
const CREDENTIAL_PATTERN_TEXT: &str = concat!(
	"(?:gh[opusr]_[A-Za-z0-9_*]{36,}",
	"|github_pat_[A-Za-z0-9_*]{36,}",
	"|glpat-[A-Za-z0-9_*-]{20,}",
	"|sk-proj-[A-Za-z0-9_*-]{36,}",
	"|sk-ant-[A-Za-z0-9_*-]{36,}",
	"|sk-[A-Za-z0-9_*-]{48,})"
);

const MIXED: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
const UPPER: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

fn mixed(len: usize) -> String {
	MIXED.chars().cycle().take(len).collect()
}

fn upper(len: usize) -> String {
	UPPER.chars().cycle().take(len).collect()
}

fn aws_key() -> String {
	format!("AKIA{}", upper(16))
}

fn pem_block() -> String {
	let begin = ["-----BEGIN ", "RSA ", "PRIVATE KEY-----"].concat();
	let end = ["-----END ", "RSA ", "PRIVATE KEY-----"].concat();
	format!("{begin}\n{}\n{end}", mixed(64))
}

/// Every pattern name the scan set carries, in order. The first is the
/// existing masking shape; the rest are the upstream `patterns.ts` shapes
/// `omp-secrets` did not yet cover.
const EXPECTED_NAMES: [&str; 12] = [
	"Credential",
	"AwsAccessKey",
	"GoogleApiKey",
	"SlackToken",
	"NpmToken",
	"StripeKey",
	"StripeWebhookSecret",
	"HuggingFaceToken",
	"SendGridKey",
	"Jwt",
	"BearerToken",
	"PrivateKey",
];

fn positive_samples(name: &str) -> Vec<String> {
	match name {
		"Credential" => vec![
			format!("ghp_{}", mixed(36)),
			format!("github_pat_{}", mixed(40)),
			format!("glpat-{}", mixed(20)),
			format!("sk-proj-{}", mixed(40)),
			format!("sk-ant-{}", mixed(40)),
			format!("sk-{}", mixed(48)),
		],
		"AwsAccessKey" => vec![aws_key(), format!("ASIA{}", upper(16))],
		"GoogleApiKey" => vec![format!("AIza{}", mixed(35))],
		"SlackToken" => {
			vec![format!("xox{}-{}", "b", mixed(24)), format!("xox{}-{}", "p", mixed(24))]
		},
		"NpmToken" => vec![format!("npm_{}", mixed(36))],
		"StripeKey" => vec![format!("sk_live_{}", mixed(24)), format!("rk_test_{}", mixed(24))],
		"StripeWebhookSecret" => vec![format!("whsec_{}", mixed(32))],
		"HuggingFaceToken" => vec![format!("hf_{}", mixed(34))],
		"SendGridKey" => vec![format!("SG.{}.{}", mixed(22), mixed(43))],
		"Jwt" => vec![format!("eyJ{}.eyJ{}.{}", mixed(20), mixed(20), mixed(24))],
		"BearerToken" => vec![format!("Authorization: Bearer {}", mixed(32))],
		"PrivateKey" => vec![pem_block()],
		other => panic!("no positive sample for pattern {other}"),
	}
}

/// Identifiers a coding agent must still be able to read: no pattern in the
/// set may fire on any of them (upstream: no generic keyword or entropy rule).
const IDENTIFIERS: [&str; 22] = [
	"tokenizer",
	"token_expiry_seconds",
	"AuthorizationHeader",
	"bearer_token_cache",
	"Bearer",
	"Bearer short",
	"skill_registry",
	"task-runner-1",
	"hf_hub_download",
	"npm_config_cache",
	"xoxo",
	"AKIA",
	"AKIAshort",
	"AIzaShort",
	"eyJ",
	"password_hash",
	"SECRET_KEY_BASE",
	"sk-learn",
	"sk_live",
	"whsec",
	"SG.short.token",
	"-----BEGIN CERTIFICATE-----",
];

fn patterns() -> Vec<PublishScanPattern> {
	publish_scan_patterns().expect("the scan patterns compile")
}

#[test]
fn credential_rules_masking_is_unchanged() {
	let rules = credential_rules().expect("rules");
	assert_eq!(rules.len(), 1);
	let rule = &rules[0];
	assert_eq!(rule.content(), CREDENTIAL_PATTERN_TEXT);
	assert_eq!(rule.kind(), SecretKind::Regex);
	assert_eq!(rule.mode(), SecretMode::Obfuscate);
	assert_eq!(rule.friendly_name(), Some("Credential"));
	assert!(rule.boundary_guard());

	let mut obfuscator = SecretObfuscator::new(rules, "K".repeat(43));
	let token = format!("ghp_{}", mixed(36));
	let masked = obfuscator.obfuscate(&format!("token {token} end"));
	assert_ne!(masked, format!("token {token} end"), "a flanked GitHub token is still masked");
	assert_eq!(obfuscator.deobfuscate(&masked), format!("token {token} end"));

	let aws = format!("key {} end", aws_key());
	assert_eq!(obfuscator.obfuscate(&aws), aws, "scan-only shapes never reach masking");

	let starred = format!("*{token}");
	assert_eq!(obfuscator.obfuscate(&starred), starred, "the masking boundary guard is unchanged");
}

#[test]
fn the_scan_set_reuses_the_existing_credential_pattern() {
	let patterns = patterns();
	let first = patterns.first().expect("at least one pattern");
	assert_eq!(first.name(), "Credential");
	let rules = credential_rules().expect("rules");
	assert_eq!(first.source(), rules[0].content());
}

#[test]
fn the_scan_set_covers_the_upstream_shapes_in_order() {
	let names: Vec<&str> = patterns().iter().map(PublishScanPattern::name).collect();
	assert_eq!(names, EXPECTED_NAMES);
}

#[test]
fn each_pattern_matches_a_positive_sample_and_skips_identifiers() {
	for pattern in patterns() {
		for sample in positive_samples(pattern.name()) {
			let text = format!("value = \"{sample}\"\n");
			assert_eq!(
				pattern.find_iter(&text).count(),
				1,
				"{} must match its positive sample exactly once",
				pattern.name()
			);
		}
		for identifier in IDENTIFIERS {
			assert!(
				pattern.find_iter(identifier).next().is_none(),
				"{} must skip the identifier {identifier}",
				pattern.name()
			);
		}
	}
}

#[test]
fn a_token_inside_a_longer_identifier_is_skipped() {
	let aws = aws_key();
	let patterns = patterns();
	for text in [format!("x{aws}"), format!("-{aws}"), format!("{aws}Z"), format!("{aws}_1")] {
		assert!(scan_text(&patterns, &text).is_empty(), "{text} is not an access key");
	}
}

#[test]
fn markdown_emphasis_does_not_hide_a_key() {
	let aws = aws_key();
	let findings = scan_text(&patterns(), &format!("**{aws}**"));
	assert_eq!(findings, vec![ScanFinding { pattern: "AwsAccessKey", line: 1 }]);
}

#[test]
fn findings_carry_the_pattern_and_line_but_never_the_value() {
	let aws = aws_key();
	let text = format!("first\nsecond\nkey = \"{aws}\"\n");
	let findings = scan_text(&patterns(), &text);
	assert_eq!(findings, vec![ScanFinding { pattern: "AwsAccessKey", line: 3 }]);
	let rendered = format!("{findings:?}");
	assert!(!rendered.contains(&aws), "a finding must not echo the credential: {rendered}");
}

#[test]
fn a_multi_line_match_reports_the_line_it_starts_on() {
	let text = format!("a\nb\n{}\nc\n", pem_block());
	let findings = scan_text(&patterns(), &text);
	assert_eq!(findings, vec![ScanFinding { pattern: "PrivateKey", line: 3 }]);
}

#[test]
fn overlapping_matches_report_once_under_the_pattern_that_starts_first() {
	let jwt = format!("eyJ{}.eyJ{}.{}", mixed(20), mixed(20), mixed(24));
	let findings = scan_text(&patterns(), &format!("Authorization: Bearer {jwt}\n"));
	assert_eq!(findings, vec![ScanFinding { pattern: "BearerToken", line: 1 }]);
}

#[test]
fn separate_credentials_on_one_line_each_report() {
	let npm = format!("npm_{}", mixed(36));
	let text = format!("{} {npm}", aws_key());
	let findings = scan_text(&patterns(), &text);
	assert_eq!(findings, vec![ScanFinding { pattern: "AwsAccessKey", line: 1 }, ScanFinding {
		pattern: "NpmToken",
		line:    1,
	},]);
}

#[test]
fn a_long_run_of_credential_alphabet_is_scanned_once() {
	// A rejected match consumes its span, so this stays linear instead of
	// restarting inside the run at every offset.
	let text = format!("x{}", "sk-".repeat(200_000));
	assert!(scan_text(&patterns(), &text).is_empty());
}
