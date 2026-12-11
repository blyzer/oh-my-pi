//! Stand-in for the native live media peer in builds without `realtime-media`.
//!
//! It exposes the same surface as [`super::live`], so signaling and sideband
//! code compile unchanged. Both types are uninhabited: no media session or peer
//! can exist, and starting one fails with [`LiveMediaError::MediaUnavailable`]
//! rather than pretending that audio or WebRTC works.
use std::{
	future::{Ready, ready},
	sync::Arc,
};

use omp_audio::coordinator::AudioCoordinator;

pub use super::live_types::*;

/// Uninhabited: no media session exists without `realtime-media`.
pub enum LiveMediaSession {}

impl LiveMediaSession {
	/// Fails with [`LiveMediaError::MediaUnavailable`].
	pub fn start(
		coordinator: &AudioCoordinator,
		callbacks: LiveCallbacks,
	) -> Ready<LiveMediaResult<(Arc<Self>, String)>> {
		Self::start_on(coordinator, callbacks, None, None)
	}

	/// Fails with [`LiveMediaError::MediaUnavailable`].
	pub fn start_on(
		_coordinator: &AudioCoordinator,
		_callbacks: LiveCallbacks,
		_input_device_id: Option<&str>,
		_output_device_id: Option<&str>,
	) -> Ready<LiveMediaResult<(Arc<Self>, String)>> {
		ready(Err(LiveMediaError::MediaUnavailable))
	}

	/// Unreachable: no session exists to close.
	pub fn close(&self) -> Ready<()> {
		let _ = self;
		unreachable!("a LiveMediaSession cannot exist without realtime-media")
	}

	/// Unreachable: no session exists to hold a peer.
	pub const fn peer(&self) -> &Arc<LivePeerCore> {
		let _ = self;
		unreachable!()
	}
}

/// Uninhabited: a peer exists only inside a [`LiveMediaSession`], which never
/// starts.
pub enum LivePeerCore {}

impl LivePeerCore {
	/// Unreachable: no peer exists without a started session.
	pub fn accept_answer(&self, _sdp: String) -> Ready<LiveMediaResult<()>> {
		let _ = self;
		unreachable!("a LivePeerCore cannot exist without realtime-media")
	}

	/// Unreachable: no peer exists without a started session.
	pub fn wait_for_open(&self, _timeout_ms: u32) -> Ready<LiveMediaResult<()>> {
		let _ = self;
		unreachable!("a LivePeerCore cannot exist without realtime-media")
	}

	/// Unreachable: no peer exists without a started session.
	pub const fn set_muted(&self, _muted: bool) -> LiveMediaResult<()> {
		let _ = self;
		unreachable!()
	}
}

#[cfg(test)]
mod tests {
	use omp_audio::coordinator::AudioEffects;

	use super::*;

	struct NoEffects;

	impl AudioEffects for NoEffects {
		fn set_tts_suspended(&self, _suspended: bool) {}

		fn set_tts_gain(&self, _gain: f32) {}
	}

	#[tokio::test]
	async fn media_stand_in_fails_loud_instead_of_pretending_to_start() {
		let coordinator = AudioCoordinator::new(Arc::new(NoEffects));
		let callbacks = LiveCallbacks {
			event:        Box::new(|_| {}),
			input_level:  Box::new(|_| {}),
			output_level: Box::new(|_| {}),
			ice_path:     Box::new(|_| {}),
			failure:      Box::new(|_| {}),
		};
		let started = LiveMediaSession::start(&coordinator, callbacks).await;
		assert!(matches!(started, Err(LiveMediaError::MediaUnavailable)));
	}
}
