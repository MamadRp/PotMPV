//! Audio sink abstraction — the counterpart of PotMPV's renderer
//! selection (WASAPI / DirectSound / ASIO / BASS / null).

use crate::mixer::Mixer;
use crate::ring::AudioRing;

/// Static description of what a sink accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SinkInfo {
    pub sample_rate: u32,
    pub channels: u16,
    /// Device name shown in PotMPV's audio-renderer list.
    pub name: String,
}

/// A destination for decoded audio. Implementations decide how samples
/// reach the hardware; the engine only feeds `write` and applies volume
/// through the shared `Mixer`.
///
/// Deliberately *not* `Send`: cpal's `Stream` (and several native audio
/// APIs) must be created and dropped on one thread, and every sink in this
/// crate is driven from the decode thread that owns it.
pub trait AudioSink {
    fn info(&self) -> &SinkInfo;
    /// Queue interleaved f32 samples; returns frames accepted.
    fn write(&mut self, samples: &[f32]) -> usize;
    /// Pause/resume the device (media pause without tearing the stream).
    fn set_paused(&mut self, paused: bool);
    /// Tell the sink which source format the decoder will emit. Sinks that
    /// resample use this to avoid a double conversion; others ignore it.
    fn set_source_format(&mut self, _rate: u32, _channels: u16) {}
    /// Drop queued audio without closing the device (seek/track change).
    fn flush(&mut self);
    /// Drain buffered audio and stop.
    fn stop(&mut self);
    /// Frames currently waiting in the device/ring queue.
    fn queued_frames(&self) -> usize;
}

/// Null sink: consumes audio as fast as it is produced, for headless
/// playback, transcoding and tests (the `CNullAudioRenderer` equivalent).
pub struct NullSink {
    info: SinkInfo,
    mixer: Mixer,
    pub ring: AudioRing,
    pub written_frames: u64,
    paused: bool,
}

impl NullSink {
    pub fn new(sample_rate: u32, channels: u16) -> Self {
        Self {
            info: SinkInfo {
                sample_rate,
                channels,
                name: "Null Audio Renderer".into(),
            },
            mixer: Mixer::new(),
            ring: AudioRing::new(sample_rate as usize / 5, channels as usize), // 200 ms
            written_frames: 0,
            paused: false,
        }
    }

    pub fn mixer(&self) -> &Mixer {
        &self.mixer
    }

    pub fn mixer_mut(&mut self) -> &mut Mixer {
        &mut self.mixer
    }
}

impl AudioSink for NullSink {
    fn info(&self) -> &SinkInfo {
        &self.info
    }

    fn write(&mut self, samples: &[f32]) -> usize {
        if self.paused {
            return 0;
        }
        let mut buf = samples.to_vec();
        self.mixer.apply(&mut buf);
        let frames = self.ring.write(&buf);
        // The null device "plays" instantly: drain so the queue never fills.
        let mut scratch = vec![0.0f32; buf.len()];
        self.ring.read(&mut scratch, frames);
        self.written_frames += frames as u64;
        frames
    }

    fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
    }

    fn flush(&mut self) {
        self.ring.clear();
    }

    fn stop(&mut self) {
        self.ring.clear();
    }

    fn queued_frames(&self) -> usize {
        self.ring.len_frames()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn null_sink_consumes_everything() {
        let mut s = NullSink::new(48_000, 2);
        let block = vec![0.1f32; 480 * 2];
        let accepted = s.write(&block);
        assert_eq!(accepted, 480);
        assert_eq!(s.written_frames, 480);
        assert_eq!(s.queued_frames(), 0, "null sink drains immediately");
    }

    #[test]
    fn paused_sink_rejects_audio() {
        let mut s = NullSink::new(48_000, 2);
        s.set_paused(true);
        assert_eq!(s.write(&vec![0.5f32; 64]), 0);
        s.set_paused(false);
        assert!(s.write(&vec![0.5f32; 64]) > 0);
    }

    #[test]
    fn volume_is_applied_before_write() {
        let mut s = NullSink::new(48_000, 2);
        s.mixer_mut().set_volume(0);
        // Gain 0 -> mixer zeroes the block; frames are still accepted.
        assert_eq!(s.write(&vec![1.0f32; 32]), 16);
    }

    #[test]
    fn stop_clears_queue() {
        let mut s = NullSink::new(48_000, 2);
        s.write(&vec![0.2f32; 32]);
        s.stop();
        assert_eq!(s.queued_frames(), 0);
    }
}
