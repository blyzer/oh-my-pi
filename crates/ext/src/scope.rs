//! Scoped capability grants (ADR 0076 S1).
//!
//! `capabilities` in a manifest stays a list of plain names. A capability whose
//! vocabulary has a natural scope narrows itself in the optional `[scopes]`
//! table:
//!
//! ```toml
//! capabilities = ["env.exec", "env.net", "env.blob"]
//!
//! [scopes]
//! "env.exec" = ["git", "gh"]
//! "env.net" = ["api.github.com:443"]
//! ```
//!
//! Plain names keep their meaning for every existing reader, so a host that
//! knows nothing of scopes still sees `env.exec` and `env.net`. Scopes ride
//! beside them and are read by the digest, the grant request check and the
//! consent display.
//!
//! # Grant atoms
//!
//! What an operator consents to, and what the capability digest hashes, is a
//! set of *atoms*. An unscoped capability is its bare name (`env.exec`). A
//! scoped one is one atom per entry (`env.exec=git`, `env.exec=gh`). A bare
//! name therefore reads as an unscoped grant of that name, which is the read
//! path for every plain-name grant written before scopes existed: a manifest
//! with no `[scopes]` table hashes to the digest it always had.
//!
//! Capability names cannot contain `=`, so an atom with a scope never collides
//! with a name.
//!
//! # Vocabulary (ADR 0076 D2)
//!
//! | Capability | Entries |
//! |---|---|
//! | `env.exec` | program names, never paths or shell strings |
//! | `env.net` | `host` or `host:port`, lowercase, no wildcards |
//! | `env.fs.read`, `env.doc.read` | workspace-relative globs naming what may be read |
//! | `env.fs.write`, `env.doc.write` | workspace-relative globs naming what may be modified |
//!
//! Every other name stays a plain name and refuses a scope.
//!
//! # Enforcement (ADR 0076 S2)
//!
//! [`ScopeGrants`] is what the environment holds for a host: the entries each
//! scoped capability was narrowed to. It rides beside the plain-name grants and
//! answers two questions for the DATA gate. [`ScopeGrants::check_url`] asks
//! whether a request may reach a host and port; it is asked for the first URL
//! and again for every redirect hop. [`ScopeGrants::check_script`] asks whether
//! a script is one direct invocation of a program the scope names. An `exec`
//! scope is authorization by program name and nothing stronger: it does not
//! confine what the named program runs on its own (ADR 0076 item 8).
//!
//! A capability with no entry list in a [`ScopeGrants`] is unscoped, which is
//! what every plain-name grant always meant, so a host that holds no scopes
//! behaves exactly as before.

use std::collections::{BTreeMap, BTreeSet};

use omp_core::Str;

/// Most entries one capability may list in its scope.
pub const MAX_SCOPE_ENTRIES: usize = 64;

/// Longest accepted scope entry, in bytes.
pub const MAX_SCOPE_ENTRY_BYTES: usize = 256;

/// The network capability that has no scope vocabulary yet (ADR 0076 S0, O9).
const NET_FETCH: &str = "env.net.fetch";

/// A refused scope declaration.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ScopeError {
	/// The capability has no natural scope, so it stays a plain name.
	#[error("`{capability}` has no natural scope; declare it as a plain name")]
	NotScopable {
		/// The capability that was given a scope.
		capability: Str,
	},
	/// The scope names a capability the same table does not declare.
	#[error("`{capability}` has a scope but is not in `capabilities`")]
	Undeclared {
		/// The capability that was given a scope.
		capability: Str,
	},
	/// The scope lists nothing, which would read as either "nothing" or
	/// "everything".
	#[error("`{capability}` has an empty scope; leave it out to declare the capability unscoped")]
	Empty {
		/// The capability with the empty list.
		capability: Str,
	},
	/// The scope lists more than [`MAX_SCOPE_ENTRIES`] entries.
	#[error("`{capability}` lists {count} scope entries; the limit is {}", MAX_SCOPE_ENTRIES)]
	TooMany {
		/// The capability with the long list.
		capability: Str,
		/// Number of entries listed.
		count:      usize,
	},
	/// One entry is outside the capability's vocabulary.
	#[error("`{capability}` scope entry {entry:?} {reason}")]
	Entry {
		/// The capability whose scope holds the entry.
		capability: Str,
		/// The entry, as written.
		entry:      Str,
		/// Why the entry was refused.
		reason:     &'static str,
	},
	/// One entry is listed twice.
	#[error("`{capability}` lists scope entry {entry:?} more than once")]
	Duplicate {
		/// The capability whose scope repeats the entry.
		capability: Str,
		/// The repeated entry.
		entry:      Str,
	},
}

