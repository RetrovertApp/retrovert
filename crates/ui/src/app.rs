use std::path::{Path, PathBuf};

use flowi::{grow, LayoutConfig, LayoutDirection, LayoutSizing};
use retrovert_present::ScopeTrace;

use crate::assets::CoverAssets;
use crate::demo::DemoSession;
use crate::file_dialog::PendingFileDialog;
use crate::font::UiFonts;
use crate::model::{
    CoverArtKey, RepeatMode, ThemeKind, TrackMeta, UiCommand, UiSnapshot, VoiceState,
};
use crate::player_session::{AudioSession, WorkerStatus};
use crate::theme::{apply_flowi_theme, Palette};
use crate::views::{chrome, container_auto, sleeve};

const MAX_DISPLAY_VOICES: usize = 4;
const SCOPE_POINTS: usize = 256;

pub struct RetrovertUi {
    demo: DemoSession,
    real_snapshot: Option<UiSnapshot>,
    audio: AudioSession,
    file_dialog: PendingFileDialog,
    fonts: UiFonts,
    assets: CoverAssets,
    applied_theme: Option<ThemeKind>,
    last_track_rev: u64,
    next_mount_req_id: u64,
    active_mount_req_id: u64,
    handled_finish_req_id: u64,
    last_dir: Option<PathBuf>,
}

impl RetrovertUi {
    pub fn new(
        fonts: UiFonts,
        assets: CoverAssets,
        audio: AudioSession,
        initial_files: Vec<PathBuf>,
    ) -> Self {
        let mut ui = Self {
            demo: DemoSession::new(),
            real_snapshot: None,
            audio,
            file_dialog: PendingFileDialog::default(),
            fonts,
            assets,
            applied_theme: None,
            last_track_rev: 0,
            next_mount_req_id: 0,
            active_mount_req_id: 0,
            handled_finish_req_id: 0,
            last_dir: std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Music")),
        };
        if !initial_files.is_empty() {
            ui.open_paths(initial_files);
        }
        ui
    }

    pub fn open_paths(&mut self, paths: Vec<PathBuf>) {
        let expanded = expand_paths(paths);
        if expanded.is_empty() {
            return;
        }
        if let Some(parent) = expanded[0].parent() {
            self.last_dir = Some(parent.to_path_buf());
        }

        let new_tracks: Vec<TrackMeta> = expanded.iter().map(|p| stub_track_meta(p)).collect();
        let start_idx;
        if let Some(snap) = self.real_snapshot.as_mut() {
            start_idx = snap.tracks.len();
            snap.tracks.extend(new_tracks);
            snap.current_track = start_idx;
        } else {
            let demo_ref = self.demo.snapshot();
            let mut snap = UiSnapshot {
                tracks: new_tracks,
                current_track: 0,
                is_playing: false,
                elapsed_sec: 0.0,
                order: 0,
                pattern: 0,
                row: 0,
                subsong: 1,
                lp_filter: demo_ref.lp_filter,
                shuffle: demo_ref.shuffle,
                repeat: demo_ref.repeat,
                favorite: false,
                volume: demo_ref.volume,
                muted: demo_ref.muted,
                theme: demo_ref.theme,
                layout: demo_ref.layout,
                voices: make_empty_voices(3),
                waveform_bars: demo_ref.waveform_bars.clone(),
                status_message: None,
            };
            snap.status_message = None;
            self.real_snapshot = Some(snap);
            start_idx = 0;
        }

        self.mount_real_track(start_idx, 0);
    }

