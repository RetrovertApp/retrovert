use std::f32::consts::TAU;

use retrovert_present::ScopeTrace;

use crate::model::{
    CoverArtKey, NowPlayingLayout, RepeatMode, ThemeKind, TrackMeta, UiCommand, UiSnapshot,
    VoiceState,
};

const SCOPE_POINTS: usize = 160;
const WAVEFORM_BARS: usize = 148;

pub struct DemoSession {
    snapshot: UiSnapshot,
    phase: f32,
}

impl Default for DemoSession {
    fn default() -> Self {
        Self::new()
    }
}

impl DemoSession {
    #[must_use]
    pub fn new() -> Self {
        let tracks = demo_tracks();
        let voices = build_voices(&tracks[0], 0.0);
        let waveform_bars = build_waveform_bars(0);
        let snapshot = UiSnapshot {
            tracks,
            current_track: 0,
            is_playing: false,
            elapsed_sec: 0.0,
            order: 0,
            pattern: 0,
            row: 0,
            subsong: 1,
            lp_filter: false,
            shuffle: false,
            repeat: RepeatMode::All,
            favorite: true,
            volume: 0.78,
            muted: false,
            theme: ThemeKind::Modern,
            layout: NowPlayingLayout::Sleeve,
            voices,
            waveform_bars,
            status_message: None,
        };
        Self {
            snapshot,
            phase: 0.0,
        }
    }

    #[must_use]
    pub fn snapshot(&self) -> &UiSnapshot {
        &self.snapshot
    }

    pub fn tick(&mut self, dt_sec: f32) {
        if self.snapshot.is_playing {
            self.phase += dt_sec;
            if let Some(track) = self.snapshot.active_track() {
                let duration = track.duration_sec.max(1.0);
                self.snapshot.elapsed_sec += dt_sec;
                if self.snapshot.elapsed_sec >= duration {
                    match self.snapshot.repeat {
                        RepeatMode::One => self.snapshot.elapsed_sec = 0.0,
                        RepeatMode::All => self.select_next_track(true),
                        RepeatMode::Off => {
                            self.snapshot.elapsed_sec = duration;
                            self.snapshot.is_playing = false;
                        }
                    }
                }
                let rows_per_sec =
                    f32::from(self.snapshot.tracks[self.snapshot.current_track].bpm) / 15.0;
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let total_rows = (self.snapshot.elapsed_sec.max(0.0) * rows_per_sec) as u32;
                self.snapshot.row = (total_rows % 64) as u8;
                self.snapshot.order = ((total_rows / 64) % 16) as u8;
                self.snapshot.pattern = self.snapshot.order;
            }
        }
        self.refresh_scopes();
    }