/// The vocabulary a scoped capability's entries are written in.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScopeKind {
	/// `env.exec`: program names.
	Program,
	/// `env.net`: `host` or `host:port`.
	Host,
	/// `env.fs.read` and `env.doc.read`: workspace-relative globs.
	ReadGlob,
	/// `env.fs.write` and `env.doc.write`: workspace-relative globs.
	WriteGlob,
}

impl ScopeKind {
	/// The vocabulary of `capability`, or `None` for a name with no natural
	/// scope.
	pub fn of(capability: &str) -> Option<Self> {
		match capability {
			"env.exec" => Some(Self::Program),
			"env.net" => Some(Self::Host),
			"env.fs.read" | "env.doc.read" => Some(Self::ReadGlob),
			"env.fs.write" | "env.doc.write" => Some(Self::WriteGlob),
			_ => None,
		}
	}

	/// Checks one entry against this vocabulary.
	///
	/// The error is the reason, written to follow the quoted entry.
	pub fn check(self, entry: &str) -> Result<(), &'static str> {
		if entry.is_empty() {
			return Err("is empty");
		}
		if entry.len() > MAX_SCOPE_ENTRY_BYTES {
			return Err("is too long");
		}
		match self {
			Self::Program => check_program(entry),
			Self::Host => check_host(entry),
			Self::ReadGlob | Self::WriteGlob => check_glob(entry),
		}
	}

	const fn unscoped_text(self) -> &'static str {
		match self {
			Self::Program => {
				"run any program (unscoped: deprecated, scope it in [scopes]; ADR 0076 O2)"
			},
			Self::Host => "reach any host (unscoped: deprecated, scope it in [scopes]; ADR 0076 O2)",
			Self::ReadGlob => "read any file in the workspace",
			Self::WriteGlob => "modify any file in the workspace",
		}
	}

	const fn scoped_verb(self) -> &'static str {
		match self {
			Self::Program => "run",
			Self::Host => "reach",
			Self::ReadGlob => "read files matching",
			Self::WriteGlob => "modify files matching",
		}
	}
}

/// A program name: no path, no shell string, no option lookalike.
fn check_program(entry: &str) -> Result<(), &'static str> {
	if entry.starts_with('-') {
		return Err("must not start with `-`");
	}
	if entry.bytes().all(|byte| byte == b'.') {
		return Err("is not a program name");
	}
	let name_bytes = entry
		.bytes()
		.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'+' | b'-'));
	if !name_bytes {
		return Err("is not a program name; use only [A-Za-z0-9._+-], not a path or a shell string");
	}
	if INTERPRETERS.contains(&entry) {
		return Err(
			"is an interpreter or shell builtin, which runs any text; scope the program it runs",
		);
	}
	Ok(())
}

/// Names no `env.exec` scope may grant: an interpreter or shell builtin runs
/// any text, so naming one defeats the program check (ADR 0076 C1.5). The list
/// is the council's; `python` and `node` are not on it (ADR 0076 residuals).
const INTERPRETERS: &[&str] = &["eval", "sh", "bash", "env", "xargs", "exec", "command"];

/// `host` or `host:port`: lowercase dot-separated labels, a canonical port.
fn check_host(entry: &str) -> Result<(), &'static str> {
	let (host, port) = match entry.split_once(':') {
		Some((host, port)) => (host, Some(port)),
		None => (entry, None),
	};
	if let Some(port) = port {
		let canonical = !port.is_empty()
			&& !port.starts_with('0')
			&& port.bytes().all(|byte| byte.is_ascii_digit())
			&& port.parse::<u16>().is_ok();
		if !canonical {
			return Err("has a port that is not a plain number from 1 to 65535");
		}
	}
	if host.len() > 253 {
		return Err("has a host name that is too long");
	}
	let labels_ok = host.split('.').all(|label| {
		!label.is_empty()
			&& label.len() <= 63
			&& !label.starts_with('-')
			&& !label.ends_with('-')
			&& label
				.bytes()
				.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
	});
	if labels_ok {
		Ok(())
	} else {
		Err("is not a host name; use lowercase dot-separated labels of [a-z0-9-], no wildcard")
	}
}

/// A workspace-relative glob that cannot leave the workspace.
fn check_glob(entry: &str) -> Result<(), &'static str> {
	let charset_ok = entry.bytes().all(|byte| {
		byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'+' | b'-' | b'/' | b'*' | b'?')
	});
	if !charset_ok {
		return Err("has a character outside [A-Za-z0-9._+-/*?]");
	}
	if entry
		.split('/')
		.any(|segment| segment.is_empty() || segment == "." || segment == "..")
	{
		return Err("must be a workspace-relative path with no empty, `.` or `..` segment");
	}
	Ok(())
}