    pub fn tick_and_draw(&mut self, dt_sec: f32) {
        if let Some(picked) = self.file_dialog.poll() {
            if !picked.is_empty() {
                self.open_paths(picked);
            }
        }

        if self.real_snapshot.is_some() {
            self.sync_from_audio();
        } else {
            self.demo.tick(dt_sec);
        }

        let theme_kind = self.active_snapshot().theme;
        let palette = Palette::for_theme(theme_kind);
        if self.applied_theme != Some(theme_kind) {
            apply_flowi_theme(&palette);
            self.applied_theme = Some(theme_kind);
        }

        let catalog = self.audio.catalog_status();
        let mut commands: Vec<UiCommand> = Vec::new();
        {
            let snap = self.active_snapshot();
            container_auto(
                LayoutConfig {
                    direction: LayoutDirection::TopToBottom,
                    sizing: LayoutSizing {
                        width: grow!(),
                        height: grow!(),
                    },
                    color: palette.canvas,
                    ..LayoutConfig::default()
                },
                || {
                    chrome::draw_top_bar(&catalog, &palette, &self.fonts, &mut commands);
                    chrome::draw_sub_bar(snap, &palette, &self.fonts, &mut commands);
                    sleeve::draw_sleeve_workspace(
                        snap,
                        &palette,
                        &self.fonts,
                        &self.assets,
                        &mut commands,
                    );
                    chrome::draw_transport_bar(
                        snap,
                        &palette,
                        &self.fonts,
                        &self.assets,
                        &mut commands,
                    );
                },
            );
        }

        for cmd in commands {
            self.handle_command(cmd);
        }
    }

    fn active_snapshot(&self) -> &UiSnapshot {
        self.real_snapshot
            .as_ref()
            .unwrap_or_else(|| self.demo.snapshot())
    }

    fn handle_command(&mut self, cmd: UiCommand) {
        if matches!(cmd, UiCommand::OpenFile) {
            self.file_dialog.open_files(self.last_dir.as_deref());
            return;
        }
        if matches!(cmd, UiCommand::CheckPluginUpdates) {
            self.audio.check_plugin_updates();
            return;
        }

        if self.real_snapshot.is_none() {
            self.demo.apply(cmd);
            return;
        }

        match cmd {
            UiCommand::TogglePlayPause => {
                let should_mount = self.real_snapshot.as_ref().is_some_and(|s| {
                    !s.is_playing
                        && matches!(
                            self.audio.shared().status,
                            WorkerStatus::Idle | WorkerStatus::Finished | WorkerStatus::Error
                        )
                });
                if should_mount {
                    if let Some(snap) = self.real_snapshot.as_ref() {
                        let idx = snap.current_track;
                        let sub = snap.subsong.saturating_sub(1);
                        self.mount_real_track(idx, sub);
                    }
                } else {
                    self.audio.toggle_pause();
                }
            }
            UiCommand::Stop => {
                self.audio.stop();
                if let Some(snap) = self.real_snapshot.as_mut() {
                    snap.is_playing = false;
                    snap.elapsed_sec = 0.0;
                    snap.order = 0;
                    snap.pattern = 0;
                    snap.row = 0;
                }
            }
            UiCommand::PrevTrack => {
                if let Some(snap) = self.real_snapshot.as_ref() {
                    if !snap.tracks.is_empty() {
                        let next = if snap.current_track == 0 {
                            snap.tracks.len() - 1
                        } else {
                            snap.current_track - 1
                        };
                        self.mount_real_track(next, 0);
                    }
                }
            }
            UiCommand::NextTrack => {
                if let Some(snap) = self.real_snapshot.as_ref() {
                    if !snap.tracks.is_empty() {
                        let next = (snap.current_track + 1) % snap.tracks.len();
                        self.mount_real_track(next, 0);
                    }
                }
            }
            UiCommand::SelectTrack(idx) => {
                self.mount_real_track(idx, 0);
            }
            UiCommand::SeekRatio(ratio) => {
                if let Some(snap) = self.real_snapshot.as_ref() {
                    if let Some(track) = snap.active_track() {
                        let target_ms =
                            (ratio.clamp(0.0, 1.0) * track.duration_sec * 1000.0) as i64;
                        self.audio.seek_ms(target_ms);
                    }
                }
            }
            UiCommand::ToggleShuffle => {
                if let Some(snap) = self.real_snapshot.as_mut() {
                    snap.shuffle = !snap.shuffle;
                }
            }
            UiCommand::CycleRepeat => {
                if let Some(snap) = self.real_snapshot.as_mut() {
                    snap.repeat = snap.repeat.next();
                }
            }
            UiCommand::ToggleFavorite => {
                if let Some(snap) = self.real_snapshot.as_mut() {
                    snap.favorite = !snap.favorite;
                }
            }
            UiCommand::StepSubsong(delta) => {
                if let Some(snap) = self.real_snapshot.as_ref() {
                    if let Some(track) = snap.active_track() {
                        let count = i32::from(track.subsong_count.max(1));
                        let cur = i32::from(snap.subsong.max(1)) - 1;
                        let next = (cur + delta).rem_euclid(count) as u16;
                        let idx = snap.current_track;
                        self.mount_real_track(idx, next);
                    }
                }
            }
            UiCommand::ToggleLpFilter => {
                if let Some(snap) = self.real_snapshot.as_mut() {
                    snap.lp_filter = !snap.lp_filter;
                }
            }
            UiCommand::ToggleVoiceMute(idx) => {
                if let Some(snap) = self.real_snapshot.as_mut() {
                    if let Some(v) = snap.voices.get_mut(idx) {
                        v.muted = !v.muted;
                    }
                }
            }
            UiCommand::ToggleVoiceSolo(idx) => {
                if let Some(snap) = self.real_snapshot.as_mut() {
                    if let Some(v) = snap.voices.get_mut(idx) {
                        v.solo = !v.solo;
                    }
                }
            }
            UiCommand::SetVolume(vol) => {
                let vol = vol.clamp(0.0, 1.0);
                if let Some(snap) = self.real_snapshot.as_mut() {
                    snap.volume = vol;
                    if vol > 0.0 {
                        snap.muted = false;
                    }
                }
                self.audio.set_volume(vol);
            }
            UiCommand::ToggleMute => {
                let gain = if let Some(snap) = self.real_snapshot.as_mut() {
                    snap.muted = !snap.muted;
                    if snap.muted {
                        0.0
                    } else {
                        snap.volume
                    }
                } else {
                    0.0
                };
                self.audio.set_volume(gain);
            }
            UiCommand::SetTheme(theme) => {
                if let Some(snap) = self.real_snapshot.as_mut() {
                    snap.theme = theme;
                }
            }
            UiCommand::SetLayout(layout) => {
                if let Some(snap) = self.real_snapshot.as_mut() {
                    snap.layout = layout;
                }
            }
            UiCommand::OpenFile | UiCommand::CheckPluginUpdates => {}
        }
    }

