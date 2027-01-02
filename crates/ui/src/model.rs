use std::path::PathBuf;

use retrovert_present::ScopeTrace;

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ThemeKind {
    #[default]
    Modern,
    RetroAmber,
    RetroFt2,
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

#[derive(Clone, Debug)]
pub struct TrackMeta {
    pub path: Option<PathBuf>,
    pub title: String,
    pub artist: String,
    pub sound_chip: String,
    pub format_ext: String,
    pub platform: String,
    pub duration_sec: f32,
    pub loop_sec: Option<f32>,
    pub subsong_count: u16,
}

#[derive(Debug)]
pub struct VoiceState {
    pub index: usize,
    pub label: String,
    pub peak: f32,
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
    pub shuffle: bool,
    pub repeat: RepeatMode,
    pub favorite: bool,
    pub volume: f32,
    pub muted: bool,
    pub theme: ThemeKind,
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MainTab {
    #[default]
    NowPlaying,
    Tracker,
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
    SetVolume(f32),
    ToggleMute,
    OpenFile,
    CheckPluginUpdates,
    ToggleSettings,
    SelectTab(MainTab),
}

#[must_use]
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub fn format_time(seconds: f32) -> String {
    let total = seconds.max(0.0).floor() as u32;
    let mins = total / 60;
    let secs = total % 60;
    format!("{mins:02}:{secs:02}")
}

/// Returns `true` for decoder-provided master mix scope channels that should be excluded
/// when per-voice channels are present so voices align with tracker columns and grid rows.
#[must_use]
pub(crate) fn is_master_channel(name: &str) -> bool {
    let trimmed = name.trim();
    trimmed.eq_ignore_ascii_case("master")
        || trimmed
            .get(..7)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("master "))
}

/// Selects indices of per-voice scope channels, excluding master mix channels unless
/// the decoder exposes only master output(s).
#[must_use]
pub(crate) fn select_voice_scope_indices(names: &[String]) -> Vec<usize> {
    let mut indices: Vec<usize> = names
        .iter()
        .enumerate()
        .filter_map(|(i, name)| (!is_master_channel(name)).then_some(i))
        .collect();
    if indices.is_empty() {
        indices.extend(0..names.len());
    }
    indices
}