/// The atom for one entry of a scoped capability.
pub fn atom(capability: &str, entry: &str) -> Str {
	Str::from(format!("{capability}={entry}"))
}

/// Splits a grant atom into its capability name and, when scoped, its entry.
///
/// A bare name reads as an unscoped grant of that name, so every plain-name
/// grant keeps working through this one function.
pub fn split_atom(atom: &str) -> (&str, Option<&str>) {
	match atom.split_once('=') {
		Some((capability, entry)) => (capability, Some(entry)),
		None => (atom, None),
	}
}

/// Whether `atom` carries a scope entry.
pub fn is_scoped_atom(atom: &str) -> bool {
	atom.contains('=')
}

/// What a manifest declares for one capability name.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CapabilityScope {
	/// Declared by name alone: the whole capability.
	Unscoped,
	/// Declared for exactly these entries.
	Scoped(BTreeSet<Str>),
}

impl CapabilityScope {
	/// Folds in another declaration of the same capability.
	///
	/// Two scoped declarations union their entries. An unscoped declaration
	/// dominates, because it already covers everything a scope could name.
	fn absorb(&mut self, other: Self) {
		match (&mut *self, other) {
			(Self::Scoped(mine), Self::Scoped(theirs)) => mine.extend(theirs),
			(declared, _) => *declared = Self::Unscoped,
		}
	}
}

/// How prominently the consent display must show a line.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConsentTier {
	/// A name with no natural scope: the grant is the name.
	Plain,
	/// A capability narrowed to listed entries.
	Scoped,
	/// A capability that has a natural scope, declared without one. It is
	/// shown in its own highlighted tier (`docs/py/14-deploy.md`, `net = true`).
	Unscoped,
}

/// One line of the consent display.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConsentLine {
	/// The capability the line describes.
	pub capability: Str,
	/// How prominently to show it.
	pub tier:       ConsentTier,
	/// What the operator is told, without markup.
	pub text:       String,
}

/// Every capability a manifest projection declares, with its scope.
///
/// Built from the base table and each selected feature, so it is what the
/// operator consents to for one concrete feature selection.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DeclaredCapabilities(BTreeMap<Str, CapabilityScope>);

impl DeclaredCapabilities {
	/// Folds in one table's `capabilities` and `[scopes]`.
	///
	/// A scope must name a capability the same table declares, belong to a
	/// scopable name, and hold between one and [`MAX_SCOPE_ENTRIES`] unique
	/// entries of that name's vocabulary. A capability declared again by another
	/// table is merged: entries union, and an unscoped declaration wins.
	pub fn declare(
		&mut self,
		capabilities: &[Str],
		scopes: &BTreeMap<Str, Vec<Str>>,
	) -> Result<(), ScopeError> {
		for (capability, entries) in scopes {
			if !capabilities.contains(capability) {
				return Err(ScopeError::Undeclared { capability: capability.clone() });
			}
			let Some(kind) = ScopeKind::of(capability) else {
				return Err(ScopeError::NotScopable { capability: capability.clone() });
			};
			if entries.is_empty() {
				return Err(ScopeError::Empty { capability: capability.clone() });
			}
			if entries.len() > MAX_SCOPE_ENTRIES {
				return Err(ScopeError::TooMany {
					capability: capability.clone(),
					count:      entries.len(),
				});
			}
			let mut seen = BTreeSet::new();
			for entry in entries {
				kind.check(entry).map_err(|reason| ScopeError::Entry {
					capability: capability.clone(),
					entry: entry.clone(),
					reason,
				})?;
				if !seen.insert(entry) {
					return Err(ScopeError::Duplicate {
						capability: capability.clone(),
						entry:      entry.clone(),
					});
				}
			}
		}
		for capability in capabilities {
			let scope = scopes
				.get(capability)
				.map_or(CapabilityScope::Unscoped, |entries| {
					CapabilityScope::Scoped(entries.iter().cloned().collect())
				});
			self
				.0
				.entry(capability.clone())
				.and_modify(|declared| declared.absorb(scope.clone()))
				.or_insert(scope);
		}
		Ok(())
	}

	/// The grant atoms: the bare name of an unscoped capability, one
	/// `name=entry` per entry of a scoped one.
	///
	/// This is the set the capability digest hashes and a grant request must
	/// match.
	pub fn atoms(&self) -> BTreeSet<Str> {
		let mut atoms = BTreeSet::new();
		for (capability, scope) in &self.0 {
			match scope {
				CapabilityScope::Unscoped => {
					atoms.insert(capability.clone());
				},
				CapabilityScope::Scoped(entries) => {
					atoms.extend(entries.iter().map(|entry| atom(capability, entry)));
				},
			}
		}
		atoms
	}

