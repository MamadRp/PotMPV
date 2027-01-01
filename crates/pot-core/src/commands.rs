//! User commands, aligned with PotMPV's command-ID surface.
//!
//! PotMPV exposes 1301 command IDs (see `analysis/command-ids.txt`).
//! The names below are taken from `Menus/SimpleMenu.xml` and the extracted
//! ID inventory; numeric resource IDs are Windows-specific and are mapped by
//! name here so the same command layer drives GUI, CLI and hotkeys.

#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    Open,
    OpenUrl,
    CloseMedia,
    Play,
    Pause,
    TogglePlay,
    Stop,
    SeekAbsolute {
        ms: u64,
    },
    SeekRelative {
        delta_ms: i64,
    },
    SeekForward,
    SeekBackward,
    Next,
    Previous,
    First,
    Last,
    SetVolume {
        percent: i32,
    },
    VolumeUp,
    VolumeDown,
    ToggleMute,
    SetSpeed {
        speed: f64,
    },
    SpeedUp,
    SpeedDown,
    ToggleFullscreen,
    Minimize,
    Maximize,
    Restore,
    FitScreen,
    /// Resize the window to a percentage of the video size
    /// (50/100/150/200), or 0 = fit the screen, keeping aspect.
    WindowSize { percent: u32 },
    ToggleRepeat,
    ToggleShuffle,
    AddBookmark,
    NextBookmark,
    PrevBookmark,
    ToggleAbRepeat,
    /// Step one or more frames; negative goes backwards. The GUI pauses
    /// playback first, like PotMPV's frame-step keys.
    FrameStep {
        frames: i32,
    },
    /// Cycle the subtitle source (sidecar/embedded) by `delta`.
    CycleSubtitle {
        delta: i32,
    },
    SelectAudioTrack {
        index: usize,
    },
    SelectSubtitleTrack {
        index: Option<usize>,
    },
    ToggleSubtitle,
    /// Cycle the audio track (mpv `cycle aid`).
    CycleAudio,
    NextChapter,
    PrevChapter,
    /// Subtitle delay step in milliseconds (+ = later).
    SubDelayStep {
        delta_ms: i64,
    },
    /// Audio delay step in milliseconds (+ = later).
    AudioDelayStep {
        delta_ms: i64,
    },
    /// Reset subtitle delay to zero (original: `/`).
    SubDelayReset,
    /// Reset audio delay to zero (original: `Shift+/`).
    AudioDelayReset,
    CycleAspect,
    CycleRotate,
    ToggleDeinterlace,
    TogglePlaylist,
    /// Open Preferences/Settings (F5, as labelled in the menu).
    ShowSettings,
    /// Pick an external subtitle file and load it.
    LoadSubtitle,
    Screenshot,
    Exit,
    /// Command known by name but not yet mapped to a typed action.
    Unknown(String),
}

impl Command {
    /// Map a PotMPV command name (as used in SimpleMenu.xml / hotkey
    /// tables) to a typed command. Unknown names stay addressable so the
    /// command layer never drops input.
    pub fn from_name(name: &str) -> Command {
        use Command::*;
        match name {
            "ID_BASE_OPEN" | "CMD_POPUPMENU_OPEN" => Open,
            "ID_CLOSE_MEDIA" => CloseMedia,
            "ID_PLAY_PAUSE" => TogglePlay,
            "ID_PLAY" => Play,
            "ID_PAUSE" => Pause,
            "ID_STOP" => Stop,
            "ID_PLAY_NEXT" | "CMD_POPUPMENU_PLAY_NEXT" => Next,
            "ID_PLAY_PREV" => Previous,
            "ID_PLAY_FIRST" => First,
            "ID_PLAY_LAST" => Last,
            "ID_SEEK_FORWARD" => SeekForward,
            "ID_SEEK_BACKWARD" => SeekBackward,
            "ID_VOLUME_UP" => VolumeUp,
            "ID_VOLUME_DOWN" => VolumeDown,
            "ID_VOLUME_MUTE" => ToggleMute,
            "ID_SPEED_UP" => SpeedUp,
            "ID_SPEED_DOWN" => SpeedDown,
            "ID_FULLSCREEN" | "CMD_FULL_WINDOW" => ToggleFullscreen,
            "CMD_MIN_WINDOW" => Minimize,
            "CMD_MAX_WINDOW" => Maximize,
            "CMD_RESTORE_WINDOW" => Restore,
            "ID_FULL_FIT_SCREEN" => FitScreen,
            "ID_REPEAT_AB" => ToggleAbRepeat,
            "ID_FRAME_STEP_FORWARD" => FrameStep { frames: 1 },
            "ID_FRAME_STEP_BACK" => FrameStep { frames: -1 },
            "ID_SUBTITLE_TRACK_NEXT" => CycleSubtitle { delta: 1 },
            "ID_SUBTITLE_TRACK_PREV" => CycleSubtitle { delta: -1 },
            "ID_PLAYLIST_WINDOW" | "CMD_ATTACH_WINDOW_OPEN" | "CMD_ATTACH_WINDOW_CLOSE" => {
                TogglePlaylist
            }
            "ID_PREFERENCES" => ShowSettings,
            "ID_APP_EXIT" => Exit,
            other => Unknown(other.to_string()),
        }
    }

