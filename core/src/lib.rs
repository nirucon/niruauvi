//! NIRUAUVI core: audio capture and analysis for the NIRUX visualisers,
//! and the shared service every consumer reads from.
//!
//! - [`proto`]: the frame protocol (also in docs/PROTOCOL.md).
//! - [`client`]: a consumer's end; starts the service on demand.
//! - [`smooth`]: bar, peak cap and level meter motion for consumers.
//! - [`glide`]: frames on capture time, the glide and the even repaint
//!   clock (the motion of NIRUAUVI's window and NIRUKIT's spectrum).
//! - `dsp`, `capture`, `service` (feature `service`, on by default): the
//!   FFT analysis, the PulseAudio/PipeWire monitor capture and the service.
//!   A consumer that only reads frames builds with
//!   `default-features = false` and needs neither an FFT nor libpulse.
pub mod client;
pub mod glide;
pub mod proto;
pub mod smooth;
pub mod sock;

#[cfg(feature = "service")]
pub mod capture;
#[cfg(feature = "service")]
pub mod dsp;
#[cfg(feature = "service")]
pub mod service;

pub use client::Client;
pub use proto::{Frame, Hello};
