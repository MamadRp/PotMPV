//! cpal-backed system audio output: WASAPI on Windows, PipeWire/ALSA on
//! Linux, CoreAudio on macOS — the direct counterpart of PotMPV's
//! renderer list (WASAPI / DirectSound / ASIO).
//!
//! The device callback is deliberately dumb: it locks a small shared ring,
//! copies samples out, and silence-fills on underrun. All policy — volume,
//! mute, resampling, pause — happens on the write side in the decode
//! thread, so the real-time path never allocates or blocks on I/O.

use std::sync::{Arc, Mutex};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Stream, StreamConfig};

use crate::mixer::Mixer;
use crate::resample::Resampler;
use crate::ring::AudioRing;
use crate::sink::{AudioSink, SinkInfo};

/// State shared between the decode thread and the device callback.
pub struct Shared {
    /// Device-rate, interleaved samples.
    pub ring: AudioRing,
    pub channels: usize,
    pub paused: bool,
    /// Counted whenever the callback had to silence-fill.
    pub underruns: u64,
}

impl Shared {
    fn new(capacity_frames: usize, channels: usize) -> Self {
        Self {
            ring: AudioRing::new(capacity_frames, channels),
            channels,
            paused: false,
            underruns: 0,
        }
    }
}

/// Push decoded audio through the shared state: apply volume/mute, resample
/// to the device rate, then queue. Split out so it can be unit-tested
/// without a sound card.
pub fn push_samples(
    shared: &Mutex<Shared>,
    resampler: &mut Resampler,
    mixer: &Mixer,
    samples: &[f32],
    src_rate: u32,
) -> usize {
    let mut gain_applied = samples.to_vec();
    mixer.apply(&mut gain_applied);

    let device_rate = resampler.target_rate();

    if src_rate == device_rate || resampler.is_passthrough() {
        let mut sh = shared.lock().expect("shared audio state poisoned");
        return sh.ring.write(&gain_applied);
    }

    let channels = resampler.channels().max(1);
    let mut out =
        Vec::with_capacity(resampler.output_frames(gain_applied.len() / channels + 1) * channels);
    let frames = resampler.process(&gain_applied, &mut out);
    let mut sh = shared.lock().expect("shared audio state poisoned");
    sh.ring.write(&out);
    frames
}

/// Real device sink.
pub struct CpalSink {
    info: SinkInfo,
    shared: Arc<Mutex<Shared>>,
    /// Kept alive to keep the callback running; dropped on `stop`.
    stream: Option<Stream>,
    resampler: Resampler,
    mixer: Mixer,
    src_rate: u32,
    src_channels: u16,
}

impl CpalSink {
    /// Open the system default output device at its preferred format.
    pub fn open_default(src_rate: u32, src_channels: u16) -> Result<Self, String> {
        Self::open(None, src_rate, src_channels)
    }

    /// Open a device whose name contains `name_filter` (case-insensitive),
    /// or the default when `None` — PotMPV's audio-renderer list works
    /// the same way.
    pub fn open(
        name_filter: Option<&str>,
        src_rate: u32,
        src_channels: u16,
    ) -> Result<Self, String> {
        let host = cpal::default_host();
        let device = match name_filter {
            Some(want) => host
                .output_devices()
                .map_err(|e| e.to_string())?
                .find(|d| {
                    d.name()
                        .map(|n| n.to_ascii_lowercase().contains(&want.to_ascii_lowercase()))
                        .unwrap_or(false)
                })
                .ok_or_else(|| format!("no audio output device matching `{want}`"))?,
            None => host
                .default_output_device()
                .ok_or_else(|| "no default audio output device".to_string())?,
        };

        let supported = device.default_output_config().map_err(|e| e.to_string())?;
        let sample_format = supported.sample_format();
        let config: StreamConfig = supported.into();

        let channels = config.channels as usize;
        let device_rate = config.sample_rate.0;
        let device_name = device.name().unwrap_or_else(|_| "unknown".into());

        // 500 ms of device-side buffering. The decode thread keeps a much
        // smaller high-water mark queued (see the CLI loop); the extra room
        // means a scheduling hiccup cannot force us to drop decoded audio.
        let capacity_frames = (device_rate as usize / 2).max(2048);
        let shared = Arc::new(Mutex::new(Shared::new(capacity_frames, channels)));

        let callback_shared = Arc::clone(&shared);
        let err_shared = Arc::clone(&shared);
        let stream = device
            .build_output_stream(
                &config,
                move |data: &mut [f32], _| fill_callback(data, &callback_shared),
                move |e| {
                    if let Ok(mut sh) = err_shared.lock() {
                        sh.underruns += 1;
                    }
                    eprintln!("pot: audio device error: {e}");
                },
                None,
            )
            .map_err(|e| match sample_format {
                // build_output_stream::<f32> above; other formats need a
                // conversion path, reported clearly rather than guessed.
                _ => format!("cannot open audio stream ({device_name}, {sample_format:?}): {e}"),
            })?;
        stream.play().map_err(|e| e.to_string())?;

        Ok(Self {
            info: SinkInfo {
                sample_rate: device_rate,
                channels: config.channels,
                name: device_name,
            },
            shared,
            stream: Some(stream),
            resampler: Resampler::new(src_rate, device_rate, src_channels.max(1) as usize),
            mixer: Mixer::new(),
            src_rate,
            src_channels,
        })
    }

