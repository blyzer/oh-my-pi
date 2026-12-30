//! What an extension guards, and the refusal while it cannot answer.
//!
//! A guard is a hook whose missing decision refuses the operation
//! (`docs/py/05-hooks.md` §2.4). omp learns the guards of an extension from its
//! manifest, before any of its code runs. Until its host is up, and again
//! whenever the host is lost, the [`HookGate`] refuses what they cover (§3.13).
//! Only a running host opens them; the user can disable the extension, which
//! then has no guards in the next session.

use std::{
	collections::BTreeMap,
	error::Error,
	fmt::{self, Display},
	sync::Arc,
};

use omp_contract::{ClosedGuard, HOOK_EVENTS, HookEventDescriptor, HookGate};
use omp_core::{Str, sf};
use omp_ext::config::StaticDeclaration;
use omp_proto::toolhost::v1::HookEventId;
use parking_lot::{Mutex, MutexGuard};
use serde_json::Value as JsonValue;

use super::{ExtensionManifest, SealedHookRegistration, lifecycle::HookDeclarationKey};
use crate::{
	tools::HookFailurePolicy,
	worker::{ExtHostSpec, HostKey},
};

/// Longest cause that a refusal quotes, in characters.
const CAUSE_CHARS: usize = 300;

/// The guards of one extension, as far as omp knows them.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct GuardCoverage {
	/// `event/phase` of each guard.
	hooks:   BTreeMap<Str, HookEventId>,
	/// Whether the extension may guard more than that.
	unknown: bool,
}

impl GuardCoverage {
	/// The coverage of an extension whose declarations cannot be read: it may
	/// guard anything.
	pub const fn unknown() -> Self {
		Self { hooks: BTreeMap::new(), unknown: true }
	}

	/// What the declaration rows of a manifest guard.
	pub fn declared<'a>(rows: impl IntoIterator<Item = &'a StaticDeclaration>) -> Self {
		let mut coverage = Self::default();
		for row in rows.into_iter().filter(|row| row.kind == "hook") {
			// The host reads a key without a phase the same way.
			let (event, phase) = row
				.key
				.rsplit_once('/')
				.unwrap_or((row.id.as_str(), "precheck"));
			coverage.add(event, phase, !matches!(row.failure.as_str(), "" | "fail-open"));
		}
		coverage
	}

	/// What an admitted manifest guards. A module that the user trusts to
	/// declare its hooks at run time may guard anything until it has done so.
	fn of_manifest(manifest: &ExtensionManifest) -> Self {
		let mut coverage = Self::declared(&manifest.static_declarations().hooks);
		for HookDeclarationKey { event, phase } in manifest.declarations.hooks() {
			coverage.add(event, phase.into(), false);
		}
		coverage.unknown |= manifest.runtime_declarations_trusted();
		coverage
	}

	/// Adds a hook when it is a guard. `denies` is what its declaration says
	/// about a failure; it can raise the class of the event, never lower it.
	fn add(&mut self, event: &str, phase: &str, denies: bool) {
		let phase = phase.to_ascii_lowercase();
		if phase == "observe" {
			return;
		}
		let Some(row) = HookEventDescriptor::named(event) else {
			self.unknown = true;
			return;
		};
		// A domain hook supplies a value, such as a credential. It judges nothing.
		if row.guard || (denies && phase != "domain") {
			self.hooks.insert(sf!("{event}/{phase}"), row.id);
		}
	}

	/// One refusal for each guard, and for every event that could have one when
	/// the coverage is not known.
	fn refusals(&self, extension: &str, cause: &str, remedy: &str) -> Box<[ClosedGuard]> {
		let named = self.hooks.iter().map(|(hook, event)| ClosedGuard {
			event:   *event,
			refusal: sf!(
				"hook {hook} of extension {extension} cannot judge this operation: {cause}. The hook \
				 is fail-closed, so omp refuses what it covers. {remedy}"
			),
		});
		let possible = HOOK_EVENTS
			.iter()
			.filter(|row| self.unknown && row.guard)
			.map(|row| ClosedGuard {
				event:   row.id,
				refusal: sf!(
					"extension {extension} may guard this operation, but its hooks are not known: \
					 {cause}. omp refuses what they could cover. {remedy}"
				),
			});
		named.chain(possible).collect()
	}
}

/// An extension that the user installed and omp could not admit, so that it
/// has no host. Its guards stay closed for the whole session.
#[derive(Clone, Debug)]
pub struct UnadmittedExtension {
	/// Its manifest id, when the manifest could be read.
	pub id:       Option<Str>,
	/// Configuration layer it was found in.
	pub layer:    Str,
	/// What it guards.
	pub coverage: GuardCoverage,
	/// Why it was not admitted.
	pub cause:    Str,
}