    fn mount_real_track(&mut self, index: usize, subsong_zero_based: u16) {
        let Some(snap) = self.real_snapshot.as_mut() else {
            return;
        };
        let Some(track) = snap.tracks.get(index) else {
            return;
        };
        let Some(path) = track.path.clone() else {
            return;
        };
        snap.current_track = index;
        snap.subsong = subsong_zero_based.saturating_add(1);
        snap.elapsed_sec = 0.0;
        snap.status_message = None;
        let gain = if snap.muted { 0.0 } else { snap.volume };
        self.next_mount_req_id = self.next_mount_req_id.wrapping_add(1).max(1);
        let req_id = self.next_mount_req_id;
        self.active_mount_req_id = req_id;
        self.audio.set_volume(gain);
        self.audio.open(req_id, path, subsong_zero_based);
    }

    fn sync_from_audio(&mut self) {
        let mut advance_action: Option<(usize, u16)> = None;

        {
            let Some(snap) = self.real_snapshot.as_mut() else {
                return;
            };
            let shared = self.audio.shared();

            // Ignore frames belonging to an earlier mount request so rapid
            // track switches cannot overwrite the newly selected row or
            // trigger a stale auto-advance.
            if self.active_mount_req_id != 0 && shared.mount_req_id != self.active_mount_req_id {
                snap.status_message = shared.audio_device_error.clone();
                return;
            }

            snap.is_playing = shared.status == WorkerStatus::Playing;
            snap.elapsed_sec = (shared.position_ms.max(0) as f32) / 1000.0;
            snap.order = shared.order;
            snap.pattern = shared.pattern;
            snap.row = shared.row;
            snap.subsong = shared.subsong.max(1);
            snap.status_message = shared
                .error
                .clone()
                .or_else(|| shared.audio_device_error.clone());

            if shared.track_rev != self.last_track_rev {
                self.last_track_rev = shared.track_rev;
                if let Some(meta) = &shared.track_meta {
                    if let Some(slot) = snap.tracks.get_mut(snap.current_track) {
                        *slot = meta.clone();
                    }
                }
                let display_count = shared.traces.len().clamp(1, MAX_DISPLAY_VOICES);
                snap.voices = (0..display_count)
                    .map(|i| {
                        let label = shared
                            .channel_names
                            .get(i)
                            .filter(|s| !s.is_empty())
                            .cloned()
                            .unwrap_or_else(|| format!("Channel {}", i + 1));
                        VoiceState {
                            index: i,
                            label,
                            note: "---".to_owned(),
                            freq_hz: 0,
                            peak: 0.0,
                            muted: false,
                            solo: false,
                            trace: ScopeTrace::new(SCOPE_POINTS),
                        }
                    })
                    .collect();
            }

            for (i, voice) in snap.voices.iter_mut().enumerate() {
                if let Some(src) = shared.traces.get(i) {
                    voice.trace.copy_from(src);
                }
                if let Some(&peak) = shared.peaks.get(i) {
                    voice.peak = peak;
                }
            }

            if shared.status == WorkerStatus::Finished
                && !snap.tracks.is_empty()
                && self.handled_finish_req_id != self.active_mount_req_id
            {
                self.handled_finish_req_id = self.active_mount_req_id;
                match snap.repeat {
                    RepeatMode::One => {
                        advance_action = Some((snap.current_track, snap.subsong.saturating_sub(1)));
                    }
                    RepeatMode::All => {
                        let next = (snap.current_track + 1) % snap.tracks.len();
                        advance_action = Some((next, 0));
                    }
                    RepeatMode::Off => {
                        if snap.current_track + 1 < snap.tracks.len() {
                            advance_action = Some((snap.current_track + 1, 0));
                        }
                    }
                }
            }
        }

        if let Some((idx, sub)) = advance_action {
            self.mount_real_track(idx, sub);
        }
    }
}

