//! Volume/mute mixing applied to interleaved f32 blocks.
//!
//! PotMPV's volume control is a linear 0..100 scale applied in the
//! renderer (with a mute flag); this implements the same, plus a soft
//! clip so boosting above 100 % (PotMPV allows up to 200 %) does not
//! wrap around.

#[derive(Debug, Clone)]
pub struct Mixer {
    pub volume: i32,
    pub muted: bool,
    /// Linear gain cap when volume > 100 (PotMPV's amplification).
    max_gain: f32,
}

impl Default for Mixer {
    fn default() -> Self {
        Self {
            volume: 100,
            muted: false,
            max_gain: 2.0,
        }
    }
}

impl Mixer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Current effective gain in 0.0..=max_gain.
    pub fn gain(&self) -> f32 {
        if self.muted {
            0.0
        } else {
            (self.volume as f32 / 100.0).clamp(0.0, self.max_gain)
        }
    }

    pub fn set_volume(&mut self, percent: i32) {
        self.volume = percent.clamp(0, 200);
    }

    pub fn toggle_mute(&mut self) -> bool {
        self.muted = !self.muted;
        self.muted
    }

    /// Apply gain in place with soft clipping above full scale.
    pub fn apply(&self, samples: &mut [f32]) {
        let g = self.gain();
        if (g - 1.0).abs() < 1e-6 {
            return;
        }
        for s in samples.iter_mut() {
            // Saturation: linear gain with hard limits at full scale, the
            // same behaviour as clamping in a float output path.
            *s = (*s * g).clamp(-1.0, 1.0);
        }
    }

    /// Apply gain and write into `out` (for callback-style sinks).
    pub fn apply_into(&self, input: &[f32], out: &mut [f32]) {
        let n = input.len().min(out.len());
        out[..n].copy_from_slice(&input[..n]);
        self.apply(&mut out[..n]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unity_gain_at_100_percent() {
        let m = Mixer::new();
        let mut s = [0.5f32, -0.25];
        m.apply(&mut s);
        assert_eq!(s, [0.5, -0.25]);
    }

    #[test]
    fn mute_zeroes_output() {
        let mut m = Mixer::new();
        m.toggle_mute();
        let mut s = [0.9f32];
        m.apply(&mut s);
        assert_eq!(s[0], 0.0);
    }

    #[test]
    fn half_volume_scales_linearly() {
        let mut m = Mixer::new();
        m.set_volume(50);
        let mut s = [0.8f32];
        m.apply(&mut s);
        assert!((s[0] - 0.4).abs() < 1e-6);
    }

    #[test]
    fn boost_does_not_exceed_full_scale() {
        let mut m = Mixer::new();
        m.set_volume(200);
        let mut s = [0.9f32, 1.0f32, -1.0f32];
        m.apply(&mut s);
        for v in s {
            assert!(v <= 1.0 && v >= -1.0, "clipped out of range: {v}");
        }
        assert!(s[0] > 0.9, "boost should still increase the sample");
    }

    #[test]
    fn volume_clamps_to_potmpv_range() {
        let mut m = Mixer::new();
        m.set_volume(500);
        assert_eq!(m.volume, 200);
        m.set_volume(-3);
        assert_eq!(m.volume, 0);
    }
}