	/// Whether any capability is narrowed to entries.
	///
	/// A blanket consent (`*`, `--yes`) never covers such a manifest.
	pub fn has_scoped(&self) -> bool {
		self
			.0
			.values()
			.any(|scope| matches!(scope, CapabilityScope::Scoped(_)))
	}

	/// The consent display: one line per capability, ordered by name.
	///
	/// A scoped capability lists its entries ("run: `gh`, `git`"). A scopable
	/// capability declared without a scope says it covers everything and sits in
	/// its own tier. A name with no natural scope says that no scope applies.
	pub fn consent_lines(&self) -> Vec<ConsentLine> {
		self
			.0
			.iter()
			.map(|(capability, scope)| {
				let (tier, text) = match (ScopeKind::of(capability), scope) {
					// `env.net.fetch` is not a DATA grant. It marks reads of the extension's URL
					// schemes as fetches; a request still needs `env.net` (ADR 0076 O9). The line
					// stays in the highlighted tier and never reads as "no scope applies".
					(None, _) if capability.as_str() == NET_FETCH => (
						ConsentTier::Unscoped,
						format!(
							"`{capability}`: marks reads of this extension's URL schemes as network \
							 fetches; requests need `env.net` and obey its scope"
						),
					),
					// `env.process` has no scope vocabulary, but the processes it starts run the
					// scripts `env.exec` governs, so the line names that dependency (ADR 0076 C1.3).
					(None, _) if capability.as_str() == PROCESS => (
						ConsentTier::Unscoped,
						format!(
							"`{capability}`: starts named processes; needs `env.exec` and obeys its scope"
						),
					),
					(None, _) => (ConsentTier::Plain, format!("`{capability}`: no scope applies")),
					(Some(kind), CapabilityScope::Unscoped) => {
						(ConsentTier::Unscoped, kind.unscoped_text().to_owned())
					},
					(Some(kind), CapabilityScope::Scoped(entries)) => {
						let list = entries
							.iter()
							.map(|entry| format!("`{entry}`"))
							.collect::<Vec<_>>()
							.join(", ");
						(ConsentTier::Scoped, format!("{}: {list}", kind.scoped_verb()))
					},
				};
				ConsentLine { capability: capability.clone(), tier, text }
			})
			.collect()
	}
}

/// The entry lists a host's grants narrow capabilities to (ADR 0076 S2).
///
/// Built from the manifest ceiling. A capability absent here is unscoped and
/// grants what its name always granted, so a host that holds no scopes behaves
/// as it did before S2.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ScopeGrants(BTreeMap<Str, BTreeSet<Str>>);

/// A request the scope refuses. Its text says what was refused and never
/// carries the URL's path or credentials.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ScopeRefusal {
	/// The request's host and port are outside the `env.net` scope.
	#[error("network endpoint {endpoint} is outside the granted env.net scope")]
	Endpoint {
		/// `host` or `host:port`, as the request names it.
		endpoint: String,
	},
	/// The script is not one direct invocation of a granted program.
	#[error("script is not a direct invocation of a program in the granted env.exec scope")]
	Program,
}

const NET: &str = "env.net";
const EXEC: &str = "env.exec";
const PROCESS: &str = "env.process";

impl ScopeGrants {
	/// The scopes a manifest declares: one entry list per scoped capability.
	pub fn from_declared(declared: &DeclaredCapabilities) -> Self {
		Self(
			declared
				.0
				.iter()
				.filter_map(|(capability, scope)| match scope {
					CapabilityScope::Scoped(entries) => Some((capability.clone(), entries.clone())),
					CapabilityScope::Unscoped => None,
				})
				.collect(),
		)
	}

	/// Whether `capability` is narrowed to entries here.
	pub fn is_scoped(&self, capability: &str) -> bool {
		self.0.contains_key(capability)
	}

	/// Checks that a request to `url` may reach its host and port.
	///
	/// Without an `env.net` scope every endpoint is reachable, as before. With
	/// one, a `host` entry covers that host on any port and a `host:port` entry
	/// covers that port only. A URL whose port is unknown is refused, and so is
	/// an IPv6 literal, which no entry can name.
	///
	/// # Errors
	///
	/// Returns [`ScopeRefusal::Endpoint`] when no entry covers the URL.
	pub fn check_url(&self, url: &url::Url) -> Result<(), ScopeRefusal> {
		let Some(entries) = self.0.get(NET) else {
			return Ok(());
		};
		let host = url.host_str().unwrap_or_default();
		let port = url.port_or_known_default();
		let allowed = entries.iter().any(|entry| match entry.split_once(':') {
			Some((entry_host, entry_port)) => {
				entry_host == host
					&& port.is_some_and(|port| entry_port.parse::<u16>().ok() == Some(port))
			},
			None => entry.as_str() == host && port.is_some(),
		});
		if allowed {
			Ok(())
		} else {
			let endpoint = match port {
				Some(port) => format!("{host}:{port}"),
				None => host.to_owned(),
			};
			Err(ScopeRefusal::Endpoint { endpoint })
		}
	}

