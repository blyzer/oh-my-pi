//! Evalgate Director declaration: the /ratchet mode prompt (ADR 0061 R3).

use omp_core::Str;
use omp_dom::Node;

use crate::director::{BindValue, Director, Slot};

const CLAIMS: &[Slot] = &[Slot::Mode];

/// Engagement id of the evalgate Director, as the slash command names it.
pub const EVALGATE: &str = "evalgate";

/// Tools the evalgate mode needs live before it may engage.
pub const EVALGATE_TOOLS: &[&str] = &["eval", "task"];

/// Selects the evalgate mode prompt. The held-out helper itself is the host
/// convar `sv_evalgate_enabled`, which the app enables for the session; this
/// Director only binds the prompt.
pub struct Evalgate {
	binds: Vec<(Str, BindValue)>,
}

impl Evalgate {
	/// Creates the standard evalgate engagement.
	#[must_use]
	pub fn new() -> Self {
		Self {
			binds: vec![(
				Str::new_static("ai_prompt_mode"),
				BindValue::Str(Str::new_static("evalgate")),
			)],
		}
	}

	/// Reconstructs an evalgate engagement from its DOM element.
	#[must_use]
	pub fn from_node(_node: &Node) -> Self {
		Self::new()
	}
}

impl Default for Evalgate {
	fn default() -> Self {
		Self::new()
	}
}

impl Director for Evalgate {
	fn id(&self) -> &'static str {
		EVALGATE
	}

	fn claims(&self) -> &'static [Slot] {
		CLAIMS
	}

	fn binds(&self) -> &[(Str, BindValue)] {
		&self.binds
	}
}