    /// Volume/mute control (shared with the engine's command layer).
    pub fn mixer(&self) -> &Mixer {
        &self.mixer
    }

    pub fn mixer_mut(&mut self) -> &mut Mixer {
        &mut self.mixer
    }

    /// Number of times the device had to be silence-filled.
    pub fn underruns(&self) -> u64 {
        self.shared.lock().map(|s| s.underruns).unwrap_or(0)
    }

    /// Match the resampler to the format the decoder actually emits.
    ///
    /// `open` has to guess the source rate before the device exists. Once
    /// the device rate is known the decoder is restarted at exactly that
    /// rate, so the resampler must become a pass-through — otherwise the
    /// same samples are resampled twice and audio drifts/slows down.
    pub fn set_source_format(&mut self, rate: u32, channels: u16) {
        self.src_rate = rate.max(1);
        self.src_channels = channels.max(1);
        self.resampler = Resampler::new(
            self.src_rate,
            self.info.sample_rate,
            self.src_channels as usize,
        );
        if let Ok(mut sh) = self.shared.lock() {
            sh.ring.clear();
        }
    }

    /// Decoder-side channel count this sink was configured with.
    pub fn src_channels(&self) -> u16 {
        self.src_channels
    }

    /// Decoder-side sample rate this sink was configured with.
    pub fn src_rate(&self) -> u32 {
        self.src_rate
    }
}

/// The real-time callback: copy out of the ring, silence on underrun.
fn fill_callback(data: &mut [f32], shared: &Arc<Mutex<Shared>>) {
    let mut sh = match shared.lock() {
        Ok(s) => s,
        Err(_) => {
            data.fill(0.0);
            return;
        }
    };
    if sh.paused {
        data.fill(0.0);
        return;
    }
    let channels = sh.channels.max(1);
    let frames_wanted = data.len() / channels;
    let got = sh.ring.read(data, frames_wanted);
    if got < frames_wanted {
        // Partial (or total) underrun: pad with silence so the device never
        // replays stale samples.
        let start = got * channels;
        if start < data.len() {
            data[start..].fill(0.0);
        }
        sh.underruns += 1;
    }
}

impl AudioSink for CpalSink {
    fn info(&self) -> &SinkInfo {
        &self.info
    }

    fn write(&mut self, samples: &[f32]) -> usize {
        push_samples(
            &self.shared,
            &mut self.resampler,
            &self.mixer,
            samples,
            self.src_rate,
        )
    }

    fn set_paused(&mut self, paused: bool) {
        if let Ok(mut sh) = self.shared.lock() {
            sh.paused = paused;
        }
    }

    fn set_source_format(&mut self, rate: u32, channels: u16) {
        CpalSink::set_source_format(self, rate, channels);
    }

    fn flush(&mut self) {
        if let Ok(mut sh) = self.shared.lock() {
            sh.ring.clear();
        }
        self.resampler.reset();
    }

    fn stop(&mut self) {
        if let Ok(mut sh) = self.shared.lock() {
            sh.ring.clear();
        }
        // Dropping the stream closes the device.
        self.stream = None;
    }

    fn queued_frames(&self) -> usize {
        self.shared.lock().map(|s| s.ring.len_frames()).unwrap_or(0)
    }
}

