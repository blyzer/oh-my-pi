//! Layered convar values and spawn seeds.

use omp_core::{FastHashMap, Str};
use serde::{Deserialize, Serialize};

use crate::{DynamicVarSpec, Value};

/// Stable identity of an engagement layer.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub struct LayerId(u64);

impl LayerId {
	/// Constructs an id from its wire value.
	#[must_use]
	pub const fn new(value: u64) -> Self {
		Self(value)
	}

	/// Returns the wire value.
	#[must_use]
	pub const fn get(self) -> u64 {
		self.0
	}
}

/// Provenance and destination of a convar write.
///
/// Each variant names the layer a write commits to. Effective values resolve
/// innermost first — engagement, session, class, inherited, project, archive,
/// then the registration default — and `reset` removes a variable from the
/// layer its statement commits to, so the value falls through to the next one.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Origin {
	/// Registration-time value. As a write destination it clears the archive
	/// and session layers.
	Default,
	/// Profile value loaded from the user's `config.cfg`.
	Archive,
	/// Value a project cfg overlay (`<project>/.omp/<name>.cfg`) supplies
	/// under project authority. It overlays the archive layer but is never
	/// persisted: `writecfg` records the user's own values only, so a
	/// repository's settings do not become the user's.
	Project,
	/// Value a child scope inherits from its parent's live picture at spawn
	/// (ADR 0013 seed).
	Inherited,
	/// Value the scope's agent class assigns: `subagent.cfg`, `<agent>.cfg`,
	/// and the spawner's explicit route.
	Class,
	/// Durable value in the session tree.
	Session,
	/// Command-stream value, committed to the session layer.
	Script(Str),
	/// Value supplied by an active director engagement.
	Engagement(LayerId),
	/// Trusted host write, committed to the session layer.
	Host,
}

/// Result of committing a convar write.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SetReport {
	/// Layer that received the write.
	pub committed_to: Origin,
	/// Innermost engagement which still shadows the committed value.
	pub shadowed_by:  Option<(LayerId, Str)>,
}

/// Dynamic declarations and values copied into a newly spawned child before
/// cfg overrides.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Seed {
	dynamic_vars: Vec<DynamicVarSpec>,
	values:       FastHashMap<Str, Value>,
}

impl Seed {
	/// Creates a value-only seed.
	#[must_use]
	pub const fn new(values: FastHashMap<Str, Value>) -> Self {
		Self { dynamic_vars: Vec::new(), values }
	}

	/// Creates a seed which registers dynamic variables before applying values.
	#[must_use]
	pub const fn with_dynamic_vars(
		values: FastHashMap<Str, Value>,
		dynamic_vars: Vec<DynamicVarSpec>,
	) -> Self {
		Self { dynamic_vars, values }
	}

	/// Iterates dynamic declarations in registration order.
	pub fn dynamic_vars(&self) -> impl ExactSizeIterator<Item = &DynamicVarSpec> {
		self.dynamic_vars.iter()
	}

	/// Iterates seeded name/value pairs.
	pub fn iter(&self) -> impl Iterator<Item = (&Str, &Value)> {
		self.values.iter()
	}

	/// Returns a seeded value.
	#[must_use]
	pub fn get(&self, name: &str) -> Option<&Value> {
		self.values.get(name)
	}

	/// Consumes the seed.
	#[must_use]
	pub fn into_values(self) -> FastHashMap<Str, Value> {
		self.values
	}

	/// Consumes the seed into declarations and effective value overrides.
	#[must_use]
	pub fn into_parts(self) -> (Vec<DynamicVarSpec>, FastHashMap<Str, Value>) {
		(self.dynamic_vars, self.values)
	}
}

#[derive(Clone, Debug)]
pub struct EngagementLayer {
	pub(crate) id:     LayerId,
	pub(crate) owner:  Str,
	pub(crate) values: FastHashMap<Str, Value>,
}

#[derive(Default)]
pub struct Layers {
	pub(crate) archive:     FastHashMap<Str, Value>,
	pub(crate) project:     FastHashMap<Str, Value>,
	pub(crate) inherited:   FastHashMap<Str, Value>,
	pub(crate) class:       FastHashMap<Str, Value>,
	pub(crate) session:     FastHashMap<Str, Value>,
	/// The main scope's session layer, set aside while an adopted child
	/// scope presents its own (`Ctx::adopt_scope`); never consulted for an
	/// effective value, restored by `Ctx::drop_scope`.
	pub(crate) parked:      Option<FastHashMap<Str, Value>>,
	pub(crate) engagements: Vec<EngagementLayer>,
	next_id:                u64,
}