	/// Checks that `script` is one direct invocation of a granted program.
	///
	/// This is authorization by program name and nothing stronger: the named
	/// program may run whatever it likes (ADR 0076 item 8).
	///
	/// # Errors
	///
	/// Returns [`ScopeRefusal::Program`] when the script is not a direct
	/// invocation or its program is not granted.
	pub fn check_script(&self, script: &str) -> Result<(), ScopeRefusal> {
		let Some(entries) = self.0.get(EXEC) else {
			return Ok(());
		};
		match direct_program(script) {
			Some(program)
				if entries
					.iter()
					.any(|entry| entry.as_str() == program.as_str()) =>
			{
				Ok(())
			},
			_ => Err(ScopeRefusal::Program),
		}
	}
}

/// The program a script invokes, when the script is exactly one direct
/// invocation.
///
/// A direct invocation is blank-separated words, each a run of bare-safe
/// characters, single-quoted text, or double-quoted text with no expansion.
/// Operators, redirections, substitutions, globs, comments, backslashes and
/// newlines outside quotes make it something else, so it returns `None`.
/// Single-quoted text may contain newlines, which the shell takes literally.
pub fn direct_program(script: &str) -> Option<Str> {
	let mut words = Vec::new();
	let mut word: Option<String> = None;
	let mut chars = script.chars();
	while let Some(next) = chars.next() {
		match next {
			' ' | '\t' => {
				if let Some(done) = word.take() {
					words.push(done);
				}
			},
			'\'' => {
				let mut quoted = String::new();
				loop {
					match chars.next()? {
						'\'' => break,
						other => quoted.push(other),
					}
				}
				word.get_or_insert_with(String::new).push_str(&quoted);
			},
			'"' => {
				let mut quoted = String::new();
				loop {
					match chars.next()? {
						'"' => break,
						'$' | '`' | '\\' | '!' => return None,
						other => quoted.push(other),
					}
				}
				word.get_or_insert_with(String::new).push_str(&quoted);
			},
			c if is_bare(c) => word.get_or_insert_with(String::new).push(c),
			_ => return None,
		}
	}
	if let Some(done) = word.take() {
		words.push(done);
	}
	words.into_iter().next().map(Str::from)
}

/// Characters a shell passes through unchanged outside quotes.
const fn is_bare(c: char) -> bool {
	c.is_ascii_alphanumeric()
		|| matches!(c, '.' | '_' | '/' | '-' | '+' | ',' | ':' | '@' | '%' | '=')
}

#[cfg(test)]
mod tests {
	use super::*;

	fn names(items: &[&str]) -> Vec<Str> {
		items.iter().map(|item| Str::new(*item)).collect()
	}

	fn scopes(items: &[(&str, &[&str])]) -> BTreeMap<Str, Vec<Str>> {
		items
			.iter()
			.map(|(name, entries)| (Str::new(*name), names(entries)))
			.collect()
	}

	fn declared(capabilities: &[&str], table: &[(&str, &[&str])]) -> DeclaredCapabilities {
		let mut declared = DeclaredCapabilities::default();
		declared
			.declare(&names(capabilities), &scopes(table))
			.expect("the declaration is valid");
		declared
	}

	fn atoms_of(declared: &DeclaredCapabilities) -> Vec<String> {
		declared
			.atoms()
			.iter()
			.map(|atom| atom.as_str().to_owned())
			.collect()
	}

	#[test]
	fn net_fetch_says_it_needs_env_net_and_never_claims_any_host() {
		let lines = declared(&["env.net.fetch"], &[]).consent_lines();
		assert_eq!(lines.len(), 1);
		assert_eq!(lines[0].tier, ConsentTier::Unscoped);
		assert!(lines[0].text.contains("need `env.net` and obey its scope"), "{}", lines[0].text);
		assert!(!lines[0].text.contains("any host"), "{}", lines[0].text);
		assert!(!lines[0].text.contains("no scope applies"), "{}", lines[0].text);
	}

	#[test]
	fn net_fetch_beside_a_scoped_env_net_does_not_contradict_the_scope() {
		let lines =
			declared(&["env.net", "env.net.fetch"], &[("env.net", &["app.buildbuddy.io:443"])])
				.consent_lines();
		let texts = lines
			.iter()
			.map(|line| line.text.as_str())
			.collect::<Vec<_>>();
		assert_eq!(texts.len(), 2);
		assert!(
			texts
				.iter()
				.any(|text| text.contains("`app.buildbuddy.io:443`")),
			"{texts:?}"
		);
		assert!(texts.iter().all(|text| !text.contains("any host")), "{texts:?}");
	}

