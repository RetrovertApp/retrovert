use std::num::NonZeroU64;
use std::path::{Path, PathBuf};

use flowi::{LayoutConfig, LayoutDirection, LayoutSizing, UiInput, grow};
use playlist_engine::{Engine as PlaylistEngine, ItemId, ItemSpec, Mode, PlaylistId};
use retrovert_present::ScopeTrace;
use retrovert_ui_service::{AMBER_PALETTE, DARK_PALETTE};
use retrovert_view_api::Services;

use crate::assets::CoverAssets;
use crate::demo::DemoSession;
use crate::file_dialog::PendingFileDialog;
use crate::font::UiFonts;
use crate::model::{
    CoverArtKey, RepeatMode, ThemeKind, TrackMeta, UiCommand, UiSnapshot, VoiceState,
};
use crate::player_session::{AudioSession, CatalogStatus, SharedAudioFrame, WorkerStatus};
use crate::services::HostServices;
use crate::session::{SessionBridge, SessionCommand};
use crate::theme::{Palette, apply_flowi_theme};
use crate::views::transport_plugin::TransportPluginView;
use crate::views::{chrome, container_auto, sleeve};

const MAX_DISPLAY_VOICES: usize = 4;
const SCOPE_POINTS: usize = 256;

/// Interactive Retrovert desktop UI driven by `flowi`, `playlist-engine`, and [`AudioSession`].
pub struct RetrovertUi {
    demo: DemoSession,
    playlist_engine: PlaylistEngine<PathBuf>,
    active_playlist: Option<PlaylistId>,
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
    last_capture_enabled: Option<bool>,
    // Declared before `host_services` so the view drops before its borrowed service vtables.
    transport_view: Option<TransportPluginView>,
    transport_owner_id: NonZeroU64,
    session_bridge: SessionBridge,
    host_services: HostServices,
}

impl RetrovertUi {
    /// Creates a new UI instance, opening `initial_files` if non-empty.
    #[must_use]
    pub fn new(
        fonts: UiFonts,
        assets: CoverAssets,
        audio: AudioSession,
        initial_files: Vec<PathBuf>,
    ) -> Self {
        let host_services = HostServices::new();
        let transport_view = create_transport_view(&host_services);
        let mut ui = Self {
            demo: DemoSession::new(),
            playlist_engine: PlaylistEngine::new(),
            active_playlist: None,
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
            last_capture_enabled: None,
            transport_view,
            transport_owner_id: NonZeroU64::MIN,
            session_bridge: SessionBridge::new(),
            host_services,
        };
        if !initial_files.is_empty() {
            ui.open_paths(initial_files);
        }
        ui
    }

    /// Appends `paths` (expanding directories) to the active playlist and starts
    /// playback at the first newly added track.
    pub fn open_paths(&mut self, paths: Vec<PathBuf>) {
        let expanded = expand_paths(paths);
        if expanded.is_empty() {
            return;
        }
        if let Some(parent) = expanded[0].parent() {
            self.last_dir = Some(parent.to_path_buf());
        }

        let Some(pl_id) = self.ensure_active_playlist() else {
            return;
        };
        let mut first_new_id: Option<ItemId> = None;
        let mut new_tracks = Vec::with_capacity(expanded.len());
        for path in &expanded {
            let meta = stub_track_meta(path);
            let spec = item_spec_from_meta(path, &meta);
            if let Some(id) = self.playlist_engine.append(pl_id, spec) {
                first_new_id.get_or_insert(id);
                new_tracks.push(meta);
            }
        }

        let Some(first_id) = first_new_id else {
            return;
        };

        if let Some(snap) = self.real_snapshot.as_mut() {
            snap.tracks.extend(new_tracks);
        } else {
            let demo_ref = self.demo.snapshot();
            self.real_snapshot = Some(UiSnapshot {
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
            });
        }
        self.start_playlist_at(pl_id, first_id, 0);
    }

