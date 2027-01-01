//! UI adapter over the shared [`retrovert_runtime::AudioRuntime`].

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use retrovert_host::service::{MetadataValue, TrackMetadata};
use retrovert_host::visualization::{VizLayout, VizSnapshot};
use retrovert_library::Entry;
use retrovert_player::BackendError;
use retrovert_plugin_catalog::Phase;
use retrovert_present::{ScopeTrace, VuMeter};
use retrovert_runtime::{
    AudioRuntime, CatalogSnapshot, InitInfo, MountedTrack, PluginSource as RuntimePluginSource,
    RuntimeConfig, RuntimeObserver,
};

use crate::model::{CoverArtKey, TrackMeta};

pub use retrovert_runtime::default_catalog_root;

const CAPTURE_INTERVAL: Duration = Duration::from_micros(6_944);
const CATALOG_CHECK_INTERVAL: Duration = Duration::from_hours(1);
const SCOPE_CAPACITY: usize = 256;
const VU_FALL_PER_SECOND: f32 = 3.6;
const VU_FALL_PER_FRAME: f32 = VU_FALL_PER_SECOND * CAPTURE_INTERVAL.as_secs_f32();
const INITIAL_VOLUME: f32 = 0.78;

/// Plugin discovery mode for [`AudioSession`].
#[derive(Clone, Debug)]
pub enum PluginSource {
    /// Follow the signed TUF plugin store channel beneath `root`.
    Catalog {
        /// Directory owning catalog trust state, cache, payloads, and activation log.
        root: PathBuf,
    },
    /// Load plugins directly from local directories (for dev overrides or offline/headless runs).
    Local(Vec<PathBuf>),
}

/// High-level catalog update phase displayed in the UI top bar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CatalogPhase {
    /// No update activity is in progress.
    #[default]
    Idle,
    /// Checking the update channel for a newer generation.
    Checking,
    /// Downloading or staging a newer generation.
    Applying,
}

/// Snapshot of plugin catalog state rendered by the UI.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CatalogStatus {
    /// Whether the signed plugin store is active.
    pub store_enabled: bool,
    /// Currently active generation id, if any.
    pub active_generation: Option<String>,
    /// Generation id queued for activation, if any.
    pub pending_generation: Option<String>,
    /// Current catalog update phase.
    pub phase: CatalogPhase,
    /// Download/apply progress in `0.0..=1.0`.
    pub progress: f32,
    /// Number of local plugins loaded when not using the store.
    pub loaded_plugins: usize,
    /// Most recent catalog error, if any.
    pub last_error: Option<String>,
}

/// High-level playback worker status observed by the UI.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WorkerStatus {
    /// No track is mounted.
    #[default]
    Idle,
    /// Audio is actively playing.
    Playing,
    /// Playback is paused.
    Paused,
    /// The track reached its end and finished draining.
    Finished,
    /// Mounting or decoding failed.
    Error,
}

/// Shared playback, visualization, and catalog state published by the audio worker.
pub struct SharedAudioFrame {
    /// Current worker status.
    pub status: WorkerStatus,
    /// Request id of the most recently processed mount command.
    pub mount_req_id: u64,
    /// Current playhead position in milliseconds.
    pub position_ms: i64,
    /// Estimated track duration in milliseconds.
    pub duration_ms: i64,
    /// One-based active subsong index.
    pub subsong: u16,
    /// Total number of subsongs in the active track.
    pub subsong_count: u16,
    /// Current tracker order position.
    pub order: u8,
    /// Current tracker pattern index.
    pub pattern: u8,
    /// Current tracker row index.
    pub row: u32,
    /// Whether `traces` and `peaks` reflect a valid completed capture snapshot.
    pub has_viz_snapshot: bool,
    /// Per-channel oscilloscope traces.
    pub traces: Vec<ScopeTrace>,
    /// Per-channel display labels.
    pub channel_names: Vec<String>,
    /// Per-channel VU peak levels.
    pub peaks: Vec<f32>,
    /// Active decoder plugin name.
    pub plugin_name: String,
    /// Count of locally discovered plugins.
    pub loaded_plugins: usize,
    /// Plugin catalog status snapshot.
    pub catalog: CatalogStatus,
    /// Non-fatal audio device initialization error, if any.
    pub audio_device_error: Option<String>,
    /// Most recent playback or mount error, if any.
    pub error: Option<String>,
    /// Probed metadata for the mounted track.
    pub(crate) track_meta: Option<TrackMeta>,
    /// Monotonic counter bumped whenever a new track mounts.
    pub track_rev: u64,
}