impl Drop for CpalSink {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sink::AudioSink;

    fn shared(rate: u32, channels: usize) -> Arc<Mutex<Shared>> {
        Arc::new(Mutex::new(Shared::new(rate as usize / 5, channels)))
    }

    #[test]
    fn callback_silence_fills_on_underrun() {
        let sh = shared(48_000, 2);
        let mut data = vec![0.5f32; 64];
        fill_callback(&mut data, &sh);
        assert!(data.iter().all(|&v| v == 0.0), "empty ring => silence");
        assert_eq!(sh.lock().unwrap().underruns, 1);
    }

    #[test]
    fn callback_copies_queued_samples_then_pads() {
        let sh = shared(48_000, 2);
        {
            let mut s = sh.lock().unwrap();
            // 16 samples / 2 ch = 8 frames queued.
            s.ring.write(&[0.25f32; 16]);
        }
        // Device asks for 16 frames (32 samples): half real, half pad.
        let mut data = vec![0.0f32; 32];
        fill_callback(&mut data, &sh);
        assert_eq!(&data[..16], &[0.25f32; 16], "queued samples come out");
        assert!(
            data[16..].iter().all(|&v| v == 0.0),
            "the unfilled half is silence"
        );
        assert_eq!(sh.lock().unwrap().underruns, 1, "one partial underrun");
    }

    #[test]
    fn paused_callback_outputs_silence_without_consuming() {
        let sh = shared(48_000, 2);
        {
            let mut s = sh.lock().unwrap();
            s.ring.write(&[0.9f32; 32]);
            s.paused = true;
        }
        let mut data = vec![0.5f32; 16];
        fill_callback(&mut data, &sh);
        assert!(data.iter().all(|&v| v == 0.0));
        assert_eq!(
            sh.lock().unwrap().ring.len_frames(),
            16,
            "pause must not drop audio"
        );
    }

    #[test]
    fn push_applies_volume_before_queueing() {
        let sh = shared(48_000, 2);
        let mut r = Resampler::new(48_000, 48_000, 2);
        let mut m = Mixer::new();
        m.set_volume(0);
        let frames = push_samples(&sh, &mut r, &m, &[1.0f32; 32], 48_000);
        assert_eq!(frames, 16, "32 samples at 2 channels = 16 frames");
        let mut s = sh.lock().unwrap();
        let mut out = vec![0.0f32; 32];
        let got = s.ring.read(&mut out, 16);
        assert_eq!(got, 16);
        assert!(out.iter().all(|&v| v == 0.0), "volume 0 means silence");
    }

    #[test]
    fn push_resamples_when_rates_differ() {
        let sh = shared(48_000, 1);
        let mut r = Resampler::new(44_100, 48_000, 1);
        let m = Mixer::new();
        let input = vec![0.5f32; 441];
        let frames = push_samples(&sh, &mut r, &m, &input, 44_100);
        assert!(
            (frames as i64 - 480).abs() <= 2,
            "441 frames at 44.1 kHz -> ~480 at 48 kHz, got {frames}"
        );
    }

    #[test]
    fn sink_reports_device_info() {
        // Build the struct directly: no device needed to check the shape.
        let sink = CpalSink {
            info: SinkInfo {
                sample_rate: 48_000,
                channels: 2,
                name: "Test Device".into(),
            },
            shared: shared(48_000, 2),
            stream: None,
            resampler: Resampler::new(48_000, 48_000, 2),
            mixer: Mixer::new(),
            src_rate: 48_000,
            src_channels: 2,
        };
        assert_eq!(sink.info().sample_rate, 48_000);
        assert_eq!(sink.info().name, "Test Device");
        assert_eq!(sink.queued_frames(), 0);
    }

    #[test]
    fn stop_clears_and_closes() {
        let mut sink = CpalSink {
            info: SinkInfo {
                sample_rate: 48_000,
                channels: 2,
                name: "Test".into(),
            },
            shared: shared(48_000, 2),
            stream: None,
            resampler: Resampler::new(48_000, 48_000, 2),
            mixer: Mixer::new(),
            src_rate: 48_000,
            src_channels: 2,
        };
        sink.write(&[0.5f32; 64]);
        assert!(sink.queued_frames() > 0);
        sink.stop();
        assert_eq!(sink.queued_frames(), 0);
    }
}
