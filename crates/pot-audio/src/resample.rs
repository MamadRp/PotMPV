//! Sample-rate conversion between the decoder's rate and the device rate.
//!
//! PotMPV resamples in its renderer when the device cannot run at the
//! source rate. This is a streaming linear interpolator: stateless across
//! blocks except for the fractional phase and the last input frame, so it
//! works on arbitrarily sized blocks without latency spikes. (A higher
//! quality windowed-sinc mode can be swapped in behind the same API.)

#[derive(Debug, Clone)]
pub struct Resampler {
    from: u32,
    to: u32,
    channels: usize,
    /// Fractional read position within the input stream (in input frames).
    pos: f64,
    /// Last input frame, held to interpolate across block boundaries.
    tail: Vec<f32>,
}

impl Resampler {
    /// Build a converter; when rates match this is a pass-through.
    pub fn new(from: u32, to: u32, channels: usize) -> Self {
        Self {
            from: from.max(1),
            to: to.max(1),
            channels: channels.max(1),
            pos: 0.0,
            tail: Vec::new(),
        }
    }

    pub fn is_passthrough(&self) -> bool {
        self.from == self.to
    }

    /// Rate the converter emits — i.e. the device rate a sink should open
    /// at when it drives output through this resampler.
    pub fn target_rate(&self) -> u32 {
        self.to
    }

    /// Rate the converter consumes.
    pub fn source_rate(&self) -> u32 {
        self.from
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    /// Output frame count for `in_frames` input frames.
    pub fn output_frames(&self, in_frames: usize) -> usize {
        if self.is_passthrough() {
            return in_frames;
        }
        ((in_frames as f64) * (self.to as f64) / (self.from as f64)).ceil() as usize
    }

    /// Convert interleaved input into `out`, appending the samples written.
    /// Returns the number of frames written.
    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) -> usize {
        let ch = self.channels;
        if input.is_empty() {
            return 0;
        }
        if self.is_passthrough() {
            out.extend_from_slice(input);
            return input.len() / ch;
        }

        let in_frames = input.len() / ch;
        let step = self.from as f64 / self.to as f64;
        let mut produced = 0usize;

        // Virtual stream = tail frame followed by this block.
        let sample_at = |idx: usize, tail: &[f32], input: &[f32]| -> Option<Vec<f32>> {
            if idx == 0 && !tail.is_empty() {
                Some(tail.to_vec())
            } else {
                let base = if tail.is_empty() { idx } else { idx - 1 };
                let start = base * ch;
                input.get(start..start + ch).map(|s| s.to_vec())
            }
        };

        while self.pos < in_frames as f64 + if self.tail.is_empty() { 0.0 } else { 1.0 } {
            let i0 = self.pos.floor() as usize;
            let frac = self.pos - i0 as f64;
            let a = match sample_at(i0, &self.tail, input) {
                Some(v) => v,
                None => break,
            };
            let b = match sample_at(i0 + 1, &self.tail, input) {
                Some(v) => v,
                None => break,
            };
            for c in 0..ch {
                out.push(a[c] * (1.0 - frac as f32) + b[c] * frac as f32);
            }
            produced += 1;
            self.pos += step;
        }

        // Advance the phase past the consumed input and keep the last frame.
        let consumed = (self.pos.floor() as usize).min(in_frames);
        self.pos -= consumed as f64;
        let last_start = (in_frames.saturating_sub(1)) * ch;
        self.tail = input[last_start..last_start + ch].to_vec();
        // Rebase: after consuming `consumed` frames, position is relative
        // to the new tail frame (which is input frame in_frames-1).
        let _ = consumed;

        produced
    }

    /// Drop state (on seek/track change).
    pub fn reset(&mut self) {
        self.pos = 0.0;
        self.tail.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passthrough_copies_exactly() {
        let mut r = Resampler::new(48_000, 48_000, 2);
        assert!(r.is_passthrough());
        let input = vec![1.0f32, -1.0, 0.5, -0.5];
        let mut out = Vec::new();
        assert_eq!(r.process(&input, &mut out), 2);
        assert_eq!(out, input);
    }

    #[test]
    fn upsample_doubles_frame_count() {
        let mut r = Resampler::new(8_000, 16_000, 1);
        let input: Vec<f32> = (0..100).map(|i| i as f32).collect();
        let mut out = Vec::new();
        let got = r.process(&input, &mut out);
        assert!(
            (got as i64 - 200).abs() <= 2,
            "expected ~200 frames, got {got}"
        );
    }

    #[test]
    fn downsample_halves_frame_count() {
        let mut r = Resampler::new(48_000, 24_000, 2);
        let input = vec![0.5f32; 480 * 2];
        let mut out = Vec::new();
        let got = r.process(&input, &mut out);
        assert!(
            (got as i64 - 240).abs() <= 2,
            "expected ~240 frames, got {got}"
        );
        assert_eq!(out.len(), got * 2);
    }

    #[test]
    fn constant_signal_stays_constant() {
        let mut r = Resampler::new(8_000, 12_000, 1);
        let input = vec![0.7f32; 240];
        let mut out = Vec::new();
        r.process(&input, &mut out);
        assert!(!out.is_empty());
        for &v in &out {
            assert!((v - 0.7).abs() < 1e-5, "interpolation drifted: {v}");
        }
    }

    #[test]
    fn reset_clears_state() {
        let mut r = Resampler::new(8_000, 16_000, 1);
        let input = vec![1.0f32; 16];
        let mut out = Vec::new();
        r.process(&input, &mut out);
        r.reset();
        assert!(r.tail.is_empty());
        assert_eq!(r.pos, 0.0);
    }
}