    /// Advances state for one frame and emits the `flowi` layout tree.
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
        let ui_palette = match theme_kind {
            ThemeKind::RetroAmber => AMBER_PALETTE,
            ThemeKind::Modern | ThemeKind::RetroFt2 => DARK_PALETTE,
        };
        let viewport_w = UiInput::viewport_size().x;
        self.host_services
            .prepare_frame(self.fonts.ui, self.fonts.mono, ui_palette, viewport_w);

        self.sync_session_bridge(&catalog);

        let mut commands: Vec<UiCommand> = Vec::new();
        {
            let snap = self
                .real_snapshot
                .as_ref()
                .unwrap_or_else(|| self.demo.snapshot());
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
                    if let Some(view) = self.transport_view.as_mut() {
                        self.host_services.begin_view();
                        self.session_bridge.run_view(view, self.transport_owner_id);
                        self.host_services.end_view();
                    }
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

        // Built-in `sleeve` reads traces directly in real mode until migrated to `RequestViz`.
        let capture_needed = self.real_snapshot.is_some();
        if self.last_capture_enabled != Some(capture_needed) {
            self.last_capture_enabled = Some(capture_needed);
            self.audio.set_capture_enabled(capture_needed);
        }

        for cmd in self.session_bridge.drain_commands() {
            self.handle_session_command(cmd);
        }
        for cmd in commands {
            self.handle_command(cmd);
        }
    }

    fn sync_session_bridge(&mut self, catalog: &CatalogStatus) {
        if self.real_snapshot.is_some() {
            let shared = self.audio.shared();
            let _ = self.session_bridge.sync_for_demand(&shared);
        } else {
            let snap = self.demo.snapshot();
            #[allow(clippy::cast_possible_truncation)]
            let position_ms = (snap.elapsed_sec.max(0.0) * 1000.0) as i64;
            let status = if snap.is_playing {
                WorkerStatus::Playing
            } else if snap.elapsed_sec > 0.0 {
                WorkerStatus::Paused
            } else {
                WorkerStatus::Idle
            };
            let demo_frame = SharedAudioFrame {
                status,
                position_ms,
                subsong: snap.subsong,
                order: snap.order,
                pattern: snap.pattern,
                row: snap.row,
                catalog: catalog.clone(),
                ..SharedAudioFrame::default()
            };
            let _ = self.session_bridge.sync_for_demand(&demo_frame);
        }
    }

    fn active_snapshot(&self) -> &UiSnapshot {
        self.real_snapshot
            .as_ref()
            .unwrap_or_else(|| self.demo.snapshot())
    }

    fn ensure_active_playlist(&mut self) -> Option<PlaylistId> {
        if let Some(id) = self.active_playlist {
            return Some(id);
        }
        let id = self.playlist_engine.create(Some("Session".to_owned()))?;
        self.active_playlist = Some(id);
        Some(id)
    }

    fn current_repeat_mode(&self) -> RepeatMode {
        self.real_snapshot
            .as_ref()
            .map_or(RepeatMode::All, |snap| snap.repeat)
    }

    fn step_track(&mut self, delta: isize) {
        let Some(snap) = self.real_snapshot.as_ref() else {
            return;
        };
        if let Some(next_idx) = wrapped_track_index(snap.current_track, snap.tracks.len(), delta) {
            self.start_playlist_index(next_idx, 0);
        }
    }

    fn start_playlist_index(&mut self, idx: usize, subsong_zero_based: u16) {
        if let Some(pl_id) = self.active_playlist {
            if let Some(item_id) = self
                .playlist_engine
                .playlist(pl_id)
                .and_then(|pl| pl.items().get(idx))
                .map(playlist_engine::Item::id)
            {
                self.start_playlist_at(pl_id, item_id, subsong_zero_based);
            }
        }
    }

    fn start_playlist_at(&mut self, pl_id: PlaylistId, item_id: ItemId, subsong_zero_based: u16) {
        if self.playlist_engine.start(pl_id, Some(item_id)) {
            self.playlist_engine
                .set_mode(playlist_mode_for(self.current_repeat_mode()));
            self.poll_and_mount(subsong_zero_based);
        }
    }