fn expand_paths(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for path in paths {
        if path.is_file() {
            out.push(path);
        } else if path.is_dir() {
            if let Ok(entries) = std::fs::read_dir(&path) {
                let mut children: Vec<PathBuf> = entries
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.is_file())
                    .collect();
                children.sort();
                out.extend(children);
            }
        }
    }
    out
}

fn stub_track_meta(path: &Path) -> TrackMeta {
    let title = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Untitled".to_owned());
    let ext = path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy().to_ascii_uppercase()))
        .unwrap_or_else(|| ".MOD".to_owned());
    let cover = match ext.as_str() {
        ".SID" | ".PSID" => CoverArtKey::SidSilicon,
        ".MOD" | ".AHX" | ".HVL" | ".AON" => CoverArtKey::AmigaCopper,
        ".VGM" | ".VGZ" | ".SPC" | ".NSF" => CoverArtKey::WireframeRidge,
        _ => CoverArtKey::MagneticTape,
    };
    TrackMeta {
        path: Some(path.to_path_buf()),
        title,
        artist: "Loading...".to_owned(),
        group: String::new(),
        collection: "LOCAL FILE".to_owned(),
        year: 0,
        sound_chip: "—".to_owned(),
        format_ext: ext,
        channels: 4,
        platform: "Retro".to_owned(),
        bpm: 125,
        speed: 6,
        duration_sec: 180.0,
        loop_sec: None,
        subsong_count: 1,
        cover,
    }
}

fn make_empty_voices(count: usize) -> Vec<VoiceState> {
    (0..count)
        .map(|i| VoiceState {
            index: i,
            label: format!("Channel {}", i + 1),
            note: "---".to_owned(),
            freq_hz: 0,
            peak: 0.0,
            muted: false,
            solo: false,
            trace: ScopeTrace::new(SCOPE_POINTS),
        })
        .collect()
}
