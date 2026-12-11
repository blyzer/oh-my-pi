//! Media-free live voice types shared by the native media peer and its
//! stand-in.
//!
//! These types compile under `realtime-core`, so a default build carries no
//! WebRTC, DTLS, or Opus code. The native peer in [`super::live`] is compiled
//! only with `realtime-media`; without it, [`super::live`] is the stand-in
//! whose media start fails with [`LiveMediaError::MediaUnavailable`].
use omp_audio::AudioError;
use strum::{Display, IntoStaticStr};
use thiserror::Error;

/// The WebRTC error carried by [`LiveMediaError::WebRtc`].
#[cfg(feature = "realtime-media")]
pub type LiveWebRtcError = webrtc::Error;

/// Uninhabited stand-in for `webrtc::Error` when native media is not compiled.
/// No value of this type exists, so [`LiveMediaError::WebRtc`] is never built.
#[cfg(not(feature = "realtime-media"))]
#[derive(Debug)]
pub enum LiveWebRtcError {}

#[cfg(not(feature = "realtime-media"))]
impl std::fmt::Display for LiveWebRtcError {
	fn fmt(&self, _formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		let _ = self;
		unreachable!("no LiveWebRtcError value exists")
	}
}

#[cfg(not(feature = "realtime-media"))]
impl std::error::Error for LiveWebRtcError {}

/// Errors returned by the native live media session.
#[derive(Debug, Error)]
pub enum LiveMediaError {
	/// Audio ownership could not be acquired.
	#[error(transparent)]
	Coordinator(#[from] omp_audio::coordinator::CoordinatorError),
	/// Native audio playback or capture failed.
	#[error(transparent)]
	Audio(#[from] AudioError),
	/// A live WebRTC transport operation failed.
	#[error("live WebRTC {operation} failed")]
	WebRtc {
		/// Transport operation that failed.
		operation: &'static str,
		/// Typed WebRTC failure.
		#[source]
		source:    LiveWebRtcError,
	},
	/// The live peer rejected an operation in its current lifecycle state.
	#[error("native live WebRTC peer {state}")]
	PeerState {
		/// Lifecycle state that rejected the operation.
		state: &'static str,
	},
	/// Live audio input was used after its channel closed.
	#[error("native live audio input is closed")]
	InputClosed,
	/// An established native media peer reported a classified terminal failure.
	#[error("realtime media failed: {source}")]
	LiveMedia {
		/// Typed media-path failure.
		#[source]
		source: LiveMediaFailure,
	},
	/// This build has no native media peer; live voice needs the `realtime`
	/// feature.
	#[error("live voice needs a build with the `realtime` feature")]
	MediaUnavailable,
}

/// Backward-compatible alias for [`LiveMediaError`].
pub type VoiceError = LiveMediaError;

/// Result type for live media operations.
pub type LiveMediaResult<T> = Result<T, LiveMediaError>;

/// Backward-compatible alias for [`LiveMediaResult`].
pub type VoiceResult<T> = LiveMediaResult<T>;

/// Default `wait_for_open` timeout, exposed so the N-API adapter can apply it
/// when TypeScript passes no override.
pub const DEFAULT_OPEN_TIMEOUT_MS: u32 = 20_000;

/// Privacy-safe ICE candidate class for a selected media path.
///
/// Addresses, ports, foundations, protocols, and related candidates are
/// discarded before this value crosses the native media boundary.
#[derive(Clone, Copy, Debug, Display, Eq, IntoStaticStr, PartialEq)]
#[strum(serialize_all = "kebab-case")]
pub enum LiveIceCandidateClass {
	/// Candidate gathered from a local interface.
	Host,
	/// Candidate discovered through a STUN binding.
	ServerReflexive,
	/// Candidate discovered from the remote peer during connectivity checks.
	PeerReflexive,
	/// Candidate allocated through a relay.
	Relay,
}

/// Aggregate routing mode of one selected ICE candidate pair.
#[derive(Clone, Copy, Debug, Display, Eq, IntoStaticStr, PartialEq)]
#[strum(serialize_all = "lowercase")]
pub enum LiveIcePathKind {
	/// Neither selected candidate uses a relay.
	Direct,
	/// At least one selected candidate uses a relay.
	Relay,
}

/// Privacy-redacted selected ICE path emitted by the native media peer.
///
/// This is deliberately closed over candidate classes and aggregate routing;
/// it cannot carry addresses, ports, credentials, interface names, or SSIDs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LiveIcePath {
	/// Local candidate class.
	pub local:  LiveIceCandidateClass,
	/// Remote candidate class.
	pub remote: LiveIceCandidateClass,
	/// Aggregate relay/direct routing mode.
	pub kind:   LiveIcePathKind,
}

/// Typed terminal failure from an established native media peer.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum LiveMediaFailure {
	/// ICE could not retain a viable UDP media path.
	#[error("WebRTC ICE connectivity failed")]
	Ice,
	/// The WebRTC peer connection failed independently of ICE state.
	#[error("the WebRTC peer connection failed")]
	WebRtc,
	/// The authenticated WebRTC data channel failed or closed.
	#[error("the WebRTC data channel failed")]
	DataChannel,
	/// Local or negotiated audio encoding failed.
	#[error("the realtime audio codec failed")]
	Codec,
	/// Audio RTP transmission, receipt, or playback failed.
	#[error("the realtime audio stream failed")]
	Audio,
}

/// Host callbacks for peer lifecycle and media events. Every callback is
/// invoked from Tokio or native audio worker threads and must not block.
pub struct LiveCallbacks {
	/// One `oai-events` data-channel text payload.
	pub event:        Box<dyn Fn(String) + Send + Sync>,
	/// RMS microphone level in `[0, 1]`.
	pub input_level:  Box<dyn Fn(f64) + Send + Sync>,
	/// RMS output level in `[0, 1]`, one report per level window.
	pub output_level: Box<dyn Fn(f64) + Send + Sync>,
	/// Privacy-redacted selected ICE candidate pair.
	pub ice_path:     Box<dyn Fn(LiveIcePath) + Send + Sync>,
	/// Typed terminal transport failure; reported at most once per peer.
	pub failure:      Box<dyn Fn(LiveMediaFailure) + Send + Sync>,
}