impl Default for SharedAudioFrame {
    fn default() -> Self {
        Self {
            status: WorkerStatus::Idle,
            mount_req_id: 0,
            position_ms: 0,
            duration_ms: 0,
            subsong: 1,
            subsong_count: 1,
            order: 0,
            pattern: 0,
            row: 0,
            has_viz_snapshot: false,
            traces: Vec::new(),
            channel_names: Vec::new(),
            peaks: Vec::new(),
            plugin_name: String::new(),
            loaded_plugins: 0,
            catalog: CatalogStatus::default(),
            audio_device_error: None,
            error: None,
            track_meta: None,
            track_rev: 0,
        }
    }
}

/// UI handle owning the shared [`AudioRuntime`] and synchronized frame state.
pub struct AudioSession {
    runtime: Option<AudioRuntime>,
    shared: Arc<Mutex<SharedAudioFrame>>,
}

impl AudioSession {
    /// Starts the background audio/catalog runtime with the given plugin source.
    #[must_use]
    pub fn start(source: PluginSource, enable_audio_output: bool) -> Self {
        let shared = Arc::new(Mutex::new(SharedAudioFrame::default()));
        let runtime_source = match source {
            PluginSource::Catalog { root } => RuntimePluginSource::Catalog {
                root,
                check_interval: CATALOG_CHECK_INTERVAL,
                auto_apply: true,
                fallback_to_local: true,
            },
            PluginSource::Local(dirs) => RuntimePluginSource::Local(dirs),
        };
        let mut config = RuntimeConfig::new(runtime_source, enable_audio_output);
        config.capture_interval = Some(CAPTURE_INTERVAL);
        config.initial_volume = INITIAL_VOLUME;

        let observer = UiObserver {
            shared: Arc::clone(&shared),
            viz: None,
        };
        let runtime = match AudioRuntime::start(config, observer) {
            Ok(runtime) => Some(runtime),
            Err(err) => {
                let mut frame = lock_unpoison(&shared);
                frame.status = WorkerStatus::Error;
                frame.error = Some(format!("audio worker failed to start: {err}"));
                None
            }
        };

        Self { runtime, shared }
    }

    /// Requests mounting `path` at zero-based `subsong`, tagged with `req_id`.
    pub fn open(&self, req_id: u64, path: PathBuf, subsong: u16) {
        if let Some(runtime) = &self.runtime {
            runtime.open(req_id, path, subsong);
        }
    }

    /// Toggles playback pause.
    pub fn toggle_pause(&self) {
        if let Some(runtime) = &self.runtime {
            runtime.toggle_pause();
        }
    }

    /// Stops playback and clears the active session.
    pub fn stop(&self) {
        if let Some(runtime) = &self.runtime {
            runtime.stop();
        }
    }

    /// Seeks to `ms` milliseconds.
    pub fn seek_ms(&self, ms: i64) {
        if let Some(runtime) = &self.runtime {
            runtime.seek_ms(ms);
        }
    }

    /// Sets output gain clamped to `0.0..=1.0`.
    pub fn set_volume(&self, gain: f32) {
        if let Some(runtime) = &self.runtime {
            runtime.set_volume(gain);
        }
    }

    /// Requests an immediate plugin catalog update check.
    pub fn check_plugin_updates(&self) {
        if let Some(runtime) = &self.runtime {
            runtime.check_plugin_updates();
        }
    }