    fn poll_and_mount(&mut self, subsong_zero_based: u16) {
        let Some(pl_id) = self.active_playlist else {
            return;
        };
        let polled = self
            .playlist_engine
            .poll()
            .map(|item| (item.id(), item.payload.clone()));
        let Some((item_id, path)) = polled else {
            return;
        };
        let index = self
            .playlist_engine
            .playlist(pl_id)
            .and_then(|pl| pl.items().iter().position(|item| item.id() == item_id))
            .unwrap_or(0);
        self.mount_real_track(index, path, subsong_zero_based);
    }

    fn handle_session_command(&mut self, cmd: SessionCommand) {
        match cmd {
            SessionCommand::TogglePause => self.handle_command(UiCommand::TogglePlayPause),
            SessionCommand::Stop => self.handle_command(UiCommand::Stop),
            SessionCommand::SetVolume(vol) => self.handle_command(UiCommand::SetVolume(vol)),
            SessionCommand::CheckCatalogUpdates => {
                self.handle_command(UiCommand::CheckPluginUpdates);
            }
            SessionCommand::OpenTrack {
                req_id,
                path,
                subsong,
            } => self.audio.open(req_id, path, subsong),
            SessionCommand::Seek(ms) => self.audio.seek_ms(ms),
        }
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
            UiCommand::TogglePlayPause => self.handle_toggle_play_pause(),
            UiCommand::Stop => self.handle_stop(),
            UiCommand::PrevTrack => self.step_track(-1),
            UiCommand::NextTrack => self.step_track(1),
            UiCommand::SelectTrack(idx) => self.start_playlist_index(idx, 0),
            UiCommand::SeekRatio(ratio) => self.handle_seek_ratio(ratio),
            UiCommand::CycleRepeat => {
                if let Some(snap) = self.real_snapshot.as_mut() {
                    snap.repeat = snap.repeat.next();
                    self.playlist_engine
                        .set_mode(playlist_mode_for(snap.repeat));
                }
            }
            UiCommand::StepSubsong(delta) => self.handle_step_subsong(delta),
            UiCommand::SetVolume(vol) => self.handle_set_volume(vol),
            UiCommand::ToggleMute => self.handle_toggle_mute(),
            other => self.handle_view_toggle(other),
        }
    }

    fn handle_toggle_play_pause(&mut self) {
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
                self.start_playlist_index(idx, sub);
            }
        } else {
            self.audio.toggle_pause();
        }
    }

    fn handle_stop(&mut self) {
        self.audio.stop();
        if let Some(snap) = self.real_snapshot.as_mut() {
            snap.is_playing = false;
            snap.elapsed_sec = 0.0;
            snap.order = 0;
            snap.pattern = 0;
            snap.row = 0;
        }
    }

    fn handle_seek_ratio(&self, ratio: f32) {
        if let Some(snap) = self.real_snapshot.as_ref() {
            if let Some(track) = snap.active_track() {
                #[allow(clippy::cast_possible_truncation)]
                let target_ms = (ratio.clamp(0.0, 1.0) * track.duration_sec * 1000.0) as i64;
                self.audio.seek_ms(target_ms);
            }
        }
    }

    fn handle_step_subsong(&mut self, delta: i32) {
        let target = self.real_snapshot.as_ref().and_then(|snap| {
            let track = snap.active_track()?;
            let path = track.path.clone()?;
            let count = i32::from(track.subsong_count.max(1));
            let cur = i32::from(snap.subsong.max(1)) - 1;
            let next = u16::try_from((cur + delta).rem_euclid(count)).unwrap_or(0);
            Some((snap.current_track, path, next))
        });
        if let Some((idx, path, next)) = target {
            self.mount_real_track(idx, path, next);
        }
    }

    fn handle_set_volume(&mut self, vol: f32) {
        let vol = vol.clamp(0.0, 1.0);
        if let Some(snap) = self.real_snapshot.as_mut() {
            snap.volume = vol;
            if vol > 0.0 {
                snap.muted = false;
            }
        }
        self.audio.set_volume(vol);
    }

    fn handle_toggle_mute(&mut self) {
        let gain = if let Some(snap) = self.real_snapshot.as_mut() {
            snap.muted = !snap.muted;
            if snap.muted { 0.0 } else { snap.volume }
        } else {
            0.0
        };
        self.audio.set_volume(gain);
    }

    fn handle_view_toggle(&mut self, cmd: UiCommand) {
        let Some(snap) = self.real_snapshot.as_mut() else {
            return;
        };
        match cmd {
            UiCommand::ToggleShuffle => snap.shuffle = !snap.shuffle,
            UiCommand::ToggleFavorite => snap.favorite = !snap.favorite,
            UiCommand::ToggleLpFilter => snap.lp_filter = !snap.lp_filter,
            UiCommand::ToggleVoiceMute(idx) => {
                if let Some(v) = snap.voices.get_mut(idx) {
                    v.muted = !v.muted;
                }
            }
            UiCommand::ToggleVoiceSolo(idx) => {
                if let Some(v) = snap.voices.get_mut(idx) {
                    v.solo = !v.solo;
                }
            }
            UiCommand::SetTheme(theme) => snap.theme = theme,
            UiCommand::SetLayout(layout) => snap.layout = layout,
            _ => {}
        }
    }

    fn mount_real_track(&mut self, index: usize, path: PathBuf, subsong_zero_based: u16) {
        let Some(snap) = self.real_snapshot.as_mut() else {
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
        let mut repeat_one_action: Option<(usize, PathBuf, u16)> = None;
        let mut finished_advance = false;
        let mut updated_item_fields: Option<(String, String, u32)> = None;

        {
            let Some(snap) = self.real_snapshot.as_mut() else {
                return;
            };
            let shared = self.audio.shared();

            // Ignore frames belonging to an earlier mount request so rapid
            // track switches cannot overwrite the newly selected row or
            // trigger a stale auto-advance.
            if self.active_mount_req_id != 0 && shared.mount_req_id != self.active_mount_req_id {
                snap.status_message.clone_from(&shared.audio_device_error);
                return;
            }

            snap.is_playing = shared.status == WorkerStatus::Playing;
            #[allow(clippy::cast_precision_loss)]
            {
                snap.elapsed_sec = (shared.position_ms.max(0) as f32) / 1000.0;
            }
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
                    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                    let duration_ms = (meta.duration_sec.max(0.0) * 1000.0) as u32;
                    updated_item_fields =
                        Some((meta.title.clone(), meta.artist.clone(), duration_ms));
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
                if snap.repeat == RepeatMode::One {
                    if let Some(path) = snap.active_track().and_then(|t| t.path.clone()) {
                        repeat_one_action =
                            Some((snap.current_track, path, snap.subsong.saturating_sub(1)));
                    }
                } else {
                    finished_advance = true;
                }
            }
        }

        if let Some((title, artist, duration_ms)) = updated_item_fields {
            if let (Some(pl_id), Some(item_id)) =
                (self.active_playlist, self.playlist_engine.current_item_id())
            {
                self.playlist_engine.edit_item(pl_id, item_id, |item| {
                    item.title = title;
                    item.artist = artist;
                    item.duration_ms = duration_ms;
                });
            }
        }

        if let Some((idx, path, sub)) = repeat_one_action {
            self.mount_real_track(idx, path, sub);
        } else if finished_advance {
            self.playlist_engine.on_finished();
            self.poll_and_mount(0);
        }
    }
}