    pub fn apply(&mut self, cmd: UiCommand) {
        match cmd {
            UiCommand::TogglePlayPause => {
                self.snapshot.is_playing = !self.snapshot.is_playing;
            }
            UiCommand::Stop => {
                self.snapshot.is_playing = false;
                self.snapshot.elapsed_sec = 0.0;
                self.snapshot.order = 0;
                self.snapshot.pattern = 0;
                self.snapshot.row = 0;
            }
            UiCommand::PrevTrack => {
                if !self.snapshot.tracks.is_empty() {
                    let next = if self.snapshot.current_track == 0 {
                        self.snapshot.tracks.len() - 1
                    } else {
                        self.snapshot.current_track - 1
                    };
                    self.select_track(next, self.snapshot.is_playing);
                }
            }
            UiCommand::NextTrack => {
                self.select_next_track(self.snapshot.is_playing);
            }
            UiCommand::SelectTrack(index) => {
                if index < self.snapshot.tracks.len() {
                    self.select_track(index, true);
                }
            }
            UiCommand::SeekRatio(ratio) => {
                if let Some(track) = self.snapshot.active_track() {
                    self.snapshot.elapsed_sec = ratio.clamp(0.0, 1.0) * track.duration_sec;
                }
            }
            UiCommand::ToggleShuffle => {
                self.snapshot.shuffle = !self.snapshot.shuffle;
            }
            UiCommand::CycleRepeat => {
                self.snapshot.repeat = self.snapshot.repeat.next();
            }
            UiCommand::ToggleFavorite => {
                self.snapshot.favorite = !self.snapshot.favorite;
            }
            UiCommand::StepSubsong(delta) => {
                if let Some(track) = self.snapshot.active_track() {
                    let count = i32::from(track.subsong_count.max(1));
                    let cur = i32::from(self.snapshot.subsong.max(1)) - 1;
                    let next = u16::try_from((cur + delta).rem_euclid(count) + 1).unwrap_or(1);
                    self.snapshot.subsong = next;
                    self.snapshot.elapsed_sec = 0.0;
                }
            }
            UiCommand::ToggleLpFilter => {
                self.snapshot.lp_filter = !self.snapshot.lp_filter;
            }
            UiCommand::ToggleVoiceMute(idx) => {
                if let Some(voice) = self.snapshot.voices.get_mut(idx) {
                    voice.muted = !voice.muted;
                }
            }
            UiCommand::ToggleVoiceSolo(idx) => {
                if let Some(voice) = self.snapshot.voices.get_mut(idx) {
                    voice.solo = !voice.solo;
                }
            }
            UiCommand::SetVolume(vol) => {
                self.snapshot.volume = vol.clamp(0.0, 1.0);
                if self.snapshot.volume > 0.0 {
                    self.snapshot.muted = false;
                }
            }
            UiCommand::ToggleMute => {
                self.snapshot.muted = !self.snapshot.muted;
            }
            UiCommand::SetTheme(theme) => {
                self.snapshot.theme = theme;
            }
            UiCommand::SetLayout(layout) => {
                self.snapshot.layout = layout;
            }
            UiCommand::OpenFile | UiCommand::CheckPluginUpdates => {}
        }
        self.refresh_scopes();
    }

    fn select_next_track(&mut self, auto_play: bool) {
        if self.snapshot.tracks.is_empty() {
            return;
        }
        let next = (self.snapshot.current_track + 1) % self.snapshot.tracks.len();
        self.select_track(next, auto_play);
    }

    fn select_track(&mut self, index: usize, auto_play: bool) {
        self.snapshot.current_track = index;
        self.snapshot.elapsed_sec = 0.0;
        self.snapshot.order = 0;
        self.snapshot.pattern = 0;
        self.snapshot.row = 0;
        self.snapshot.subsong = 1;
        self.snapshot.is_playing = auto_play;
        self.snapshot.voices = build_voices(&self.snapshot.tracks[index], self.phase);
        self.snapshot.waveform_bars = build_waveform_bars(index);
    }

    fn refresh_scopes(&mut self) {
        let any_solo = self.snapshot.voices.iter().any(|v| v.solo);
        let phase = self.phase;
        let playing = self.snapshot.is_playing;
        let mut buf = [0.0_f32; SCOPE_POINTS];

        for voice in &mut self.snapshot.voices {
            let audible = !voice.muted && (!any_solo || voice.solo);
            if !audible {
                voice.trace.fill(&[]);
                voice.peak = 0.0;
                continue;
            }
            #[allow(clippy::cast_precision_loss)]
            let voice_index = voice.index as f32;
            let anim_phase = if playing {
                phase * (2.5 + voice_index * 0.7)
            } else {
                0.0
            };
            fill_demo_wave(voice.index, anim_phase, &mut buf);
            voice.trace.fill(&buf);
            voice.peak = if playing {
                0.55 + 0.35 * ((phase * 4.0 + voice_index * 1.7).sin().abs())
            } else {
                0.72
            };
        }
    }
}