    /// Enables or disables visualization snapshot capture on the audio worker.
    pub fn set_capture_enabled(&self, enabled: bool) {
        if let Some(runtime) = &self.runtime {
            runtime.set_capture_enabled(enabled);
        }
    }

    /// Returns a cloned snapshot of the current catalog status.
    #[must_use]
    pub fn catalog_status(&self) -> CatalogStatus {
        lock_unpoison(&self.shared).catalog.clone()
    }

    /// Locks the shared audio frame for reading.
    pub fn shared(&self) -> MutexGuard<'_, SharedAudioFrame> {
        lock_unpoison(&self.shared)
    }
}

struct ActiveViz {
    layout: Arc<VizLayout>,
    vu: VuMeter,
}

struct UiObserver {
    shared: Arc<Mutex<SharedAudioFrame>>,
    viz: Option<ActiveViz>,
}

impl RuntimeObserver for UiObserver {
    fn on_initialized(&mut self, info: InitInfo) {
        let mut s = lock_unpoison(&self.shared);
        s.loaded_plugins = info.loaded_plugins;
        s.catalog.store_enabled = info.store_enabled;
        s.catalog.loaded_plugins = info.loaded_plugins;
        s.catalog.last_error = info.catalog_error;
        s.audio_device_error = info
            .audio_device_error
            .map(|err| format!("audio device: {err}"));
    }

    fn on_mounted(&mut self, track: MountedTrack) {
        let (viz, ch_names, ch_count) = if let Some(layout) = track.layout {
            let ch_names: Vec<String> = layout
                .scope_channels
                .iter()
                .map(|c| padded_str(&c.name).to_owned())
                .collect();
            let ch_count = ch_names.len();
            let viz = ActiveViz {
                layout,
                vu: VuMeter::new(ch_count.max(1), VU_FALL_PER_FRAME),
            };
            (Some(viz), ch_names, ch_count)
        } else {
            (None, Vec::new(), 0)
        };
        self.viz = viz;

        let meta = build_track_meta(
            &track.path,
            &track.media_extension,
            &track.plugin_name,
            ch_count,
            track.metadata.as_ref(),
        );
        #[allow(clippy::cast_possible_truncation)]
        let duration_ms = (meta.duration_sec * 1000.0) as i64;
        let subsong_count = meta.subsong_count;

        let mut s = lock_unpoison(&self.shared);
        s.mount_req_id = track.req_id;
        s.status = WorkerStatus::Playing;
        s.position_ms = 0;
        s.duration_ms = duration_ms;
        s.subsong = track.subsong.saturating_add(1);
        s.subsong_count = subsong_count;
        s.order = 0;
        s.pattern = 0;
        s.row = 0;
        s.has_viz_snapshot = false;
        s.traces = (0..ch_count)
            .map(|_| ScopeTrace::new(SCOPE_CAPACITY))
            .collect();
        s.channel_names = ch_names;
        s.peaks = vec![0.0; ch_count];
        s.plugin_name = track.plugin_name;
        s.error = None;
        s.track_meta = Some(meta);
        s.track_rev = s.track_rev.wrapping_add(1);
    }

    fn on_mount_error(&mut self, req_id: u64, path: &Path, err: &BackendError) {
        self.viz = None;
        let mut s = lock_unpoison(&self.shared);
        s.mount_req_id = req_id;
        s.status = WorkerStatus::Error;
        s.has_viz_snapshot = false;
        s.track_meta = None;
        let source_desc = if s.catalog.store_enabled {
            match &s.catalog.active_generation {
                Some(gen_id) => {
                    let short: String = gen_id.chars().take(8).collect();
                    format!("catalog {short}")
                }
                None => "catalog syncing".to_owned(),
            }
        } else {
            format!("{} local plugins", s.loaded_plugins)
        };
        s.error = Some(format!(
            "cannot play {}: {err} ({source_desc})",
            path.file_name().map_or_else(
                || path.display().to_string(),
                |n| n.to_string_lossy().into_owned()
            ),
        ));
    }