impl Layers {
	pub(crate) fn push(&mut self, owner: Str, binds: &[(Str, Value)]) -> LayerId {
		self.next_id = self.next_id.saturating_add(1);
		let id = LayerId(self.next_id);
		let values = binds.iter().cloned().collect();
		self.engagements.push(EngagementLayer { id, owner, values });
		id
	}

	pub(crate) fn pop(&mut self, id: LayerId) -> Option<EngagementLayer> {
		let at = self.engagements.iter().position(|layer| layer.id == id)?;
		Some(self.engagements.remove(at))
	}

	pub(crate) fn engagement_value(&self, name: &str) -> Option<&Value> {
		self
			.engagements
			.iter()
			.rev()
			.find_map(|layer| layer.values.get(name))
	}

	/// The innermost layer that sets `name`, with its origin. The one place the
	/// precedence chain is written; [`Self::effective`] and
	/// [`Self::effective_origin`] read it.
	fn innermost(&self, name: &str) -> Option<(Origin, &Value)> {
		if let Some(layer) = self
			.engagements
			.iter()
			.rev()
			.find(|layer| layer.values.contains_key(name))
		{
			return layer
				.values
				.get(name)
				.map(|value| (Origin::Engagement(layer.id), value));
		}
		[
			(&self.session, Origin::Session),
			(&self.class, Origin::Class),
			(&self.inherited, Origin::Inherited),
			(&self.project, Origin::Project),
			(&self.archive, Origin::Archive),
		]
		.into_iter()
		.find_map(|(layer, origin)| layer.get(name).map(|value| (origin, value)))
	}

	/// The layered value of `name`, innermost first; `None` means the
	/// registration default applies.
	pub(crate) fn effective(&self, name: &str) -> Option<&Value> {
		self.innermost(name).map(|(_, value)| value)
	}

	/// The layer [`Self::effective`] reads `name` from; `None` means the
	/// registration default applies.
	pub(crate) fn effective_origin(&self, name: &str) -> Option<Origin> {
		self.innermost(name).map(|(origin, _)| origin)
	}

	/// [`Self::effective`] with every engagement layer popped: what the user,
	/// class, inherited, project, and archive layers say.
	pub(crate) fn below_engagements(&self, name: &str) -> Option<&Value> {
		self
			.session
			.get(name)
			.or_else(|| self.class.get(name))
			.or_else(|| self.inherited.get(name))
			.or_else(|| self.project.get(name))
			.or_else(|| self.archive.get(name))
	}

	/// The value persistence records for `name`: [`Self::effective`] without
	/// the inherited, class, and project layers, which a scope receives from
	/// its parent, agent class, and repository rather than owning.
	pub(crate) fn persisted(&self, name: &str) -> Option<&Value> {
		self
			.engagement_value(name)
			.or_else(|| self.session.get(name))
			.or_else(|| self.archive.get(name))
	}

	/// Whether the user's own configuration supplies `name`: the session,
	/// class, inherited, or archive layer. A project overlay, a director
	/// engagement, and the registration default are not the user's choice.
	pub(crate) fn user_set(&self, name: &str) -> bool {
		self.session.contains_key(name)
			|| self.class.contains_key(name)
			|| self.inherited.contains_key(name)
			|| self.archive.contains_key(name)
	}

	pub(crate) fn shadow(&self, name: &str) -> Option<(LayerId, Str)> {
		self
			.engagements
			.iter()
			.rev()
			.find(|layer| layer.values.contains_key(name))
			.map(|layer| (layer.id, layer.owner.clone()))
	}
}

#[cfg(test)]
mod tests {
	use omp_core::Str;

	use super::{Layers, Origin};
	use crate::Value;

	#[test]
	fn the_innermost_layer_wins_and_its_origin_is_reported() {
		let mut layers = Layers::default();
		let name = Str::new("cl_probe");
		assert_eq!(layers.effective_origin("cl_probe"), None);

		layers.archive.insert(name.clone(), Value::Bool(false));
		assert_eq!(layers.effective_origin("cl_probe"), Some(Origin::Archive));

		layers.project.insert(name.clone(), Value::Bool(true));
		assert_eq!(layers.effective_origin("cl_probe"), Some(Origin::Project));

		layers.session.insert(name.clone(), Value::Bool(false));
		assert_eq!(layers.effective_origin("cl_probe"), Some(Origin::Session));
		assert_eq!(layers.effective("cl_probe"), Some(&Value::Bool(false)));

		let id = layers.push(Str::new("probe"), &[(name, Value::Bool(true))]);
		assert_eq!(layers.effective_origin("cl_probe"), Some(Origin::Engagement(id)));
		assert_eq!(layers.effective("cl_probe"), Some(&Value::Bool(true)));
	}
}
