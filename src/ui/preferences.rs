#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClickAction {
    Nothing = 0,
    Playback = 1,
    Fullscreen = 2,
}

impl ClickAction {
    pub const CHOICES: [Self; 3] = [Self::Nothing, Self::Playback, Self::Fullscreen];

    pub fn label(self) -> &'static str {
        match self {
            Self::Nothing => "Do nothing",
            Self::Playback => "Play / Pause",
            Self::Fullscreen => "Toggle fullscreen",
        }
    }
}

pub const WHEEL_SEEK_RANGE: std::ops::RangeInclusive<u8> = 1..=120;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MouseSettings {
    pub single: ClickAction,
    pub double: ClickAction,
    pub wheel_seconds: u8,
}

impl Default for MouseSettings {
    fn default() -> Self {
        Self {
            single: ClickAction::Playback,
            double: ClickAction::Fullscreen,
            wheel_seconds: 5,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tab {
    #[default]
    History = 0,
    Playlist = 1,
    Favorites = 2,
    Subtitles = 3,
    Words = 4,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SidebarView {
    pub open: bool,
    pub tab: Tab,
    pub playlist: i64,
}
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ClockSize {
    Small = 0,
    #[default]
    Medium = 1,
    Large = 2,
}

impl ClockSize {
    pub const CHOICES: [Self; 3] = [Self::Small, Self::Medium, Self::Large];

    pub fn label(self) -> &'static str {
        match self {
            Self::Small => "Small",
            Self::Medium => "Medium",
            Self::Large => "Large",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TimeDisplay {
    pub show_clock: bool,
    pub show_remaining: bool,
    pub clock_size: ClockSize,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OverlayPosition {
    pub x: f32,
    pub y: f32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct OverlayPlacement {
    pub position: Option<OverlayPosition>,
    pub zoom: i8,
}

impl OverlayPlacement {
    pub const MIN_ZOOM: i8 = -5;
    pub const MAX_ZOOM: i8 = 8;

    pub fn scale(self) -> f32 {
        1.12_f32.powi(i32::from(self.zoom))
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlaybackSettings {
    pub rate: f64,
    pub volume: f32,
    pub muted: bool,
    pub voice: bool,
    pub captions: bool,
    pub condense: bool,
    pub translation_enabled: bool,
    pub dual: bool,
    pub grammar: bool,
    pub keep_study_controls: bool,
    pub network_previews: bool,
    pub follow: bool,
    pub loop_video: bool,
    pub show_ab: bool,
    pub time: TimeDisplay,
}

impl Default for PlaybackSettings {
    fn default() -> Self {
        Self {
            rate: 1.0,
            volume: 1.0,
            muted: false,
            voice: false,
            captions: false,
            condense: false,
            translation_enabled: true,
            dual: true,
            grammar: true,
            keep_study_controls: true,
            network_previews: false,
            follow: true,
            loop_video: false,
            show_ab: false,
            time: TimeDisplay::default(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum SubtitleChoice {
    #[default]
    Auto,
    Embedded(u32),
    Sidecar(Option<PathBuf>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OriginalSubtitles {
    Embedded(u32),
    Sidecar(PathBuf),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct MediaSettings {
    pub frequency_colors: bool,
    pub hide_frequency_legend: bool,
    pub study: bool,
    pub subtitles: SubtitleChoice,
    pub original_subtitles: Option<OriginalSubtitles>,
    pub video: Option<u32>,
    pub audio: Option<u32>,
    pub external_audio: Option<PathBuf>,
    pub a: Option<f64>,
    pub b: Option<f64>,
    pub clock: OverlayPlacement,
    pub caption: OverlayPlacement,
}
