//! pot-audio: audio output path.
//!
//! PotMPV routes decoded audio through one of several renderers —
//! WASAPI, DirectSound, ASIO, BASS or a null sink (RTTI: `CWasapiAudioRenderer`,
//! `CDirectSoundAudioRenderer`, `CNullAudioRenderer`). This crate mirrors
//! that with a `AudioSink` trait: `NullSink` for headless/transcode use,
//! `CpalSink` (behind the default `cpal-backend` feature) driving PipeWire,
//! ALSA or WASAPI through cpal.

pub mod mixer;
pub mod resample;
pub mod ring;
pub mod sink;

pub use mixer::Mixer;
pub use resample::Resampler;
pub use ring::AudioRing;
pub use sink::{AudioSink, NullSink, SinkInfo};

#[cfg(feature = "cpal-backend")]
pub mod cpal_sink;

#[cfg(feature = "cpal-backend")]
pub use cpal_sink::CpalSink;