impl UnadmittedExtension {
	/// Refuses at `gate` what this extension guards.
	pub fn close(&self, gate: &HookGate) {
		let layer = &self.layer;
		let (label, remedy) = match &self.id {
			Some(id) => (id.clone(), remedy(layer, id)),
			None => (
				sf!("(unnamed, {layer} layer)"),
				Str::new_static(
					"Only the user can lift this: repair or remove the extension, then restart omp.",
				),
			),
		};
		let cause = brief(&self.cause);
		gate.close_guards(
			sf!("unadmitted/{layer}/{label}/{cause}"),
			self.coverage.refusals(&label, &cause, &remedy),
		);
	}
}

/// How the user, and nobody else, repairs or disables an extension.
fn remedy(layer: &str, extension: &str) -> Str {
	if layer == "invocation" {
		return Str::new_static(
			"Only the user can lift this: repair the extension and restart omp, or start omp without \
			 the option that loads it.",
		);
	}
	sf!(
		"Only the user can lift this: repair the extension and restart omp, or disable it with `omp \
		 ext config` (cl_disabled_extensions [{extension}] in the user's config.cfg)."
	)
}

/// An error with everything that caused it, on one line.
pub struct ErrorChain<'a>(pub &'a (dyn Error + 'a));

impl Display for ErrorChain<'_> {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		let mut told = self.0.to_string();
		f.write_str(&told)?;
		let mut source = self.0.source();
		while let Some(error) = source {
			let text = error.to_string();
			// Many errors already print their source.
			if !told.ends_with(&text) {
				write!(f, ": {text}")?;
			}
			told = text;
			source = error.source();
		}
		Ok(())
	}
}

/// One bounded line of a cause that extension code may have written.
fn brief(cause: impl Display) -> Str {
	let mut line = String::new();
	for word in cause.to_string().split_whitespace() {
		if !line.is_empty() {
			line.push(' ');
		}
		line.push_str(word);
	}
	if let Some((end, _)) = line.char_indices().nth(CAUSE_CHARS) {
		line.truncate(end);
		line.push('…');
	}
	while line.ends_with('.') {
		line.pop();
	}
	Str::from(line)
}

/// The guards of one extension that has, or should have, a host.
///
/// Host generations order the two directions: a late report about an older
/// generation neither closes a newer host nor opens a lost one.
pub(crate) struct ExtensionGuards {
	gate:     Arc<HookGate>,
	owner:    Str,
	key:      HostKey,
	remedy:   Str,
	declared: GuardCoverage,
	state:    Mutex<GuardState>,
}

struct GuardState {
	coverage:   GuardCoverage,
	generation: u64,
	closed:     bool,
}

impl ExtensionGuards {
	/// Closes the guards that the manifest of `spec` declares, until its host
	/// is up.
	pub(crate) fn register(gate: Arc<HookGate>, spec: &ExtHostSpec) -> Arc<Self> {
		let key = spec.key.clone();
		let declared = GuardCoverage::of_manifest(&spec.manifest);
		let guards = Self {
			gate,
			owner: sf!("{}/{}/{}", key.layer(), key.tier(), key.extension()),
			remedy: remedy(key.layer(), key.extension()),
			key,
			declared: declared.clone(),
			state: Mutex::new(GuardState { coverage: declared, generation: 0, closed: true }),
		};
		guards.publish(&guards.state.lock().coverage, "its host has not started");
		Arc::new(guards)
	}

	/// The extension's manifest id.
	pub(crate) fn extension(&self) -> &Str {
		self.key.extension()
	}

	fn publish(&self, coverage: &GuardCoverage, cause: &str) {
		self.gate.close_guards(
			self.owner.clone(),
			coverage.refusals(self.extension(), cause, &self.remedy),
		);
	}

	/// Host `generation` is down. A cause that [`Self::fail`] gave stays: it
	/// says more.
	pub(crate) fn close(&self, generation: u64, cause: impl Display) {
		let state = self.state.lock();
		if generation == state.generation && state.closed {
			return;
		}
		self.shut(state, generation, cause);
	}

	/// Host `generation` did not start, for `cause`.
	pub(crate) fn fail(&self, generation: u64, cause: impl Display) {
		self.shut(self.state.lock(), generation, cause);
	}

	fn shut(&self, mut state: MutexGuard<'_, GuardState>, generation: u64, cause: impl Display) {
		if generation < state.generation {
			return;
		}
		state.generation = generation;
		state.closed = true;
		self.publish(&state.coverage, &brief(cause));
	}

	/// Closes the guards for the rest of the session.
	pub(crate) fn quarantine(&self, cause: impl Display) {
		self.fail(u64::MAX, cause);
	}

	/// Adds what the code of the extension registered, before omp accepts or
	/// refuses that registry. A manifest that hides a guard must not make a
	/// refused registry mean "nothing was guarded".
	pub(crate) fn learn(&self, registry: &JsonValue) {
		// The registry is everything that a module without a manifest declares.
		self.state.lock().coverage.unknown = false;
		self.learn_hooks(registry);
	}

