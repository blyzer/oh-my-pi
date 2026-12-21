//! Backend for `@tiny`-role chores using Candle GGUF runtime.
//!
//! When the `providers.tinyModel` setting selects a GGUF local model,
//! this backend delegates to the `GGUFAdapter` to generate completions.
//!
//! TODO: Wire this backend into the chore system once the GGUF runtime is
//! fully implemented (Step 2).

use std::sync::Arc;

use omp_core::Str;
use tokio_util::sync::CancellationToken;

use crate::{
	chores::{ChoreBackend, ChoreError},
	local::{
		GGUFAdapter, LocalError, LocalErrorKind, MemoryPool, model, TinyModelSpec,
		ONLINE_TINY_MODEL, TINY_MODEL_SETTING,
	},
};

/// Backend for tiny chores using Candle GGUF runtime.
pub struct TinyChoreBackend {
	adapter: Option<Arc<GGUFAdapter>>,
	memory: Arc<MemoryPool>,
}

impl TinyChoreBackend {
	/// Creates a new TinyChoreBackend from current settings.
	pub fn new() -> Self {
		let memory = Arc::new(MemoryPool::new(1));
		let spec = TinyChoreBackend::tiny_model_from_settings();
		
		let adapter = spec.and_then(|spec| {
			match GGUFAdapter::from_spec(spec, memory.clone()) {
				Ok(adapter) => Some(Arc::new(adapter)),
				Err(_) => None,
			}
		});
		
		Self { adapter, memory }
	}
	
	/// Resolves the tiny model spec from settings, preferring local GGUF.
	fn tiny_model_from_settings() -> Option<&'static TinyModelSpec> {
		// First, check if the user has configured a specific tiny model
		// TODO: Parse the setting and resolve to the appropriate spec
		// For now, return None and use the default
		None
	}
	
	/// Returns true if this backend has a viable GGUF adapter.
	pub fn is_available(&self) -> bool {
		self.adapter.is_some()
	}
}

impl ChoreBackend for TinyChoreBackend {
	type Error = LocalError;
	
	async fn complete(
		&mut self,
		instruction: &'static str,
		text: Str,
	) -> Result<Str, Self::Error> {
		let adapter = self.adapter.as_ref().ok_or_else(|| {
			LocalError::new(
				LocalErrorKind::InvalidInput,
				"GGUF backend is not available. Check that a local model is configured.",
			)
		})?;
		
		let cancel = CancellationToken::new();
		let result = adapter
			.generate(text.as_str(), 64, &cancel)
			.map_err(|e| {
				LocalError::caused(LocalErrorKind::Backend, "GGUF generation failed", e)
			})?;
		
		Ok(Str::from(result))
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	
	/// `tiny_model_from_settings` is still a placeholder that resolves no
	/// spec, so no GGUF adapter is built and the backend reports itself
	/// unavailable. When the `providers.tinyModel` setting is wired (Step 2 in
	/// the module docs), replace this with a test that configures a model.
	#[test]
	fn tiny_chore_backend_is_unavailable_until_a_model_is_configured() {
		let backend = TinyChoreBackend::new();
		assert!(!backend.is_available());
	}
}