	#[test]
	fn only_the_six_vocabulary_names_take_a_scope() {
		for name in
			["env.exec", "env.net", "env.fs.read", "env.fs.write", "env.doc.read", "env.doc.write"]
		{
			assert!(ScopeKind::of(name).is_some(), "{name} should take a scope");
		}
		for name in [
			"env.blob",
			"env.search",
			"env.process",
			"env.lsp",
			"env.dap.read",
			"env.net.fetch",
			"ui.slots",
		] {
			assert_eq!(ScopeKind::of(name), None, "{name} should stay a plain name");
		}
	}

	#[test]
	fn a_program_scope_names_programs_and_nothing_else() {
		for good in ["git", "gh", "acme-index", "g++", "python3.12", "Rscript"] {
			assert_eq!(ScopeKind::Program.check(good), Ok(()), "{good}");
		}
		for bad in ["", "-rf", "/bin/git", "./git", "git status", "..", ".", "a;b", "a=b", "a,b"] {
			assert!(ScopeKind::Program.check(bad).is_err(), "{bad:?} should be refused");
		}
	}

	#[test]
	fn a_host_scope_is_a_lowercase_host_with_an_optional_plain_port() {
		for good in
			["api.github.com", "api.github.com:443", "localhost:8080", "127.0.0.1", "a-b.example"]
		{
			assert_eq!(ScopeKind::Host.check(good), Ok(()), "{good}");
		}
		for bad in [
			"",
			"API.github.com",
			"a..b",
			".a.com",
			"a.com.",
			"-a.com",
			"a-.com",
			"a.com:",
			"a.com:0",
			"a.com:00443",
			"a.com:65536",
			"a.com:1:2",
			"a.com:+1",
			"*.a.com",
			"[::1]:80",
			"http://a.com",
			"a.com/x",
			"a b.com",
		] {
			assert!(ScopeKind::Host.check(bad).is_err(), "{bad:?} should be refused");
		}
	}

	#[test]
	fn a_glob_scope_stays_inside_the_workspace() {
		for kind in [ScopeKind::ReadGlob, ScopeKind::WriteGlob] {
			for good in ["docs/**", "**/*.md", "specs/?/x.md", "a-b/c_d.txt", ".omp/specs/**"] {
				assert_eq!(kind.check(good), Ok(()), "{good}");
			}
			for bad in [
				"",
				"/etc/**",
				"../x",
				"docs/../x",
				"./x",
				"docs//x",
				"docs/",
				"a b",
				"C:/x",
				"docs\\x",
				"{a,b}",
				"a=b",
				"a,b",
				"a;b",
			] {
				assert!(kind.check(bad).is_err(), "{bad:?} should be refused");
			}
		}
	}

	#[test]
	fn an_oversized_entry_is_refused() {
		let long = "a".repeat(MAX_SCOPE_ENTRY_BYTES + 1);
		assert_eq!(ScopeKind::Program.check(&long), Err("is too long"));
		assert_eq!(ScopeKind::Program.check(&long[..MAX_SCOPE_ENTRY_BYTES]), Ok(()));
	}

	#[test]
	fn unscoped_capabilities_are_their_bare_names() {
		let declared = declared(&["env.exec", "env.blob"], &[]);
		assert_eq!(atoms_of(&declared), ["env.blob", "env.exec"]);
		assert!(!declared.has_scoped());
	}

	#[test]
	fn a_scoped_capability_is_one_atom_per_entry_and_loses_its_bare_name() {
		let declared = declared(&["env.exec", "env.blob"], &[("env.exec", &["git", "gh"])]);
		assert_eq!(atoms_of(&declared), ["env.blob", "env.exec=gh", "env.exec=git"]);
		assert!(declared.has_scoped());
	}

