use omp_core::Str;
use omp_dom::{Dom, KnownTag, NodeSpec, Op, PropId, PropKey, Tag, Txn, Value};
use omp_journal::{Entry, EntryId, Kind};
use thiserror::Error;

use crate::{Component, Draft};

const ORIGIN: &str = "origin";

/// The layer label every write carried before provenance was recorded. It
/// names the session layer, not who wrote the value, so it reads as
/// [`ConProvenance::Unknown`].
const LAYER_ORIGIN: &str = "session";

/// Who made a journaled session convar write (ADR 0072 D2; option A2 of
/// `docs/research/journal-convar-provenance.md`).
///
/// The provenance is a token in the write's `origin` prop. A session that
/// records it declares genesis version 2, so an older build refuses the whole
/// session rather than replay it without provenance. No migration rewrites a
/// version 1 session: its writes carry the legacy layer label and read as
/// [`Self::Unknown`], as does any record whose token is not recognised. Never
/// infer provenance from the layer label.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConProvenance {
	/// Typed by the user at the console or a settings panel (`session:user`).
	User,
	/// A cfg or exec script, or trusted host code (`session:script`).
	Script,
	/// A write made on behalf of the model (`session:model`). Never
	/// persistence-eligible.
	Model,
	/// Legacy `session`, a director write (`director`), or any unrecognised
	/// token.
	Unknown,
}

impl ConProvenance {
	/// Reads the provenance an `origin` token names; anything but an exact
	/// known token is [`Self::Unknown`].
	#[must_use]
	pub fn from_origin(origin: &str) -> Self {
		match origin {
			"session:user" => Self::User,
			"session:script" => Self::Script,
			"session:model" => Self::Model,
			_ => Self::Unknown,
		}
	}

	/// The `origin` token this provenance is written as. [`Self::Unknown`]
	/// has no token of its own and is written as the legacy layer label.
	#[must_use]
	pub const fn origin_token(self) -> &'static str {
		match self {
			Self::User => "session:user",
			Self::Script => "session:script",
			Self::Model => "session:model",
			Self::Unknown => LAYER_ORIGIN,
		}
	}
}

/// One durable `<meta><con><var>` value.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConWrite {
	/// Canonical convar name.
	pub name:   Str,
	/// Script-form typed value.
	pub value:  Str,
	/// Provenance token (see [`ConProvenance`]); the legacy layer label reads
	/// as unknown provenance.
	pub origin: Str,
}

impl ConWrite {
	/// The provenance this record's `origin` token names.
	#[must_use]
	pub fn provenance(&self) -> ConProvenance {
		ConProvenance::from_origin(self.origin.as_str())
	}
}

/// Failure to address the journal-backed convar subtree.
#[derive(Debug, Error)]
pub enum ConComponentError {
	/// The fixed `<meta><con>` component is absent.
	#[error("session DOM has no <meta><con> component")]
	MissingCon,
	/// More than one node claims a canonical convar name.
	#[error("session DOM contains duplicate convar `{name}`")]
	DuplicateVar {
		/// Duplicated canonical name.
		name: Str,
	},
}

/// Reads all complete convar elements in DOM order.
#[must_use]
pub fn con_writes(dom: &Dom) -> Vec<ConWrite> {
	let Some(con) = con_handle(dom) else {
		return Vec::new();
	};
	let name_key = PropKey::Known(PropId::Name);
	let value_key = PropKey::Known(PropId::Value);
	let origin_key = PropKey::Custom(Str::new_static(ORIGIN));
	dom.children(con)
		.iter()
		.filter_map(|handle| {
			let node = dom.get(*handle)?;
			if node.tag != Tag::Known(KnownTag::Var) {
				return None;
			}
			Some(ConWrite {
				name:   node.prop(&name_key)?.as_str()?.into(),
				value:  node.prop(&value_key)?.as_str()?.into(),
				origin: node.prop(&origin_key)?.as_str()?.into(),
			})
		})
		.collect()
}

/// `origin` values an earlier build wrote that read as unknown provenance and
/// replay as before: the layer label and a director binding.
const LEGACY_ORIGINS: [&str; 2] = [LAYER_ORIGIN, "director"];

/// The first convar whose `origin` token is neither a token this build knows
/// nor a legacy value: a journal a newer build wrote. Resuming refuses the
/// whole session rather than replay a write with provenance this build cannot
/// read.
#[must_use]
pub fn unrecognised_provenance(dom: &Dom) -> Option<(Str, Str)> {
	con_writes(dom).into_iter().find_map(|write| {
		let token = write.origin.as_str();
		let known = ConProvenance::from_origin(token) != ConProvenance::Unknown
			|| LEGACY_ORIGINS.contains(&token);
		(!known).then(|| (write.name, write.origin))
	})
}