#[allow(clippy::cast_precision_loss)]
fn fill_demo_wave(voice_idx: usize, phase: f32, out: &mut [f32]) {
    let n = out.len().max(1) as f32;
    match voice_idx % 3 {
        0 => {
            // Pulse / PWM
            let duty = 0.42 + 0.12 * (phase * 0.4).sin();
            for (i, sample) in out.iter_mut().enumerate() {
                let t = (i as f32 / n) * 2.5 + phase * 0.35;
                let frac = t.fract();
                *sample = if frac < duty { 0.68 } else { -0.68 };
            }
        }
        1 => {
            // Triangle
            for (i, sample) in out.iter_mut().enumerate() {
                let t = (i as f32 / n) * 3.5 + phase * 0.45;
                let frac = t.fract();
                let tri = if frac < 0.25 {
                    frac * 4.0
                } else if frac < 0.75 {
                    2.0 - frac * 4.0
                } else {
                    frac * 4.0 - 4.0
                };
                *sample = tri * 0.65;
            }
        }
        _ => {
            // Sawtooth
            for (i, sample) in out.iter_mut().enumerate() {
                let t = (i as f32 / n) * 2.25 + phase * 0.25;
                let frac = t.fract();
                *sample = (frac * 2.0 - 1.0) * 0.62;
            }
        }
    }
}

fn build_voices(track: &TrackMeta, phase: f32) -> Vec<VoiceState> {
    let count = usize::from(track.channels).clamp(1, 3);
    let specs: [(&str, &str, u32); 3] = [
        ("Pulse · PWM", "C-4", 262),
        ("Triangle", "G-3", 196),
        ("Sawtooth", "G-2", 98),
    ];
    let mut buf = [0.0_f32; SCOPE_POINTS];
    (0..count)
        .map(|i| {
            let (label, note_name, freq_hz) = specs[i % specs.len()];
            let mut scope = ScopeTrace::new(SCOPE_POINTS);
            fill_demo_wave(i, phase, &mut buf);
            scope.fill(&buf);
            VoiceState {
                index: i,
                label: label.to_owned(),
                note: note_name.to_owned(),
                freq_hz,
                peak: 0.72,
                muted: false,
                solo: false,
                trace: scope,
            }
        })
        .collect()
}

#[allow(clippy::cast_precision_loss)]
fn build_waveform_bars(seed: usize) -> Vec<f32> {
    (0..WAVEFORM_BARS)
        .map(|i| {
            let x = i as f32 / WAVEFORM_BARS as f32;
            let s = seed as f32 * 1.37;
            let env = 0.25
                + 0.45 * ((x * TAU * 3.0 + s).sin().abs())
                + 0.25 * ((x * TAU * 13.0 + s * 2.1).cos().abs())
                + 0.15 * ((x * TAU * 29.0 + s * 0.7).sin().abs());
            env.clamp(0.12, 0.96)
        })
        .collect()
}