	#[test]
	fn the_scoped_declaration_of_one_table_is_checked_against_that_table() {
		let refused = |capabilities: &[&str], table: &[(&str, &[&str])]| {
			DeclaredCapabilities::default()
				.declare(&names(capabilities), &scopes(table))
				.expect_err("the declaration is invalid")
		};
		assert_eq!(refused(&["env.blob"], &[("env.blob", &["x"])]), ScopeError::NotScopable {
			capability: Str::new("env.blob"),
		});
		assert_eq!(refused(&["env.blob"], &[("env.exec", &["git"])]), ScopeError::Undeclared {
			capability: Str::new("env.exec"),
		});
		assert_eq!(refused(&["env.exec"], &[("env.exec", &[])]), ScopeError::Empty {
			capability: Str::new("env.exec"),
		});
		assert_eq!(refused(&["env.exec"], &[("env.exec", &["git", "git"])]), ScopeError::Duplicate {
			capability: Str::new("env.exec"),
			entry:      Str::new("git"),
		});
		assert!(matches!(
			refused(&["env.exec"], &[("env.exec", &["/bin/git"])]),
			ScopeError::Entry { .. }
		));
		let many = (0..=MAX_SCOPE_ENTRIES)
			.map(|index| format!("p{index}"))
			.collect::<Vec<_>>();
		let many = many.iter().map(String::as_str).collect::<Vec<_>>();
		assert_eq!(refused(&["env.exec"], &[("env.exec", many.as_slice())]), ScopeError::TooMany {
			capability: Str::new("env.exec"),
			count:      MAX_SCOPE_ENTRIES + 1,
		});
	}

	#[test]
	fn a_refused_declaration_leaves_the_set_unchanged() {
		let mut declared = declared(&["env.blob"], &[]);
		let before = declared.clone();
		declared
			.declare(&names(&["env.exec", "env.blob"]), &scopes(&[("env.exec", &["/bin/git"])]))
			.expect_err("the entry is not a program name");
		assert_eq!(declared, before);
	}

	#[test]
	fn two_scoped_declarations_union_and_an_unscoped_one_wins() {
		let mut declared = declared(&["env.exec"], &[("env.exec", &["git"])]);
		declared
			.declare(&names(&["env.exec"]), &scopes(&[("env.exec", &["make"])]))
			.expect("a second scoped declaration");
		assert_eq!(atoms_of(&declared), ["env.exec=git", "env.exec=make"]);
		declared
			.declare(&names(&["env.exec"]), &BTreeMap::new())
			.expect("an unscoped declaration");
		assert_eq!(atoms_of(&declared), ["env.exec"]);
		assert!(!declared.has_scoped());
		declared
			.declare(&names(&["env.exec"]), &scopes(&[("env.exec", &["git"])]))
			.expect("a scoped declaration after an unscoped one");
		assert_eq!(atoms_of(&declared), ["env.exec"], "unscoped stays the broader declaration");
	}

	#[test]
	fn a_bare_name_reads_as_an_unscoped_grant_of_that_name() {
		assert_eq!(split_atom("env.exec"), ("env.exec", None));
		assert_eq!(split_atom("env.net=api.github.com:443"), ("env.net", Some("api.github.com:443")));
		assert!(!is_scoped_atom("env.exec"));
		assert!(is_scoped_atom("env.exec=git"));
		assert_eq!(atom("env.exec", "git").as_str(), "env.exec=git");
	}

	#[test]
	fn the_consent_display_tells_unscoped_from_scoped_from_plain() {
		let declared =
			declared(&["env.exec", "env.net", "env.fs.read", "env.fs.write", "env.blob"], &[
				("env.exec", &["git", "gh"]),
				("env.fs.write", &["docs/**"]),
			]);
		let lines = declared
			.consent_lines()
			.into_iter()
			.map(|line| (line.capability.to_string(), line.tier, line.text))
			.collect::<Vec<_>>();
		assert_eq!(lines, [
			("env.blob".to_owned(), ConsentTier::Plain, "`env.blob`: no scope applies".to_owned()),
			("env.exec".to_owned(), ConsentTier::Scoped, "run: `gh`, `git`".to_owned()),
			(
				"env.fs.read".to_owned(),
				ConsentTier::Unscoped,
				"read any file in the workspace".to_owned()
			),
			(
				"env.fs.write".to_owned(),
				ConsentTier::Scoped,
				"modify files matching: `docs/**`".to_owned()
			),
			(
				"env.net".to_owned(),
				ConsentTier::Unscoped,
				"reach any host (unscoped: deprecated, scope it in [scopes]; ADR 0076 O2)".to_owned()
			),
		]);
	}

	#[test]
	fn an_unscoped_capability_never_renders_like_a_scoped_one() {
		let unscoped = declared(&["env.exec"], &[]).consent_lines();
		let scoped = declared(&["env.exec"], &[("env.exec", &["git"])]).consent_lines();
		assert_ne!(unscoped[0].tier, scoped[0].tier);
		assert_ne!(unscoped[0].text, scoped[0].text);
		assert_eq!(
			unscoped[0].text,
			"run any program (unscoped: deprecated, scope it in [scopes]; ADR 0076 O2)"
		);
	}

	#[test]
	fn env_process_consent_line_names_the_exec_dependency() {
		let lines = declared(&["env.process"], &[]).consent_lines();
		assert_eq!(lines[0].tier, ConsentTier::Unscoped);
		assert!(lines[0].text.contains("`env.exec`"), "{}", lines[0].text);
		assert!(!lines[0].text.contains("no scope applies"), "{}", lines[0].text);
	}