/// The name of the first `<var>` with no `origin` prop; an empty name when the
/// record has none either. Every write omp journals carries an `origin`, so a
/// record without one did not come from omp, and resuming refuses the session
/// instead of skipping it.
#[must_use]
pub fn originless_var(dom: &Dom) -> Option<Str> {
	let con = con_handle(dom)?;
	let name_key = PropKey::Known(PropId::Name);
	let origin_key = PropKey::Custom(Str::new_static(ORIGIN));
	dom.children(con).iter().find_map(|handle| {
		let node = dom.get(*handle)?;
		let originless = node.tag == Tag::Known(KnownTag::Var)
			&& node.prop(&origin_key).and_then(Value::as_str).is_none();
		originless.then(|| {
			node
				.prop(&name_key)
				.and_then(Value::as_str)
				.map_or_else(|| Str::new_static(""), |name| Str::new(name))
		})
	})
}

/// Builds the `patch@1` transaction for one session convar write.
///
/// The fixed `<con>` container is created by the genesis fold. Existing vars
/// are updated in place so handles remain stable across replay.
pub fn con_write_txn(
	dom: &Dom,
	cause: EntryId,
	write: &ConWrite,
) -> Result<Txn, ConComponentError> {
	let con = con_handle(dom).ok_or(ConComponentError::MissingCon)?;
	let name_key = PropKey::Known(PropId::Name);
	let value_key = PropKey::Known(PropId::Value);
	let origin_key = PropKey::Custom(Str::new_static(ORIGIN));
	let matches: Vec<_> = dom
		.children(con)
		.iter()
		.copied()
		.filter(|handle| {
			dom.get(*handle).is_some_and(|node| {
				node.tag == Tag::Known(KnownTag::Var)
					&& node.prop(&name_key).and_then(Value::as_str) == Some(write.name.as_str())
			})
		})
		.collect();
	if matches.len() > 1 {
		return Err(ConComponentError::DuplicateVar { name: write.name.clone() });
	}
	let ops = if let Some(handle) = matches.first().copied() {
		vec![
			Op::Set { h: handle, prop: value_key, value: Value::Str(write.value.clone()) },
			Op::Set { h: handle, prop: origin_key, value: Value::Str(write.origin.clone()) },
		]
	} else {
		let after = dom.children(con).last().copied();
		let node = NodeSpec::new(KnownTag::Var)
			.with_prop(name_key, Value::Str(write.name.clone()))
			.with_prop(value_key, Value::Str(write.value.clone()))
			.with_prop(origin_key, Value::Str(write.origin.clone()));
		vec![Op::Ins { parent: con, after, node }]
	};
	Ok(Txn { cause, label: Some(Str::new_static("con.write")), ops })
}

/// Builds the `patch@1` transaction that drops one session convar — its
/// session override was `reset`, so replay leaves the variable inherited.
/// `None` when the journal holds no value for `name`.
pub fn con_remove_txn(
	dom: &Dom,
	cause: EntryId,
	name: &str,
) -> Result<Option<Txn>, ConComponentError> {
	let con = con_handle(dom).ok_or(ConComponentError::MissingCon)?;
	let name_key = PropKey::Known(PropId::Name);
	let ops: Vec<_> = dom
		.children(con)
		.iter()
		.copied()
		.filter(|handle| {
			dom.get(*handle).is_some_and(|node| {
				node.tag == Tag::Known(KnownTag::Var)
					&& node.prop(&name_key).and_then(Value::as_str) == Some(name)
			})
		})
		.map(Op::Rm)
		.collect();
	Ok((!ops.is_empty()).then(|| Txn { cause, label: Some(Str::new_static("con.remove")), ops }))
}

fn con_handle(dom: &Dom) -> Option<omp_dom::Handle> {
	dom.children(dom.meta()).iter().copied().find(|handle| {
		dom.get(*handle)
			.is_some_and(|node| node.tag == Tag::Known(KnownTag::Con))
	})
}

/// Declares the `<meta><con>` component boundary.
///
/// Session convars are ordinary `patch@1` operations. The genesis fold owns
/// the fixed container and replay applies its DOM operations verbatim.
pub struct ConComponent;

impl Component for ConComponent {
	fn interested(&self, _kind: &Kind) -> bool {
		false
	}

	fn apply(&mut self, _entry: &Entry, _dom: &Dom, _draft: &mut Draft) {}
}