    fn on_pause_changed(&mut self, playing: bool) {
        lock_unpoison(&self.shared).status = if playing {
            WorkerStatus::Playing
        } else {
            WorkerStatus::Paused
        };
    }

    fn on_stopped(&mut self) {
        self.viz = None;
        let mut s = lock_unpoison(&self.shared);
        s.status = WorkerStatus::Idle;
        s.position_ms = 0;
        s.order = 0;
        s.pattern = 0;
        s.row = 0;
        s.has_viz_snapshot = false;
        s.error = None;
        for trace in &mut s.traces {
            trace.fill(&[]);
        }
        s.peaks.fill(0.0);
    }

    fn on_seeked(&mut self, _requested_ms: i64, reached_ms: Option<i64>, _plugin_name: &str) {
        if let Some(reached) = reached_ms {
            lock_unpoison(&self.shared).position_ms = reached;
        }
    }

    fn on_finished(&mut self) {
        self.viz = None;
        let mut s = lock_unpoison(&self.shared);
        s.status = WorkerStatus::Finished;
        s.has_viz_snapshot = false;
    }

    fn on_decode_error(&mut self, err: &BackendError) {
        self.viz = None;
        let mut s = lock_unpoison(&self.shared);
        s.status = WorkerStatus::Error;
        s.has_viz_snapshot = false;
        s.error = Some(format!("decode error: {err}"));
    }

    fn on_capture(&mut self, position_ms: Option<i64>, snapshot: Option<&VizSnapshot>) {
        if let (Some(viz), Some(snap)) = (self.viz.as_mut(), snapshot) {
            viz.vu.tick_from(snap);
            let levels = viz.vu.levels();
            let mut s = lock_unpoison(&self.shared);
            s.position_ms = position_ms.unwrap_or(s.position_ms);
            s.has_viz_snapshot = true;
            if let Some(tp) = snap.position {
                s.order = u8::try_from(tp.order).unwrap_or(u8::MAX);
                s.pattern = u8::try_from(tp.pattern).unwrap_or(u8::MAX);
                s.row = tp.row;
            }
            let ch_count = viz.layout.scope_channels.len();
            for ch in 0..ch_count {
                if let Some(trace) = s.traces.get_mut(ch) {
                    trace.fill_from(snap, ch);
                }
                if let Some(peak) = s.peaks.get_mut(ch) {
                    *peak = levels.get(ch).copied().unwrap_or(0.0);
                }
            }
        } else {
            let mut s = lock_unpoison(&self.shared);
            s.has_viz_snapshot = false;
            if let Some(pos) = position_ms {
                s.position_ms = pos;
            }
        }
    }

    fn on_catalog_updated(&mut self, snapshot: &CatalogSnapshot) {
        let phase = match snapshot.updater.phase {
            Phase::Checking => CatalogPhase::Checking,
            Phase::Applying => CatalogPhase::Applying,
            _ => CatalogPhase::Idle,
        };
        let mut s = lock_unpoison(&self.shared);
        s.catalog.store_enabled = true;
        s.catalog
            .active_generation
            .clone_from(&snapshot.active_generation);
        s.catalog
            .pending_generation
            .clone_from(&snapshot.pending_generation);
        s.catalog.phase = phase;
        s.catalog.progress = snapshot.updater.progress;
        s.catalog
            .last_error
            .clone_from(&snapshot.updater.last_error);
    }
}

fn lock_unpoison<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    match m.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    }
}

