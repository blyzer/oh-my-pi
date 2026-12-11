//! Realtime voice transport, attestation, media streaming, and speech
//! rewriting.
//!
//! `realtime-core` carries the media-free contract. `realtime-media` adds the
//! native WebRTC peer in [`live`]; without it, `live` is a stand-in whose start
//! fails with `LiveMediaError::MediaUnavailable`.

#[cfg(feature = "realtime-core")]
pub mod attestation;
#[cfg(feature = "realtime-media")]
pub mod live;
#[cfg(all(feature = "realtime-core", not(feature = "realtime-media")))]
#[path = "live_unavailable.rs"]
pub mod live;
#[cfg(feature = "realtime-core")]
mod live_types;
pub mod rewrite;
#[cfg(feature = "realtime-core")]
pub mod transport;

#[cfg(feature = "realtime-core")]
pub use attestation::*;
#[cfg(feature = "realtime-core")]
pub use live::*;
pub use rewrite::*;
#[cfg(feature = "realtime-core")]
pub use transport::*;
