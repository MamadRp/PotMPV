//! Keyboard bindings.
//!
//! The defaults mirror PotMPV's documented hotkeys (space = play/pause,
//! left/right = seek, up/down = volume, F = fullscreen, ...), so a user
//! moving from the Windows player finds the same muscle memory on Linux.

use pot_core::commands::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Key {
    Space,
    Left,
    Right,
    Up,
    Down,
    PageUp,
    PageDown,
    Home,
    End,
    Enter,
    Paste,
    Escape,
    Tab,
    Backspace,
    Delete,
    F,
    F3,
    F4,
    F5,
    F6,
    F11,
    S,
    B,
    A,
    N,
    P,
    M,
    V,
    Q,
    /// Any other key, identified by its character where printable.
    Char(char),
}

/// Normalise a key so the letter bindings work no matter who produced it.
///
/// The window backend reports printable keys as `Key::Char('s')`, while the
/// hotkey table is written against the dedicated `Key::S` variants — without
/// this, *every* letter binding (screenshot, mute, next, quit, ...) would be
/// dead when driven from a real window.
pub fn normalize(key: Key) -> Key {
    match key {
        Key::Char(c) if c.is_ascii_alphabetic() => match c.to_ascii_uppercase() {
            'A' => Key::A,
            'B' => Key::B,
            'F' => Key::F,
            'M' => Key::M,
            'N' => Key::N,
            'P' => Key::P,
            'Q' => Key::Q,
            'S' => Key::S,
            other => Key::Char(other.to_ascii_lowercase()),
        },
        other => other,
    }
}

/// Map a key press to the command it triggers (None = no binding).
pub fn key_to_command(key: Key) -> Option<Command> {
    use Command::*;
    match normalize(key) {
        Key::Space => Some(TogglePlay),
        Key::Left => Some(SeekBackward),
        Key::Right => Some(SeekForward),
        Key::PageUp | Key::PageDown => Some(SeekRelative {
            delta_ms: if key == Key::PageUp { 60_000 } else { -60_000 },
        }),
        Key::Up => Some(VolumeUp),
        Key::Down => Some(VolumeDown),
        Key::Home => Some(First),
        Key::End => Some(Last),
        Key::F | Key::F11 => Some(ToggleFullscreen),
        Key::S => Some(Screenshot),
        Key::B => Some(AddBookmark),
        Key::A => Some(ToggleAbRepeat),
        Key::N => Some(Next),
        Key::P => Some(Previous),
        Key::M => Some(ToggleMute),
        Key::V | Key::Char('v') => Some(ToggleSubtitle),
        Key::Q | Key::Escape => Some(Exit),
        Key::Char('+') | Key::Char('=') => Some(SpeedUp),
        Key::Char('-') | Key::Char('_') => Some(SpeedDown),
        Key::Char('[') => Some(SeekRelative { delta_ms: -5_000 }),
        Key::Char(']') => Some(SeekRelative { delta_ms: 5_000 }),
        Key::Char('r') => Some(ToggleRepeat),
        Key::Char('z') => Some(ToggleShuffle),
        Key::Char('c') => Some(CycleSubtitle { delta: 1 }),
        Key::Char('d') => Some(CycleAudio),
        Key::Char('g') => Some(SubDelayStep { delta_ms: -100 }),
        Key::Char('h') => Some(SubDelayStep { delta_ms: 100 }),
        Key::Char('j') => Some(AudioDelayStep { delta_ms: -100 }),
        Key::Char('k') => Some(AudioDelayStep { delta_ms: 100 }),
        Key::Char('u') => Some(PrevChapter),
        Key::Char('i') => Some(NextChapter),
        Key::Char('e') => Some(CycleAspect),
        Key::Char('w') => Some(CycleRotate),
        Key::Char('y') => Some(ToggleDeinterlace),
        Key::Char('l') => Some(LoadSubtitle),
        Key::Char('o') => Some(Open),
        // Window size like PotPlayer: 1..4 = 50/100/150/200% of the
        // video, 5 (or 0) = fit the screen, aspect always kept.
        Key::Char('1') => Some(WindowSize { percent: 50 }),
        Key::Char('2') => Some(WindowSize { percent: 100 }),
        Key::Char('3') => Some(WindowSize { percent: 150 }),
        Key::Char('4') => Some(WindowSize { percent: 200 }),
        Key::Char('5') | Key::Char('0') => Some(WindowSize { percent: 0 }),
        Key::Tab => Some(TogglePlaylist),
        // Menu-labelled function keys (were printed but dead).
        Key::F3 => Some(Open),
        Key::F4 => Some(Stop),
        Key::F5 => Some(ShowSettings),
        Key::F6 => Some(TogglePlaylist),
        // Original sync keys: ,/. subtitle sync, Shift+,/. (< >) audio
        // sync, / resets subtitle sync, Shift+/ (?) resets audio sync.
        Key::Char(',') => Some(SubDelayStep { delta_ms: -100 }),
        Key::Char('.') => Some(SubDelayStep { delta_ms: 100 }),
        Key::Char('<') => Some(AudioDelayStep { delta_ms: -100 }),
        Key::Char('>') => Some(AudioDelayStep { delta_ms: 100 }),
        Key::Char('/') => Some(SubDelayReset),
        Key::Char('?') => Some(AudioDelayReset),
        Key::Char(';') => Some(FrameStep { frames: -1 }),
        Key::Char('\'') => Some(SubDelayStep { delta_ms: 100 }),
        _ => None,
    }
}

