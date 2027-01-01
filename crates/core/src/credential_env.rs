//! Which environment variables hold credentials, by name.
//!
//! omp's own environment can hold provider API keys. This is the broad list,
//! for a child that needs no credential at all: omp's helpers and the browser.
//! A program that acts for the user gets the user's credentials; `omp-envd`
//! decides there which ones are omp's alone.

use std::{env, ffi::OsStr, process::Command};

/// Words that mark a variable as a secret. A name is split at its underscores
/// and a whole word must match, or end in one of [`SECRET_ENDINGS`], so
/// `TOKENIZERS_PARALLELISM` is no secret.
const SECRET_WORDS: &[&str] = &[
	"APIKEY",
	"CREDENTIAL",
	"CREDENTIALS",
	"KEY",
	"PASSPHRASE",
	"PASSWD",
	"PASSWORD",
	"PAT",
	"PGPASSWORD",
	"SECRET",
	"SECRETS",
	"SSHPASS",
	"TOKEN",
];

/// Endings that mark a word as a secret when it is glued to another one, as in
/// `GHTOKEN` or `CLIENTSECRET`. `KEY` is not one of them: `MONKEY` is no
/// secret.
const SECRET_ENDINGS: &[&str] = &["APIKEY", "PASSWD", "PASSWORD", "SECRET", "TOKEN"];

/// Names that hold a secret word but no secret. The desktop hands a program
/// `XDG_ACTIVATION_TOKEN` so that its first window may take the focus.
const PUBLIC_NAMES: &[&str] = &["XDG_ACTIVATION_TOKEN"];

/// Provider credentials that omp reads whose names hold no secret word.
///
/// `every_catalog_credential_variable_is_on_the_broad_list` in `omp-envd` fails
/// when the bundled catalog gains one that is missing here.
const PROVIDER_CREDENTIAL_NAMES: &[&str] = &["OMP_PERPLEXITY_COOKIE", "OMP_SEARXNG_USERNAME"];

/// Whether `name` looks like a secret by its name alone.
#[must_use]
pub fn is_secret_name(name: &OsStr) -> bool {
	let upper = name.to_string_lossy().to_ascii_uppercase();
	!PUBLIC_NAMES.contains(&upper.as_str())
		&& upper.split('_').any(|word| {
			SECRET_WORDS.contains(&word) || SECRET_ENDINGS.iter().any(|ending| word.ends_with(ending))
		})
}

/// Whether `name` holds a credential: it looks like a secret, or omp reads a
/// provider credential from it.
#[must_use]
pub fn is_credential_name(name: &OsStr) -> bool {
	is_secret_name(name)
		|| PROVIDER_CREDENTIAL_NAMES
			.iter()
			.any(|credential| name.eq_ignore_ascii_case(credential))
}

/// Keeps every credential of this process out of the child that `command`
/// starts, and lets it inherit the rest.
///
/// Call it before setting the child's own entries: a later [`Command::env`] for
/// the same name wins.
pub fn withhold_credentials(command: &mut Command) {
	for (name, _) in env::vars_os() {
		if is_credential_name(&name) {
			command.env_remove(name);
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn whole_words_and_glued_endings_make_a_credential() {
		for name in [
			"PATH",
			"JAVA_HOME",
			"HTTPS_PROXY",
			"no_proxy",
			"HF_HOME",
			"AWS_REGION",
			"SSH_AUTH_SOCK",
			"XAUTHORITY",
			"TOKENIZERS_PARALLELISM",
			"XDG_ACTIVATION_TOKEN",
			"KEYBOARD_LAYOUT",
			"MONKEY",
		] {
			assert!(!is_credential_name(OsStr::new(name)), "{name}");
		}
		for name in [
			"OPENAI_API_KEY",
			"OPENAI_KEY",
			"OPENAI_APIKEY",
			"GITHUB_PAT",
			"github_token",
			"AWS_ACCESS_KEY_ID",
			"DATABASE_PASSWORD",
			"PGPASSWORD",
			"GOOGLE_APPLICATION_CREDENTIALS",
			"omp_perplexity_cookie",
			"GHTOKEN",
			"CLIENTSECRET",
			"npm_config__authToken",
		] {
			assert!(is_credential_name(OsStr::new(name)), "{name}");
		}
	}
}
