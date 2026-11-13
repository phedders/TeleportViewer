#![forbid(unsafe_code)]

//! A standalone viewer for OBS Teleport streams.
//!
//! The crate is split into small, testable pieces:
//!
//! * [`protocol`] - packet framing used by the OBS Teleport plugin.
//! * [`discovery`] - multicast peer discovery.
//! * [`transport`] - TCP receiver with automatic reconnects.
//! * [`decode`] - JPEG to framebuffer conversion.
//! * [`audio`] - PCM conversion, resampling and playback through cpal.

pub mod audio;
pub mod decode;
pub mod discovery;
pub mod http;
pub mod hud;
pub mod protocol;
pub mod transport;
pub mod window;

pub use audio::AudioPlayer;
pub use decode::{decode_jpeg, Frame};
pub use discovery::{discover_for, Announcement};
pub use protocol::{read_packet, AudioFormat, Body, Header, ImageHeader, Kind, Packet, WaveHeader};
pub use transport::{spawn_reader, Event, ReaderHandle, StatsSnapshot};