#[allow(clippy::too_many_lines)]
fn demo_tracks() -> Vec<TrackMeta> {
    vec![
        TrackMeta {
            path: None,
            title: "Silicon 6581".to_owned(),
            artist: "M. Halvorsen".to_owned(),
            group: "Elite Systems".to_owned(),
            collection: "HVSC COLLECTION".to_owned(),
            year: 1988,
            sound_chip: "MOS 6581".to_owned(),
            format_ext: ".SID".to_owned(),
            channels: 3,
            platform: "Commodore 64".to_owned(),
            bpm: 134,
            speed: 6,
            duration_sec: 36.0,
            loop_sec: Some(26.0),
            subsong_count: 3,
            cover: CoverArtKey::SidSilicon,
        },
        TrackMeta {
            path: None,
            title: "Boulevard 2612".to_owned(),
            artist: "K. Watanabe".to_owned(),
            group: "Sega Mega Drive".to_owned(),
            collection: "VGMRIPS ARCHIVE".to_owned(),
            year: 1991,
            sound_chip: "YM2612".to_owned(),
            format_ext: ".VGM".to_owned(),
            channels: 6,
            platform: "Sega Mega Drive".to_owned(),
            bpm: 128,
            speed: 4,
            duration_sec: 38.0,
            loop_sec: Some(28.0),
            subsong_count: 1,
            cover: CoverArtKey::WireframeRidge,
        },
        TrackMeta {
            path: None,
            title: "Copper Bar Horizon".to_owned(),
            artist: "K. Lindholm".to_owned(),
            group: "Voxelheart".to_owned(),
            collection: "AMIGA MODLAND".to_owned(),
            year: 1992,
            sound_chip: "Paula 8364".to_owned(),
            format_ext: ".MOD".to_owned(),
            channels: 4,
            platform: "Commodore Amiga".to_owned(),
            bpm: 125,
            speed: 6,
            duration_sec: 45.0,
            loop_sec: Some(32.0),
            subsong_count: 1,
            cover: CoverArtKey::AmigaCopper,
        },
        TrackMeta {
            path: None,
            title: "FastTrack Midnight".to_owned(),
            artist: "E. Sorensen".to_owned(),
            group: "Pulsewidth".to_owned(),
            collection: "SCENE ARCHIVE".to_owned(),
            year: 1996,
            sound_chip: "FastTracker II".to_owned(),
            format_ext: ".XM".to_owned(),
            channels: 8,
            platform: "PC / DOS".to_owned(),
            bpm: 138,
            speed: 6,
            duration_sec: 35.0,
            loop_sec: Some(24.0),
            subsong_count: 1,
            cover: CoverArtKey::MagneticTape,
        },
        TrackMeta {
            path: None,
            title: "OPL3 Starlight".to_owned(),
            artist: "T. Bergstrom".to_owned(),
            group: "Static Union".to_owned(),
            collection: "SCREAM TRACKER".to_owned(),
            year: 1994,
            sound_chip: "YMF262 OPL3".to_owned(),
            format_ext: ".S3M".to_owned(),
            channels: 8,
            platform: "PC / DOS".to_owned(),
            bpm: 130,
            speed: 6,
            duration_sec: 39.0,
            loop_sec: Some(27.0),
            subsong_count: 1,
            cover: CoverArtKey::WireframeRidge,
        },
        TrackMeta {
            path: None,
            title: "Impulse Vector".to_owned(),
            artist: "R. Solberg".to_owned(),
            group: "Cathode Kids".to_owned(),
            collection: "PARTY RELEASES".to_owned(),
            year: 1999,
            sound_chip: "Impulse Tracker".to_owned(),
            format_ext: ".IT".to_owned(),
            channels: 16,
            platform: "PC / DOS".to_owned(),
            bpm: 140,
            speed: 6,
            duration_sec: 42.0,
            loop_sec: Some(30.0),
            subsong_count: 1,
            cover: CoverArtKey::MagneticTape,
        },
        TrackMeta {
            path: None,
            title: "Sunsoft Neon".to_owned(),
            artist: "H. Takahashi".to_owned(),
            group: "Famicom Lab".to_owned(),
            collection: "NSF ARCHIVE".to_owned(),
            year: 1990,
            sound_chip: "RP2A03 + 5B".to_owned(),
            format_ext: ".NSF".to_owned(),
            channels: 5,
            platform: "Nintendo NES".to_owned(),
            bpm: 144,
            speed: 5,
            duration_sec: 34.0,
            loop_sec: Some(22.0),
            subsong_count: 4,
            cover: CoverArtKey::SidSilicon,
        },
        TrackMeta {
            path: None,
            title: "Raster Interrupt".to_owned(),
            artist: "Laserdanz".to_owned(),
            group: "Rift Crew".to_owned(),
            collection: "AMIGA MODLAND".to_owned(),
            year: 1993,
            sound_chip: "Paula 8364".to_owned(),
            format_ext: ".MOD".to_owned(),
            channels: 4,
            platform: "Commodore Amiga".to_owned(),
            bpm: 126,
            speed: 6,
            duration_sec: 41.0,
            loop_sec: Some(29.0),
            subsong_count: 1,
            cover: CoverArtKey::AmigaCopper,
        },
    ]
}
