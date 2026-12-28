use std::path::PathBuf;

use retrovert_present::ScopeTrace;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ThemeKind {
    #[default]
    Modern,
    RetroAmber,
    RetroFt2,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NowPlayingLayout {
    Stage,
    Widescreen,
    Cockpit,
    #[default]
    Sleeve,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RepeatMode {
    Off,
    #[default]
    All,
    One,
}

impl RepeatMode {
    #[must_use]
    pub fn next(self) -> Self {
        match self {
            Self::Off => Self::All,
            Self::All => Self::One,
            Self::One => Self::Off,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CoverArtKey {
    SidSilicon,
    AmigaCopper,
    WireframeRidge,
    MagneticTape,
}

#[derive(Clone, Debug)]
pub struct TrackMeta {
    pub path: Option<PathBuf>,
    pub title: String,
    pub artist: String,
    pub group: String,
    pub collection: String,
    pub year: u16,
    pub sound_chip: String,
    pub format_ext: String,
    pub channels: u8,
    pub platform: String,
    pub bpm: u16,
    pub speed: u8,
    pub duration_sec: f32,
    pub loop_sec: Option<f32>,
    pub subsong_count: u16,
    pub cover: CoverArtKey,
}

#[derive(Debug)]
pub struct VoiceState {
    pub index: usize,
    pub label: String,
    pub note: String,
    pub freq_hz: u32,
    pub peak: f32,
    pub muted: bool,
    pub solo: bool,
    pub trace: ScopeTrace,
}

#[allow(clippy::struct_excessive_bools)]
#[derive(Debug)]
pub struct UiSnapshot {
    pub tracks: Vec<TrackMeta>,
    pub current_track: usize,
    pub is_playing: bool,
    pub elapsed_sec: f32,
    pub order: u8,
    pub pattern: u8,
    pub row: u32,
    pub subsong: u16,
    pub lp_filter: bool,
    pub shuffle: bool,
    pub repeat: RepeatMode,
    pub favorite: bool,
    pub volume: f32,
    pub muted: bool,
    pub theme: ThemeKind,
    pub layout: NowPlayingLayout,
    pub voices: Vec<VoiceState>,
    pub waveform_bars: Vec<f32>,
    pub status_message: Option<String>,
}

impl UiSnapshot {
    #[must_use]
    pub fn active_track(&self) -> Option<&TrackMeta> {
        self.tracks.get(self.current_track)
    }
}

#[derive(Clone, Copy, Debug)]
pub enum UiCommand {
    TogglePlayPause,
    Stop,
    PrevTrack,
    NextTrack,
    SelectTrack(usize),
    SeekRatio(f32),
    ToggleShuffle,
    CycleRepeat,
    ToggleFavorite,
    StepSubsong(i32),
    ToggleLpFilter,
    ToggleVoiceMute(usize),
    ToggleVoiceSolo(usize),
    SetVolume(f32),
    ToggleMute,
    SetTheme(ThemeKind),
    SetLayout(NowPlayingLayout),
    OpenFile,
    CheckPluginUpdates,
}

#[must_use]
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub fn format_time(seconds: f32) -> String {
    let total = seconds.max(0.0).floor() as u32;
    let mins = total / 60;
    let secs = total % 60;
    format!("{mins:02}:{secs:02}")
}