	#[test]
	fn a_program_scope_refuses_an_interpreter_or_builtin_name() {
		for name in ["eval", "sh", "bash", "env", "xargs", "exec", "command"] {
			let mut declared = DeclaredCapabilities::default();
			let result = declared.declare(&names(&["env.exec"]), &scopes(&[("env.exec", &[name])]));
			assert!(matches!(result, Err(ScopeError::Entry { .. })), "{name}: {result:?}");
		}
		let mut declared = DeclaredCapabilities::default();
		declared
			.declare(&names(&["env.exec"]), &scopes(&[("env.exec", &["git"])]))
			.expect("git is a program");
	}

	fn url(text: &str) -> url::Url {
		url::Url::parse(text).expect("a valid URL")
	}

	#[test]
	fn an_unscoped_net_grant_reaches_every_endpoint() {
		let grants = ScopeGrants::from_declared(&declared(&["env.net"], &[]));
		assert!(!grants.is_scoped("env.net"));
		assert!(grants.check_url(&url("https://evil.example/")).is_ok());
	}

	#[test]
	fn a_host_entry_covers_any_port_and_a_host_port_entry_covers_that_port_only() {
		let grants = ScopeGrants::from_declared(&declared(&["env.net"], &[("env.net", &[
			"api.github.com",
			"127.0.0.1:8443",
		])]));
		assert!(grants.is_scoped("env.net"));
		assert!(
			grants
				.check_url(&url("https://api.github.com/repos"))
				.is_ok()
		);
		assert!(
			grants
				.check_url(&url("http://api.github.com:8080/"))
				.is_ok()
		);
		assert!(grants.check_url(&url("https://127.0.0.1:8443/x")).is_ok());
		assert_eq!(
			grants.check_url(&url("https://127.0.0.1:9443/x")),
			Err(ScopeRefusal::Endpoint { endpoint: "127.0.0.1:9443".to_owned() })
		);
		for refused in [
			"https://evil.example/",
			"https://api.github.com.evil.example/",
			"https://[::1]:8443/",
			"mailto:someone@api.github.com",
		] {
			assert!(grants.check_url(&url(refused)).is_err(), "{refused}");
		}
	}

	#[test]
	fn a_net_refusal_names_the_endpoint_and_nothing_of_the_path_or_credentials() {
		let grants = ScopeGrants::from_declared(&declared(&["env.net"], &[("env.net", &[
			"api.github.com:443",
		])]));
		let refusal = grants
			.check_url(&url("https://user:pw@evil.example/secret/path?token=x"))
			.expect_err("the host is not granted");
		let text = refusal.to_string();
		assert!(text.contains("evil.example:443"), "{text}");
		for leaked in ["secret", "token", "pw", "user"] {
			assert!(!text.contains(leaked), "{text}");
		}
	}

	#[test]
	fn a_scoped_exec_grant_allows_only_direct_invocations_of_its_programs() {
		let grants =
			ScopeGrants::from_declared(&declared(&["env.exec"], &[("env.exec", &["git", "gh"])]));
		for script in [
			"git diff --no-ext-diff --unified=80 'main'...'head' --",
			"git status",
			"'git' status",
			"gh pr comment 'pr' --body 'line one\nline two'",
			"gh pr comment 'pr' --body 'it'\"'\"'s'",
			"git log --format=%H",
		] {
			assert!(grants.check_script(script).is_ok(), "{script}");
		}
		for script in [
			"",
			"   ",
			"npm install",
			"gitx status",
			"/usr/bin/git status",
			"git status; rm -rf x",
			"git status && rm x",
			"git status | sh",
			"git status > out",
			"git $(id)",
			"git `id`",
			"git \"$HOME\"",
			"git *",
			"git status # x",
			"git status\nrm x",
			"FOO=1 git status",
			"git 'unterminated",
			"git \"unterminated",
			"git \\x",
			"git ~",
			"git status ! x",
		] {
			assert_eq!(grants.check_script(script), Err(ScopeRefusal::Program), "{script:?}");
		}
	}

	#[test]
	fn an_unscoped_exec_grant_runs_any_script_and_the_program_is_the_first_word() {
		let unscoped = ScopeGrants::from_declared(&declared(&["env.exec"], &[]));
		assert!(unscoped.check_script("npm install && rm -rf x").is_ok());
		assert_eq!(
			direct_program("gh pr 'x y'").map(|program| program.to_string()),
			Some("gh".to_owned())
		);
		assert_eq!(direct_program("npm install; x"), None);
	}
}