	/// Adds what the code had registered when it failed to load. It may have
	/// been about to register more.
	pub(crate) fn learn_hooks(&self, registry: &JsonValue) {
		let Some(hooks) = registry.get("hooks").and_then(JsonValue::as_array) else {
			return;
		};
		let text = |row: &JsonValue, field| {
			row.get(field)
				.and_then(JsonValue::as_str)
				.map(str::to_owned)
		};
		let mut state = self.state.lock();
		for row in hooks {
			let denies = text(row, "on_failure")
				.or_else(|| text(row, "event_on_failure"))
				.is_none_or(|class| class != "defer");
			state.coverage.add(
				&text(row, "event").unwrap_or_default(),
				&text(row, "phase").unwrap_or_default(),
				denies,
			);
		}
	}

	/// Host `generation` answers for `hooks`, unless it was lost since.
	pub(crate) fn open(&self, generation: u64, hooks: &[SealedHookRegistration]) {
		let mut state = self.state.lock();
		if generation < state.generation || (generation == state.generation && state.closed) {
			return;
		}
		let mut coverage = GuardCoverage { unknown: false, ..self.declared.clone() };
		for hook in hooks {
			let class = hook.on_failure.unwrap_or(hook.event_on_failure);
			coverage.add(&hook.event, &hook.phase, class == HookFailurePolicy::Deny);
		}
		*state = GuardState { coverage, generation, closed: false };
		self.gate.open_guards(&self.owner);
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn row(key: &str, failure: &str) -> StaticDeclaration {
		StaticDeclaration {
			id: Str::new(key),
			kind: Str::new_static("hook"),
			key: Str::new(key),
			failure: Str::new(failure),
			..StaticDeclaration::default()
		}
	}

	fn guarded(rows: &[StaticDeclaration]) -> (Vec<Str>, bool) {
		let coverage = GuardCoverage::declared(rows);
		(coverage.hooks.into_keys().collect(), coverage.unknown)
	}

	fn gate() -> Arc<HookGate> {
		Arc::new(HookGate::delegated_channel().0)
	}

	#[test]
	fn a_manifest_cannot_lower_the_class_of_a_guard_and_can_raise_another_event() {
		assert_eq!(
			guarded(&[
				row("tool_call/precheck", "fail-open"),
				row("subagent_spawn/REVIEW", ""),
				row("user_input/review", "fail-closed"),
				row("user_input/transform", "fail-open"),
				row("turn_start/review", ""),
			]),
			(
				vec![sf!("subagent_spawn/review"), sf!("tool_call/precheck"), sf!("user_input/review"),],
				false,
			),
		);
	}

	#[test]
	fn observers_and_domain_hooks_guard_nothing() {
		assert_eq!(
			guarded(&[
				row("tool_call/observe", "fail-closed"),
				row("extension_activate/observe", "fail-open"),
				row("provider_refresh/domain", "fail-closed"),
			]),
			(Vec::new(), false),
		);
	}

	#[test]
	fn a_hook_that_omp_cannot_read_leaves_the_coverage_unknown() {
		assert_eq!(guarded(&[row("tool_cal/precheck", "fail-closed")]), (Vec::new(), true));
		// The event is known, so the guard is too.
		assert_eq!(guarded(&[row("tool_call/prechek", "")]).0, [sf!("tool_call/prechek")]);
	}

	#[test]
	fn unknown_coverage_closes_every_guarded_event_and_no_other() {
		let gate = gate();
		let extension = UnadmittedExtension {
			id:       None,
			layer:    sf!("user"),
			coverage: GuardCoverage::unknown(),
			cause:    sf!("the manifest is not TOML"),
		};
		extension.close(&gate);
		for row in HOOK_EVENTS {
			assert_eq!(gate.closed_guard(row.id).is_some(), row.guard, "{:?}", row.id);
			assert_eq!(gate.subscribed(row.id), row.guard, "{:?}", row.id);
		}
	}

	#[test]
	fn a_refusal_names_the_extension_the_hook_the_cause_and_the_way_out() {
		let gate = gate();
		let extension = UnadmittedExtension {
			id:       Some(sf!("acme.guard")),
			layer:    sf!("user"),
			coverage: GuardCoverage::declared(&[row("tool_call/precheck", "fail-closed")]),
			cause:    Str::from(format!("line one\nline two {}", "x".repeat(1000))),
		};
		extension.close(&gate);
		let refusal = gate
			.closed_guard(HookEventId::HookEventToolCall)
			.expect("the call is refused");
		for part in
			["acme.guard", "tool_call/precheck", "line one line two", "cl_disabled_extensions"]
		{
			assert!(refusal.contains(part), "{part} is missing: {refusal}");
		}
		assert!(!refusal.contains('\n') && refusal.chars().count() < 800, "{refusal}");
		assert_eq!(gate.closed_guard(HookEventId::HookEventSubagentSpawn), None);
	}
}