/// Resolve a key through a user override table first, then the defaults.
/// Overrides are keyed by name so they round-trip through the TOML config.
pub fn resolve_binding(key: Key, overrides: &[(String, String)]) -> Option<Command> {
    let key = normalize(key);
    let name = key_name(key);
    for (k, cmd_name) in overrides {
        if k.eq_ignore_ascii_case(name) {
            return Some(Command::from_name(cmd_name));
        }
    }
    key_to_command(key)
}

/// Stable name for a key, used as the config override key.
pub fn key_name(key: Key) -> &'static str {
    match normalize(key) {
        Key::Space => "Space",
        Key::Left => "Left",
        Key::Right => "Right",
        Key::Up => "Up",
        Key::Down => "Down",
        Key::PageUp => "PageUp",
        Key::PageDown => "PageDown",
        Key::Home => "Home",
        Key::End => "End",
        Key::Enter => "Enter",
        Key::Paste => "Paste",
        Key::Escape => "Escape",
        Key::Tab => "Tab",
        Key::Backspace => "Backspace",
        Key::Delete => "Delete",
        Key::F => "F",
        Key::F3 => "F3",
        Key::F4 => "F4",
        Key::F5 => "F5",
        Key::F6 => "F6",
        Key::F11 => "F11",
        Key::S => "S",
        Key::B => "B",
        Key::A => "A",
        Key::N => "N",
        Key::P => "P",
        Key::M => "M",
        Key::V => "V",
        Key::Q => "Q",
        Key::Char(_) => "Char",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pot_core::commands::Command;

    #[test]
    fn space_toggles_playback() {
        assert_eq!(key_to_command(Key::Space), Some(Command::TogglePlay));
    }

    #[test]
    fn arrows_drive_seek_and_volume() {
        assert_eq!(key_to_command(Key::Left), Some(Command::SeekBackward));
        assert_eq!(key_to_command(Key::Right), Some(Command::SeekForward));
        assert_eq!(key_to_command(Key::Up), Some(Command::VolumeUp));
        assert_eq!(key_to_command(Key::Down), Some(Command::VolumeDown));
    }

    #[test]
    fn page_keys_seek_a_minute() {
        assert_eq!(
            key_to_command(Key::PageUp),
            Some(Command::SeekRelative { delta_ms: 60_000 })
        );
        assert_eq!(
            key_to_command(Key::PageDown),
            Some(Command::SeekRelative { delta_ms: -60_000 })
        );
    }

    #[test]
    fn fullscreen_and_mute_bindings() {
        assert_eq!(key_to_command(Key::F), Some(Command::ToggleFullscreen));
        assert_eq!(key_to_command(Key::F11), Some(Command::ToggleFullscreen));
        assert_eq!(key_to_command(Key::M), Some(Command::ToggleMute));
    }

    #[test]
    fn speed_keys_and_quit() {
        assert_eq!(key_to_command(Key::Char('+')), Some(Command::SpeedUp));
        assert_eq!(key_to_command(Key::Char('-')), Some(Command::SpeedDown));
        assert_eq!(key_to_command(Key::Escape), Some(Command::Exit));
        assert_eq!(key_to_command(Key::Char('q')), Some(Command::Exit));
    }

    #[test]
    fn unbound_keys_map_to_none() {
        assert_eq!(key_to_command(Key::Char('x')), None);
        assert_eq!(key_to_command(Key::Tab), Some(Command::TogglePlaylist));
        assert_eq!(
            key_to_command(Key::Char('g')),
            Some(Command::SubDelayStep { delta_ms: -100 })
        );
        assert_eq!(
            key_to_command(Key::Char('h')),
            Some(Command::SubDelayStep { delta_ms: 100 })
        );
        assert_eq!(
            key_to_command(Key::Char('.')),
            Some(Command::SubDelayStep { delta_ms: 100 })
        );
        assert_eq!(
            key_to_command(Key::Char(',')),
            Some(Command::SubDelayStep { delta_ms: -100 })
        );
        assert_eq!(
            key_to_command(Key::Char('c')),
            Some(Command::CycleSubtitle { delta: 1 })
        );
    }

    #[test]
    fn overrides_beat_defaults() {
        let overrides = vec![("Space".to_string(), "ID_STOP".to_string())];
        assert_eq!(
            resolve_binding(Key::Space, &overrides),
            Some(Command::Stop),
            "user override wins over the default TogglePlay"
        );
        // Keys without an override still fall through to the default table.
        assert_eq!(
            resolve_binding(Key::M, &overrides),
            Some(Command::ToggleMute)
        );
    }

    #[test]
    fn override_names_are_case_insensitive() {
        let overrides = vec![("space".to_string(), "ID_VOLUME_MUTE".to_string())];
        assert_eq!(
            resolve_binding(Key::Space, &overrides),
            Some(Command::ToggleMute)
        );
    }

    #[test]
    fn window_size_keys() {
        assert_eq!(key_to_command(Key::Char('1')), Some(Command::WindowSize { percent: 50 }));
        assert_eq!(key_to_command(Key::Char('2')), Some(Command::WindowSize { percent: 100 }));
        assert_eq!(key_to_command(Key::Char('3')), Some(Command::WindowSize { percent: 150 }));
        assert_eq!(key_to_command(Key::Char('4')), Some(Command::WindowSize { percent: 200 }));
        assert_eq!(key_to_command(Key::Char('5')), Some(Command::WindowSize { percent: 0 }));
    }
}
