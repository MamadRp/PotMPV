//! Real audio-device smoke test — the one test that must run on Linux to
//! prove the output path (PipeWire/ALSA via cpal) actually works.
//!
//! Ignored by default so headless machines (CI, servers without a sound
//! card) never fail on it. Run it explicitly:
//!
//! ```sh
//! cargo test -p pot-audio --test device -- --ignored --nocapture
//! ```

#![cfg(feature = "cpal-backend")]

use std::time::Duration;

use pot_audio::cpal_sink::CpalSink;
use pot_audio::sink::AudioSink;

use cpal::traits::{DeviceTrait, HostTrait};

/// Open the default output device, queue a real tone, and prove the device
/// drained it — this exercises the full callback/ring/resampler path that
/// no unit test can reach without hardware.
#[test]
#[ignore = "needs a real audio output device"]
fn default_device_opens_queues_and_drains() {
    let mut sink = match CpalSink::open_default(44_100, 2) {
        Ok(s) => s,
        Err(e) => panic!(
            "no usable audio output device: {e} — check that PipeWire/PulseAudio/ALSA is running"
        ),
    };

    let info = sink.info().clone();
    assert!(
        info.sample_rate >= 8_000,
        "implausible device rate {info:?}"
    );
    assert!(info.channels >= 1, "device reports no channels: {info:?}");
    eprintln!("device: {info:?}");

    // 100 ms of a 440 Hz stereo tone at 44.1 kHz (deliberately a different
    // rate than most devices, so the resampler is exercised too).
    let tone: Vec<f32> = (0..4_410)
        .flat_map(|i| {
            let v = (i as f32 * 440.0 * 2.0 * std::f32::consts::PI / 44_100.0).sin() * 0.2;
            [v, v]
        })
        .collect();
    let written = sink.write(&tone);
    assert!(written > 0, "samples must queue to the device");
    assert!(
        sink.queued_frames() > 0,
        "ring must hold the written frames"
    );

    // 100 ms of content: after 400 ms a healthy device has consumed it all.
    // (Underrun counting is deliberately not asserted: the callback starts
    // on an empty ring in `open_default`, so an idle stream always
    // accumulates silence-fills — that is its designed behaviour.)
    std::thread::sleep(Duration::from_millis(400));
    let left = sink.queued_frames();
    assert!(
        left * 10 < written,
        "device is not draining the ring: {left}/{written} frames still queued after 400 ms"
    );

    sink.stop();
    assert_eq!(sink.queued_frames(), 0, "stop() must clear the ring");
}

/// Enumerate output devices like PotMPV's audio-renderer list.
/// Informational: prints what cpal sees, fails only if enumeration itself
/// breaks (an ALSA setup with zero cards is a valid result).
#[test]
#[ignore = "device enumeration is informational"]
fn list_output_devices() {
    let host = cpal::default_host();
    let devices = host
        .output_devices()
        .expect("audio host must enumerate output devices");
    let mut count = 0;
    for d in devices {
        let name = d.name().unwrap_or_else(|_| "<unnamed>".into());
        let cfg = d
            .default_output_config()
            .map(|c| format!("{} Hz, {} ch", c.sample_rate().0, c.channels()))
            .unwrap_or_else(|_| "no default config".into());
        eprintln!("output: {name} — {cfg}");
        count += 1;
    }
    eprintln!(
        "default: {:?}",
        host.default_output_device().and_then(|d| d.name().ok())
    );
    // Zero devices is allowed (headless box); the assertion is only that
    // the call itself did not error.
    let _ = count;
}