    pub fn name(&self) -> &str {
        use Command::*;
        match self {
            Open => "ID_BASE_OPEN",
            OpenUrl => "ID_OPEN_URL",
            CloseMedia => "ID_CLOSE_MEDIA",
            Play => "ID_PLAY",
            Pause => "ID_PAUSE",
            TogglePlay => "ID_PLAY_PAUSE",
            Stop => "ID_STOP",
            SeekAbsolute { .. } => "ID_SEEK",
            SeekRelative { .. } | SeekForward | SeekBackward => "ID_SEEK_REL",
            Next => "ID_PLAY_NEXT",
            Previous => "ID_PLAY_PREV",
            First => "ID_PLAY_FIRST",
            Last => "ID_PLAY_LAST",
            SetVolume { .. } | VolumeUp | VolumeDown => "ID_VOLUME",
            ToggleMute => "ID_VOLUME_MUTE",
            SetSpeed { .. } | SpeedUp | SpeedDown => "ID_SPEED",
            ToggleFullscreen => "ID_FULLSCREEN",
            Minimize => "CMD_MIN_WINDOW",
            Maximize => "CMD_MAX_WINDOW",
            Restore => "CMD_RESTORE_WINDOW",
            FitScreen => "ID_FULL_FIT_SCREEN",
            WindowSize { .. } => "ID_WINDOW_SIZE",
            ToggleRepeat => "ID_REPEAT",
            ToggleShuffle => "ID_SHUFFLE",
            AddBookmark | NextBookmark | PrevBookmark => "ID_BOOKMARK",
            ToggleAbRepeat => "ID_REPEAT_AB",
            FrameStep { frames } if *frames < 0 => "ID_FRAME_STEP_BACK",
            FrameStep { .. } => "ID_FRAME_STEP_FORWARD",
            CycleSubtitle { delta } if *delta < 0 => "ID_SUBTITLE_TRACK_PREV",
            CycleSubtitle { .. } => "ID_SUBTITLE_TRACK_NEXT",
            SelectAudioTrack { .. } | CycleAudio => "ID_AUDIO_TRACK",
            SelectSubtitleTrack { .. } | ToggleSubtitle | LoadSubtitle => "ID_SUBTITLE",
            NextChapter => "ID_CHAPTER_NEXT",
            PrevChapter => "ID_CHAPTER_PREV",
            SubDelayStep { .. } | SubDelayReset => "ID_SUBTITLE_DELAY",
            AudioDelayStep { .. } | AudioDelayReset => "ID_AUDIO_DELAY",
            CycleAspect => "ID_ASPECT",
            CycleRotate => "ID_ROTATE",
            ToggleDeinterlace => "ID_DEINTERLACE",
            TogglePlaylist => "ID_PLAYLIST_WINDOW",
            ShowSettings => "ID_PREFERENCES",
            Screenshot => "ID_SCREENSHOT",
            Exit => "ID_APP_EXIT",
            Unknown(n) => n,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_menu_command_names() {
        assert_eq!(Command::from_name("ID_PLAY_PAUSE"), Command::TogglePlay);
        assert_eq!(
            Command::from_name("ID_FULLSCREEN"),
            Command::ToggleFullscreen
        );
        assert_eq!(Command::from_name("ID_APP_EXIT"), Command::Exit);
        assert_eq!(Command::from_name("CMD_MAX_WINDOW"), Command::Maximize);
        assert_eq!(Command::from_name("CMD_RESTORE_WINDOW"), Command::Restore);
        assert_eq!(
            Command::from_name("CMD_FULL_WINDOW"),
            Command::ToggleFullscreen
        );
        assert_eq!(
            Command::from_name("ID_FRAME_STEP_FORWARD"),
            Command::FrameStep { frames: 1 }
        );
        assert_eq!(
            Command::from_name("ID_SUBTITLE_TRACK_NEXT"),
            Command::CycleSubtitle { delta: 1 }
        );
        assert_eq!(
            Command::FrameStep { frames: -1 }.name(),
            "ID_FRAME_STEP_BACK"
        );
    }

    #[test]
    fn unknown_commands_are_preserved() {
        assert_eq!(
            Command::from_name("CMD_POPUPMENU_SKIN"),
            Command::Unknown("CMD_POPUPMENU_SKIN".into())
        );
        assert_eq!(Command::Unknown("X".into()).name(), "X");
    }
}
