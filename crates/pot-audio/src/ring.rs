//! Lock-free-ish single-producer/single-consumer ring buffer for audio.
//!
//! PotMPV keeps a small decoded-audio queue in front of each renderer;
//! the size here is deliberately bounded (default ~200 ms) so memory stays
//! flat regardless of stream bitrate — the "low RAM" requirement. The
//! consumer side runs on the audio device callback, the producer on the
//! decode thread; indices are plain atomics with acquire/release ordering.

use std::sync::atomic::{AtomicUsize, Ordering};

pub struct AudioRing {
    buf: Vec<f32>,
    capacity: usize,
    head: AtomicUsize, // next write position
    tail: AtomicUsize, // next read position
    channels: usize,
}

impl AudioRing {
    /// Create a ring holding `capacity_frames` frames per channel.
    pub fn new(capacity_frames: usize, channels: usize) -> Self {
        let channels = channels.max(1);
        // No hidden floor: production callers already pass ~200 ms worth of
        // frames, and a floor here would silently inflate small rings (which
        // the wraparound/underrun tests rely on being exact).
        let capacity = capacity_frames.max(1) * channels;
        Self {
            buf: vec![0.0; capacity],
            capacity,
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
            channels,
        }
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    pub fn capacity_frames(&self) -> usize {
        self.capacity / self.channels
    }

    /// Frames currently buffered.
    pub fn len_frames(&self) -> usize {
        let head = self.head.load(Ordering::Acquire);
        let tail = self.tail.load(Ordering::Acquire);
        (head - tail) / self.channels
    }

    pub fn is_empty(&self) -> bool {
        self.len_frames() == 0
    }

    pub fn is_full(&self) -> bool {
        self.len_frames() >= self.capacity_frames()
    }

    /// Write interleaved samples; returns the number of frames actually
    /// written (fewer when the ring is full — the caller drops the rest).
    pub fn write(&mut self, samples: &[f32]) -> usize {
        let frames = samples.len() / self.channels;
        if frames == 0 {
            return 0;
        }
        let head = self.head.load(Ordering::Relaxed);
        let tail = self.tail.load(Ordering::Acquire);
        let free = self.capacity - (head - tail);
        let write_frames = frames.min(free / self.channels);
        if write_frames == 0 {
            return 0;
        }
        for i in 0..write_frames * self.channels {
            let pos = (head + i) % self.capacity;
            self.buf[pos] = samples[i];
        }
        self.head
            .store(head + write_frames * self.channels, Ordering::Release);
        write_frames
    }

    /// Read up to `frames` frames of interleaved samples into `out`.
    /// Returns the number of frames read (0 at underrun).
    pub fn read(&mut self, out: &mut [f32], frames: usize) -> usize {
        let want = frames * self.channels;
        let head = self.head.load(Ordering::Acquire);
        let tail = self.tail.load(Ordering::Relaxed);
        let avail = head - tail;
        let take = want.min(avail);
        if take == 0 {
            return 0;
        }
        for i in 0..take {
            let pos = (tail + i) % self.capacity;
            out[i] = self.buf[pos];
        }
        self.tail.store(tail + take, Ordering::Release);
        take / self.channels
    }

    /// Discard everything (on seek or track change).
    pub fn clear(&mut self) {
        let head = self.head.load(Ordering::Acquire);
        self.tail.store(head, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_then_read_roundtrip() {
        // 4 frames of stereo = 8 samples of capacity.
        let mut r = AudioRing::new(4, 2);
        let frames: Vec<f32> = (0..8).flat_map(|i| [i as f32, -(i as f32)]).collect();
        assert_eq!(r.write(&frames), 4, "capacity is 4 frames here");
        assert_eq!(r.write(&frames[8..]), 0, "ring is full");

        let mut out = vec![0.0f32; 8];
        let got = r.read(&mut out, 4);
        assert_eq!(got, 4);
        assert_eq!(&out[..8], &frames[..8]);
        assert!(r.is_empty());
    }

    #[test]
    fn partial_write_when_space_runs_out() {
        let mut r = AudioRing::new(4, 1);
        let data = vec![1.0f32; 10];
        assert_eq!(r.write(&data), 4);
        assert!(r.is_full());
    }

    #[test]
    fn read_returns_available_on_underrun() {
        let mut r = AudioRing::new(8, 1);
        r.write(&[1.0, 2.0]);
        let mut out = vec![0.0f32; 8];
        assert_eq!(r.read(&mut out, 8), 2, "only two frames buffered");
        assert_eq!(&out[..2], &[1.0, 2.0]);
        assert_eq!(r.read(&mut out, 8), 0, "empty ring reads nothing");
    }

    #[test]
    fn clear_discards_buffered_audio() {
        let mut r = AudioRing::new(8, 2);
        r.write(&[0.5; 8]);
        assert!(r.len_frames() > 0);
        r.clear();
        assert_eq!(r.len_frames(), 0);
    }

    #[test]
    fn wraparound_keeps_data_intact() {
        let mut r = AudioRing::new(4, 1);
        // Fill, drain, refill so head/tail cross the physical end.
        r.write(&[1.0, 2.0, 3.0, 4.0]);
        let mut out = vec![0.0f32; 4];
        r.read(&mut out, 3);
        r.write(&[5.0, 6.0]);
        let mut out2 = vec![0.0f32; 4];
        assert_eq!(r.read(&mut out2, 3), 3);
        assert_eq!(&out2[..3], &[4.0, 5.0, 6.0]);
    }
}