fn playlist_mode_for(repeat: RepeatMode) -> Mode {
    match repeat {
        RepeatMode::All => Mode::Loop,
        RepeatMode::Off | RepeatMode::One => Mode::Sequential,
    }
}

#[allow(unsafe_code)]
fn create_transport_view(host_services: &HostServices) -> Option<TransportPluginView> {
    host_services.with_get_service(|get_service, ptr| {
        // SAFETY: `get_service` and `ptr` stay valid until `host_services` is dropped, and
        // `transport_view` is declared before `host_services` in `RetrovertUi` so it drops first.
        let services = unsafe { Services::new(Some(get_service), ptr) };
        TransportPluginView::create(&services)
    })
}

fn wrapped_track_index(current: usize, len: usize, delta: isize) -> Option<usize> {
    if len == 0 {
        return None;
    }
    let idx = if delta < 0 {
        let step = delta.unsigned_abs() % len;
        (current + len - step) % len
    } else {
        (current + delta.unsigned_abs()) % len
    };
    Some(idx)
}

fn item_spec_from_meta(path: &Path, meta: &TrackMeta) -> ItemSpec<PathBuf> {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let duration_ms = (meta.duration_sec.max(0.0) * 1000.0) as u32;
    ItemSpec {
        identity: path.to_string_lossy().into_owned(),
        subsong: 0,
        title: meta.title.clone(),
        artist: meta.artist.clone(),
        duration_ms,
        payload: path.to_path_buf(),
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
    let title = path.file_stem().map_or_else(
        || "Untitled".to_owned(),
        |s| s.to_string_lossy().into_owned(),
    );
    let ext = path.extension().map_or_else(
        || ".MOD".to_owned(),
        |e| format!(".{}", e.to_string_lossy().to_ascii_uppercase()),
    );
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playlist_mode_maps_repeat_modes() {
        assert_eq!(playlist_mode_for(RepeatMode::All), Mode::Loop);
        assert_eq!(playlist_mode_for(RepeatMode::Off), Mode::Sequential);
        assert_eq!(playlist_mode_for(RepeatMode::One), Mode::Sequential);
    }

    #[test]
    fn playlist_engine_navigates_and_loops_track_specs() {
        let mut engine = PlaylistEngine::new();
        let pl = engine.create(Some("Session".to_owned())).unwrap();
        let first = engine
            .append(
                pl,
                item_spec_from_meta(
                    Path::new("/music/a.mod"),
                    &stub_track_meta(Path::new("/music/a.mod")),
                ),
            )
            .unwrap();
        let second = engine
            .append(
                pl,
                item_spec_from_meta(
                    Path::new("/music/b.sid"),
                    &stub_track_meta(Path::new("/music/b.sid")),
                ),
            )
            .unwrap();

        assert!(engine.start(pl, Some(first)));
        engine.set_mode(playlist_mode_for(RepeatMode::All));
        assert_eq!(engine.poll().map(playlist_engine::Item::id), Some(first));

        engine.next();
        assert_eq!(engine.poll().map(playlist_engine::Item::id), Some(second));

        engine.on_finished();
        assert_eq!(engine.poll().map(playlist_engine::Item::id), Some(first));
    }

    #[test]
    fn manual_navigation_wraps_and_recovers_after_sequential_finish() {
        assert_eq!(wrapped_track_index(0, 3, -1), Some(2));
        assert_eq!(wrapped_track_index(2, 3, 1), Some(0));
        assert_eq!(wrapped_track_index(0, 0, 1), None);

        let mut engine = PlaylistEngine::new();
        let pl = engine.create(Some("Session".to_owned())).unwrap();
        let first = engine
            .append(
                pl,
                item_spec_from_meta(
                    Path::new("/music/a.mod"),
                    &stub_track_meta(Path::new("/music/a.mod")),
                ),
            )
            .unwrap();
        let second = engine
            .append(
                pl,
                item_spec_from_meta(
                    Path::new("/music/b.sid"),
                    &stub_track_meta(Path::new("/music/b.sid")),
                ),
            )
            .unwrap();

        // Simulate finishing the final track in RepeatMode::Off (Mode::Sequential).
        assert!(engine.start(pl, Some(second)));
        engine.set_mode(playlist_mode_for(RepeatMode::Off));
        assert_eq!(engine.poll().map(playlist_engine::Item::id), Some(second));
        engine.on_finished();
        assert!(engine.poll().is_none());
        assert!(!engine.is_playing());

        // Manual wraparound re-seeds the engine cursor cleanly.
        let prev_idx = wrapped_track_index(1, 2, -1).unwrap();
        let prev_id = engine.playlist(pl).unwrap().items()[prev_idx].id();
        assert!(engine.start(pl, Some(prev_id)));
        assert_eq!(engine.poll().map(playlist_engine::Item::id), Some(first));
    }
}