fn build_track_meta(
    path: &Path,
    media_ext: &str,
    plugin_name: &str,
    scope_channels: usize,
    metadata: Option<&TrackMetadata>,
) -> TrackMeta {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let ext_clean = if media_ext.is_empty() {
        path.extension().map_or_else(
            || "MOD".to_owned(),
            |e| e.to_string_lossy().to_ascii_uppercase(),
        )
    } else {
        media_ext.trim_start_matches('.').to_ascii_uppercase()
    };
    let entry = Entry::describe(0, parent, path, &ext_clean, metadata);

    #[allow(clippy::cast_possible_truncation)]
    let subsong_count = entry.subsongs.clamp(1, u32::from(u16::MAX)) as u16;
    #[allow(clippy::cast_precision_loss)]
    let duration_sec = if entry.duration_ms > 0 {
        entry.duration_ms as f32 / 1000.0
    } else {
        180.0
    };

    let format_ext = format!(".{}", entry.format);
    let (sound_chip, platform, cover) = classify_format(&entry.format, plugin_name);
    let collection = metadata
        .and_then(|m| text_tag(m, "album"))
        .map(str::to_ascii_uppercase)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("{} DECODER", plugin_name.to_ascii_uppercase()));

    #[allow(clippy::cast_possible_truncation)]
    let year = entry.year.min(u32::from(u16::MAX)) as u16;
    #[allow(clippy::cast_possible_truncation)]
    let channels = scope_channels.clamp(1, 32) as u8;

    TrackMeta {
        path: Some(path.to_path_buf()),
        title: if entry.title.is_empty() {
            "Untitled".to_owned()
        } else {
            entry.title
        },
        artist: if entry.composer.is_empty() {
            "Unknown Artist".to_owned()
        } else {
            entry.composer
        },
        group: if entry.group.is_empty() {
            plugin_name.to_owned()
        } else {
            entry.group
        },
        collection,
        year,
        sound_chip,
        format_ext,
        channels,
        platform,
        bpm: 125,
        speed: 6,
        duration_sec,
        loop_sec: None,
        subsong_count,
        cover,
    }
}

fn classify_format(fmt: &str, plugin: &str) -> (String, String, CoverArtKey) {
    match fmt.to_ascii_uppercase().as_str() {
        "SID" | "PSID" | "RSID" => (
            "MOS 6581 / 8580".to_owned(),
            "Commodore 64".to_owned(),
            CoverArtKey::SidSilicon,
        ),
        "MOD" | "AHX" | "HVL" | "MDAT" | "TFMX" | "AON" => (
            "Paula 8364".to_owned(),
            "Commodore Amiga".to_owned(),
            CoverArtKey::AmigaCopper,
        ),
        "VGM" | "VGZ" | "SPC" | "NSF" | "GBS" => (
            plugin.to_owned(),
            "Console / Arcade".to_owned(),
            CoverArtKey::WireframeRidge,
        ),
        _ => (
            plugin.to_owned(),
            "Tracker / Audio".to_owned(),
            CoverArtKey::MagneticTape,
        ),
    }
}

fn text_tag<'a>(metadata: &'a TrackMetadata, key: &str) -> Option<&'a str> {
    metadata.tags.iter().find_map(|tag| match &tag.value {
        MetadataValue::Text(text) if tag.key.eq_ignore_ascii_case(key) => Some(text.text.as_str()),
        MetadataValue::Text(_) | MetadataValue::Number(_) => None,
    })
}

fn padded_str(bytes: &[u8]) -> &str {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    std::str::from_utf8(&bytes[..end]).unwrap_or("")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ui_observer_clears_has_viz_snapshot_and_updates_position() {
        let shared = Arc::new(Mutex::new(SharedAudioFrame {
            has_viz_snapshot: true,
            position_ms: 100,
            ..SharedAudioFrame::default()
        }));
        let mut observer = UiObserver {
            shared: Arc::clone(&shared),
            viz: None,
        };

        observer.on_capture(Some(250), None);
        {
            let s = lock_unpoison(&shared);
            assert!(!s.has_viz_snapshot);
            assert_eq!(s.position_ms, 250);
        }

        lock_unpoison(&shared).has_viz_snapshot = true;
        observer.on_stopped();
        assert!(!lock_unpoison(&shared).has_viz_snapshot);

        lock_unpoison(&shared).has_viz_snapshot = true;
        observer.on_finished();
        assert!(!lock_unpoison(&shared).has_viz_snapshot);
    }
}
