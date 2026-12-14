//! Playlist with PotMPV semantics: repeat modes, shuffle with a
//! deterministic PRNG (seedable, so tests and recordings are reproducible).

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaylistItem {
    pub path: String,
    pub title: String,
    pub duration_ms: Option<u64>,
}

impl PlaylistItem {
    pub fn new(path: impl Into<String>) -> Self {
        let path = path.into();
        let title = path.rsplit(['/', '\\']).next().unwrap_or(&path).to_string();
        Self {
            path,
            title,
            duration_ms: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RepeatMode {
    #[default]
    Off,
    One,
    All,
}

#[derive(Debug, Clone)]
pub struct Playlist {
    items: Vec<PlaylistItem>,
    current: Option<usize>,
    pub repeat: RepeatMode,
    pub shuffle: bool,
    /// xorshift64* state; 0 is remapped so any seed works.
    rng: u64,
}

impl Default for Playlist {
    fn default() -> Self {
        Self::new()
    }
}

impl Playlist {
    pub fn new() -> Self {
        Self {
            items: Vec::new(),
            current: None,
            repeat: RepeatMode::Off,
            shuffle: false,
            rng: 0x9E37_79B9_7F4A_7C15,
        }
    }

    pub fn with_seed(seed: u64) -> Self {
        Self {
            rng: if seed == 0 { 1 } else { seed },
            ..Self::new()
        }
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
    pub fn items(&self) -> &[PlaylistItem] {
        &self.items
    }
    pub fn current(&self) -> Option<usize> {
        self.current
    }
    pub fn current_item(&self) -> Option<&PlaylistItem> {
        self.current.and_then(|i| self.items.get(i))
    }

    pub fn add(&mut self, item: PlaylistItem) -> usize {
        self.items.push(item);
        self.items.len() - 1
    }

    pub fn add_path(&mut self, path: impl Into<String>) -> usize {
        self.add(PlaylistItem::new(path))
    }

    pub fn remove(&mut self, index: usize) -> Option<PlaylistItem> {
        if index >= self.items.len() {
            return None;
        }
        let removed = self.items.remove(index);
        self.current = match self.current {
            Some(c) if c == index => None,
            Some(c) if c > index => Some(c - 1),
            other => other,
        };
        Some(removed)
    }

    pub fn clear(&mut self) {
        self.items.clear();
        self.current = None;
    }

    /// Select a track; returns the selected index, or None when out of range.
    pub fn select(&mut self, index: usize) -> Option<usize> {
        if index < self.items.len() {
            self.current = Some(index);
            Some(index)
        } else {
            None
        }
    }

    /// Record a resolved duration (probe result or playback discovery).
    pub fn set_duration(&mut self, index: usize, ms: u64) {
        if let Some(item) = self.items.get_mut(index) {
            item.duration_ms = Some(ms);
        }
    }

    fn next_raw(&self) -> Option<usize> {
        let len = self.items.len();
        if len == 0 {
            return None;
        }
        let cur = self.current?;
        if self.shuffle && len > 1 {
            // Pick a different index deterministically.
            let mut r = self.rng;
            for _ in 0..8 {
                r ^= r << 13;
                r ^= r >> 7;
                r ^= r << 17;
                let cand = (r % (len as u64 - 1)) as usize;
                let cand = if cand >= cur { cand + 1 } else { cand };
                if cand < len {
                    return Some(cand);
                }
            }
            return Some((cur + 1) % len);
        }
        match cur + 1 {
            n if n < len => Some(n),
            _ => match self.repeat {
                RepeatMode::All => Some(0),
                _ => None,
            },
        }
    }

    /// Advance the cursor honouring repeat/shuffle. None means playback
    /// finished (no auto-advance).
    pub fn advance(&mut self) -> Option<usize> {
        if self.items.is_empty() {
            return None;
        }
        if self.repeat == RepeatMode::One && self.current.is_some() {
            return self.current;
        }
        let next = match self.current {
            None => Some(0),
            Some(_) => self.next_raw(),
        };
        if let Some(n) = next {
            if self.shuffle && self.items.len() > 1 {
                let mut r = self.rng;
                r ^= r << 13;
                r ^= r >> 7;
                r ^= r << 17;
                self.rng = if r == 0 { 1 } else { r };
            }
            self.current = Some(n);
        }
        next
    }

    /// Step backwards; wraps to the last item at the start.
    pub fn previous(&mut self) -> Option<usize> {
        if self.items.is_empty() {
            return None;
        }
        let prev = match self.current {
            None => Some(self.items.len() - 1),
            Some(0) => Some(self.items.len() - 1),
            Some(c) => Some(c - 1),
        };
        self.current = prev;
        prev
    }

    pub fn toggle_shuffle(&mut self) -> bool {
        self.shuffle = !self.shuffle;
        self.shuffle
    }

    pub fn cycle_repeat(&mut self) -> RepeatMode {
        self.repeat = match self.repeat {
            RepeatMode::Off => RepeatMode::All,
            RepeatMode::All => RepeatMode::One,
            RepeatMode::One => RepeatMode::Off,
        };
        self.repeat
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filled(n: usize) -> Playlist {
        let mut p = Playlist::new();
        for i in 0..n {
            p.add_path(format!("/media/track{i}.mkv"));
        }
        p.select(0);
        p
    }

    #[test]
    fn advances_sequentially_then_stops() {
        let mut p = filled(3);
        assert_eq!(p.advance(), Some(1));
        assert_eq!(p.advance(), Some(2));
        assert_eq!(p.advance(), None, "repeat off stops at end");
    }

    #[test]
    fn repeat_all_wraps() {
        let mut p = filled(3);
        p.repeat = RepeatMode::All;
        p.select(2);
        assert_eq!(p.advance(), Some(0));
    }

    #[test]
    fn repeat_one_stays() {
        let mut p = filled(3);
        p.repeat = RepeatMode::One;
        p.select(1);
        assert_eq!(p.advance(), Some(1));
    }

    #[test]
    fn shuffle_never_repeats_current_and_is_deterministic() {
        let mut a = filled(5);
        a.shuffle = true;
        let mut b = Playlist::with_seed(a.rng);
        for i in 0..5 {
            b.add_path(format!("/media/track{i}.mkv"));
        }
        b.select(0);
        b.shuffle = true;
        let seq_a: Vec<_> = (0..4).map(|_| a.advance().unwrap()).collect();
        let seq_b: Vec<_> = (0..4).map(|_| b.advance().unwrap()).collect();
        assert_eq!(seq_a, seq_b, "same seed, same order");
        // "No immediate self-repeat": the first step must leave the current
        // track, and no two consecutive steps may land on the same index.
        assert_ne!(seq_a[0], 0, "first step leaves the current track");
        assert!(
            seq_a.windows(2).all(|w| w[0] != w[1]),
            "no consecutive self-repeat: {seq_a:?}"
        );
    }

    #[test]
    fn previous_wraps_to_end() {
        let mut p = filled(3);
        assert_eq!(p.previous(), Some(2));
    }

    #[test]
    fn remove_updates_cursor() {
        let mut p = filled(3);
        p.select(2);
        p.remove(0);
        assert_eq!(p.current(), Some(1));
        p.remove(1);
        assert_eq!(p.current(), None);
    }

    #[test]
    fn title_is_basename() {
        let i = PlaylistItem::new("C:\\videos\\Movie Part 1.mkv");
        assert_eq!(i.title, "Movie Part 1.mkv");
    }
}
