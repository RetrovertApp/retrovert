//! UI adapter over the shared [`retrovert_runtime::AudioRuntime`].

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use retrovert_host::ffi::playback::{
    RVChannelDesc, RVColumnDesc, RVColumnKind, RVScrollMode, RVVizCaps,
};
use retrovert_host::service::{
    Setting as HostSetting, SettingSchema, TrackMetadata, Value as HostValue,
};
use retrovert_host::visualization::{VizLayout, VizSnapshot};
use retrovert_library::Entry;
use retrovert_player::BackendError;
use retrovert_plugin_catalog::Phase;
use retrovert_present::{GridColumn, PatternGrid, ScopeTrace, VuMeter};
use retrovert_runtime::{
    AudioRuntime, CatalogSnapshot, InitInfo, MountedTrack, PluginSettingWrite,
    PluginSettingsModule, PluginSource as RuntimePluginSource, RuntimeConfig, RuntimeObserver,
};
use settings_store::{ModuleSpec, ScopeLevel, Setting, SettingValue, SettingsStore};

use crate::model::{TrackMeta, select_voice_scope_indices};

pub use retrovert_runtime::default_catalog_root;

/// Category heading used for playback decoder plugins in the Settings screen.
pub const PLAYBACK_PLUGINS_CATEGORY: &str = "Playback Plugins";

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
    /// Current tracker pattern window and cursor.
    pub pattern_grid: PatternGrid,
    /// Per-channel display labels for pattern channels.
    pub pattern_channel_names: Vec<String>,
    /// Column header labels for each pattern column (e.g. `Note`, `Inst`, `Vol`, `Fx`).
    pub pattern_column_labels: Vec<String>,
    /// Monotonic counter bumped whenever the pattern layout or cell window changes.
    pub pattern_rev: u64,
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
    /// Newly registered playback-plugin settings snapshots waiting for the UI thread.
    pub(crate) pending_plugin_settings: Option<Vec<PluginSettingsModule>>,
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
            pattern_grid: PatternGrid::empty(),
            pattern_channel_names: Vec::new(),
            pattern_column_labels: Vec::new(),
            pattern_rev: 0,
            plugin_name: String::new(),
            loaded_plugins: 0,
            catalog: CatalogStatus::default(),
            audio_device_error: None,
            error: None,
            track_meta: None,
            track_rev: 0,
            pending_plugin_settings: None,
        }
    }
}

impl SharedAudioFrame {
    fn clear_pattern(&mut self) {
        self.pattern_grid = PatternGrid::empty();
        self.pattern_channel_names.clear();
        self.pattern_column_labels.clear();
        self.pattern_rev = self.pattern_rev.wrapping_add(1);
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

    /// Takes any newly registered playback-plugin settings schemas reported by the worker.
    #[must_use]
    pub fn take_plugin_settings(&self) -> Option<Vec<PluginSettingsModule>> {
        lock_unpoison(&self.shared).pending_plugin_settings.take()
    }

    /// Applies updated global settings for playback plugin `reg_id`.
    pub fn set_plugin_settings(&self, reg_id: String, values: Vec<PluginSettingWrite>) {
        if let Some(runtime) = &self.runtime {
            runtime.set_plugin_settings(reg_id, values);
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
    scope_indices: Vec<usize>,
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

    fn on_plugin_settings_registered(&mut self, modules: &[PluginSettingsModule]) {
        lock_unpoison(&self.shared).pending_plugin_settings = Some(modules.to_vec());
    }

    fn on_mounted(&mut self, track: MountedTrack) {
        let (viz, ch_names, pattern_grid, pattern_channel_names, pattern_column_labels) =
            if let Some(layout) = track.layout {
                let raw_names: Vec<String> = layout
                    .scope_channels
                    .iter()
                    .map(|c| padded_str(&c.name).to_owned())
                    .collect();
                let scope_indices = select_voice_scope_indices(&raw_names);
                let ch_names: Vec<String> = scope_indices
                    .iter()
                    .map(|&i| raw_names[i].clone())
                    .collect();
                let (pattern_grid, pattern_channel_names, pattern_column_labels) =
                    build_pattern_state(&layout);
                let viz = ActiveViz {
                    scope_indices,
                    vu: VuMeter::new(layout.scope_channels.len().max(1), VU_FALL_PER_FRAME),
                };
                (
                    Some(viz),
                    ch_names,
                    pattern_grid,
                    pattern_channel_names,
                    pattern_column_labels,
                )
            } else {
                (None, Vec::new(), PatternGrid::empty(), Vec::new(), Vec::new())
            };
        let ch_count = ch_names.len();
        self.viz = viz;

        let meta = build_track_meta(
            &track.path,
            &track.media_extension,
            &track.plugin_name,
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
        s.pattern_grid = pattern_grid;
        s.pattern_channel_names = pattern_channel_names;
        s.pattern_column_labels = pattern_column_labels;
        s.pattern_rev = s.pattern_rev.wrapping_add(1);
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
        s.clear_pattern();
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
        s.clear_pattern();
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
        s.clear_pattern();
    }

    fn on_decode_error(&mut self, err: &BackendError) {
        self.viz = None;
        let mut s = lock_unpoison(&self.shared);
        s.status = WorkerStatus::Error;
        s.has_viz_snapshot = false;
        s.clear_pattern();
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
            if s.pattern_grid.channels() > 0 && s.pattern_grid.fill_from(snap) {
                s.pattern_rev = s.pattern_rev.wrapping_add(1);
            }
            let frame = &mut *s;
            remap_scope_capture(
                &viz.scope_indices,
                &mut frame.traces,
                &mut frame.peaks,
                levels,
                |trace, src_ch| trace.fill_from(snap, src_ch),
            );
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
    let (sound_chip, platform) = classify_format(&entry.format, plugin_name);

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
        sound_chip,
        format_ext,
        platform,
        duration_sec,
        loop_sec: None,
        subsong_count,
    }
}

fn classify_format(fmt: &str, plugin: &str) -> (String, String) {
    match fmt.to_ascii_uppercase().as_str() {
        "SID" | "PSID" | "RSID" => ("MOS 6581 / 8580".to_owned(), "Commodore 64".to_owned()),
        "MOD" | "AHX" | "HVL" | "MDAT" | "TFMX" | "AON" => {
            ("Paula 8364".to_owned(), "Commodore Amiga".to_owned())
        }
        "VGM" | "VGZ" | "SPC" | "NSF" | "GBS" => {
            (plugin.to_owned(), "Console / Arcade".to_owned())
        }
        _ => (plugin.to_owned(), "Tracker / Audio".to_owned()),
    }
}

fn remap_scope_capture(
    scope_indices: &[usize],
    traces: &mut [ScopeTrace],
    peaks: &mut [f32],
    levels: &[f32],
    mut fill_trace: impl FnMut(&mut ScopeTrace, usize),
) {
    for (dst_ch, &src_ch) in scope_indices.iter().enumerate() {
        if let Some(trace) = traces.get_mut(dst_ch) {
            fill_trace(trace, src_ch);
        }
        if let Some(peak) = peaks.get_mut(dst_ch) {
            *peak = levels.get(src_ch).copied().unwrap_or(0.0);
        }
    }
}

const fn column_kind_from_raw(raw: u32) -> RVColumnKind {
    match raw {
        0 => RVColumnKind::Note,
        1 => RVColumnKind::Instrument,
        2 => RVColumnKind::Volume,
        3 => RVColumnKind::Effect,
        4 => RVColumnKind::Param,
        _ => RVColumnKind::Custom,
    }
}

fn padded_str(bytes: &[u8]) -> &str {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    std::str::from_utf8(&bytes[..end]).unwrap_or("")
}

fn build_pattern_state(layout: &VizLayout) -> (PatternGrid, Vec<String>, Vec<String>) {
    let row_budget = usize::try_from(layout.config().pattern_row_budget).unwrap_or(1_024);
    build_pattern_state_from_parts(
        layout.caps,
        layout.scroll_mode,
        &layout.pattern_channels,
        &layout.columns,
        row_budget,
    )
}

fn build_pattern_state_from_parts(
    caps: u32,
    scroll_mode: RVScrollMode,
    pattern_channels: &[RVChannelDesc],
    columns: &[RVColumnDesc],
    row_budget: usize,
) -> (PatternGrid, Vec<String>, Vec<String>) {
    if caps & RVVizCaps::PATTERN_CELLS == 0
        || scroll_mode == RVScrollMode::PerChannel
        || pattern_channels.is_empty()
        || columns.is_empty()
    {
        return (PatternGrid::empty(), Vec::new(), Vec::new());
    }
    let grid_columns: Vec<GridColumn> = columns
        .iter()
        .map(|col| GridColumn {
            width: col.char_width.max(1),
            kind: column_kind_from_raw(col.kind),
        })
        .collect();
    let column_labels: Vec<String> = columns
        .iter()
        .map(|col| padded_str(&col.label).to_owned())
        .collect();
    let channel_names: Vec<String> = pattern_channels
        .iter()
        .map(|ch| padded_str(&ch.name).to_owned())
        .collect();
    let grid = PatternGrid::new(channel_names.len(), &grid_columns, row_budget);
    (grid, channel_names, column_labels)
}

/// Converts a `retrovert-host` playback plugin setting schema into a `settings-store` row.
///
/// Restored playback values that no longer fit their declared range or choice list
/// are clamped / reset to the first valid choice so a single stale value never drops
/// the entire plugin's settings page. Returns `Some((setting, corrected))`, or `None`
/// only for empty choice lists.
pub(crate) fn host_setting_to_store(schema: &SettingSchema) -> Option<(Setting, bool)> {
    let mut corrected = false;
    let value = match &schema.setting {
        HostSetting::Float {
            value,
            start_range,
            end_range,
        } => {
            let range =
                (start_range.is_finite() && end_range.is_finite() && start_range < end_range)
                    .then_some((*start_range, *end_range));
            let val = match range {
                Some((lo, hi)) if value.is_finite() => {
                    let clamped = value.clamp(lo, hi);
                    corrected = (clamped - value).abs() > 0.0;
                    clamped
                }
                Some((lo, _)) => {
                    corrected = true;
                    lo
                }
                None => *value,
            };
            SettingValue::Float { value: val, range }
        }
        HostSetting::Int {
            value,
            start_range,
            end_range,
        } => {
            let range = (start_range < end_range).then_some((*start_range, *end_range));
            let val = range.map_or(*value, |(lo, hi)| {
                let clamped = (*value).clamp(lo, hi);
                corrected = clamped != *value;
                clamped
            });
            SettingValue::Int { value: val, range }
        }
        HostSetting::Bool { value } => SettingValue::Bool(*value),
        HostSetting::IntChoice { value, choices } => {
            let first = choices.first()?.value;
            let val = if choices.iter().any(|c| c.value == *value) {
                *value
            } else {
                corrected = true;
                first
            };
            SettingValue::IntChoice {
                value: val,
                choices: choices.iter().map(|c| (c.name.clone(), c.value)).collect(),
            }
        }
        HostSetting::StrChoice { value, choices } => {
            let first = &choices.first()?.value;
            let val = if choices.iter().any(|c| c.value == *value) {
                value.clone()
            } else {
                corrected = true;
                first.clone()
            };
            SettingValue::StringChoice {
                value: val,
                choices: choices
                    .iter()
                    .map(|c| (c.name.clone(), c.value.clone()))
                    .collect(),
            }
        }
        HostSetting::File { value, extensions } => SettingValue::file(value, extensions),
    };
    Some((
        Setting::new(&schema.id, &schema.name, value)
            .desc(&schema.desc)
            .ceiling(ScopeLevel::GLOBAL),
        corrected,
    ))
}

/// Converts a `settings-store` value into a `retrovert-host` playback plugin value.
pub(crate) fn store_value_to_host(value: &SettingValue) -> Option<HostValue> {
    match value {
        SettingValue::Bool(v) => Some(HostValue::Bool(*v)),
        SettingValue::Int { value, .. } | SettingValue::IntChoice { value, .. } => {
            Some(HostValue::Int(*value))
        }
        SettingValue::Float { value, .. } => Some(HostValue::Float(*value)),
        SettingValue::StringChoice { value, .. }
        | SettingValue::File { value, .. }
        | SettingValue::Text(value) => Some(HostValue::Str(value.clone())),
        SettingValue::Vec2 { .. }
        | SettingValue::Vec3 { .. }
        | SettingValue::Action { .. }
        | SettingValue::Display(_) => None,
    }
}

/// Reconciles playback-plugin settings modules in `store` against `modules`.
///
/// Updates existing modules when their schemas change (preserving still-valid
/// customized values without emitting change notifications) and removes any
/// previously tracked playback-plugin module absent from `modules`.
/// Returns the ids of modules that had at least one restored value clamped or
/// reset to a valid choice so the caller can forward corrected values to the worker.
pub(crate) fn reconcile_plugin_modules(
    store: &mut SettingsStore,
    tracked: &mut HashSet<String>,
    modules: &[PluginSettingsModule],
) -> Vec<String> {
    let mut next_ids = HashSet::with_capacity(modules.len());
    let mut corrected_modules = Vec::new();
    for module in modules {
        if !tracked.contains(&module.reg_id) && store.module_revision(&module.reg_id).is_some() {
            log::warn!(
                "ui: playback plugin '{}' collides with existing non-playback settings module; skipping",
                module.reg_id
            );
            continue;
        }
        let mut any_corrected = false;
        let mut rows = Vec::with_capacity(module.schemas.len());
        for schema in &module.schemas {
            if let Some((setting, was_corrected)) = host_setting_to_store(schema) {
                any_corrected |= was_corrected;
                rows.push(setting);
            }
        }
        match store.sync_module(ModuleSpec {
            id: &module.reg_id,
            category: Some(PLAYBACK_PLUGINS_CATEGORY),
            display_name: &module.reg_id,
            rows: &rows,
        }) {
            Ok(_) => {
                if any_corrected {
                    corrected_modules.push(module.reg_id.clone());
                }
                next_ids.insert(module.reg_id.clone());
            }
            Err(err) => {
                log::warn!(
                    "ui: failed to sync plugin settings '{}': {err:?}",
                    module.reg_id
                );
            }
        }
    }
    for removed in tracked.difference(&next_ids) {
        store.remove_module(removed);
    }
    *tracked = next_ids;
    corrected_modules
}

/// Collects global-scope writes for one playback-plugin module from `store`.
pub(crate) fn collect_plugin_writes(
    store: &SettingsStore,
    reg_id: &str,
) -> Vec<PluginSettingWrite> {
    let Some(view) = store.module_view(reg_id) else {
        return Vec::new();
    };
    view.rows
        .iter()
        .filter_map(|row| {
            let value = store_value_to_host(&row.value)?;
            Some(PluginSettingWrite {
                ext: String::new(),
                id: row.id.clone(),
                value,
            })
        })
        .collect()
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

    #[test]
    fn ui_observer_clears_pattern_grid_on_stop_and_finish() {
        let cols = [GridColumn {
            width: 3,
            kind: RVColumnKind::Note,
        }];
        let shared = Arc::new(Mutex::new(SharedAudioFrame {
            pattern_grid: PatternGrid::new(4, &cols, 16),
            pattern_channel_names: vec!["Ch 1".to_owned()],
            pattern_column_labels: vec!["Note".to_owned()],
            pattern_rev: 1,
            ..SharedAudioFrame::default()
        }));
        let mut observer = UiObserver {
            shared: Arc::clone(&shared),
            viz: None,
        };

        observer.on_stopped();
        {
            let s = lock_unpoison(&shared);
            assert_eq!(s.pattern_grid.channels(), 0);
            assert_eq!(s.pattern_channel_names, [] as [&str; 0]);
            assert_eq!(s.pattern_column_labels, [] as [&str; 0]);
            assert_eq!(s.pattern_rev, 2);
        }

        {
            let mut s = lock_unpoison(&shared);
            s.pattern_grid = PatternGrid::new(2, &cols, 8);
            s.pattern_channel_names = vec!["Ch 1".to_owned(), "Ch 2".to_owned()];
        }
        observer.on_finished();
        {
            let s = lock_unpoison(&shared);
            assert_eq!(s.pattern_grid.channels(), 0);
            assert_eq!(s.pattern_channel_names, [] as [&str; 0]);
            assert_eq!(s.pattern_rev, 3);
        }
    }

    #[test]
    fn build_pattern_state_guards_caps_and_per_channel_scroll_mode() {
        let mut ch_name = [0u8; 24];
        ch_name[..4].copy_from_slice(b"Ch 1");
        let channels = [RVChannelDesc {
            name: ch_name,
            scope_width: 1,
        }];
        let mut note_lbl = [0u8; 16];
        note_lbl[..4].copy_from_slice(b"Note");
        let columns = [
            RVColumnDesc {
                label: note_lbl,
                char_width: 0,
                kind: 0,
            },
            RVColumnDesc {
                label: [0; 16],
                char_width: 3,
                kind: 99,
            },
        ];

        // Missing PATTERN_CELLS cap yields an empty grid.
        let (no_cap, _, _) = build_pattern_state_from_parts(
            RVVizCaps::SCOPE,
            RVScrollMode::Synchronized,
            &channels,
            &columns,
            64,
        );
        assert_eq!(no_cap.channels(), 0);

        // PerChannel scroll mode is rejected until per-channel cursors are rendered.
        let (per_ch, _, _) = build_pattern_state_from_parts(
            RVVizCaps::PATTERN_CELLS,
            RVScrollMode::PerChannel,
            &channels,
            &columns,
            64,
        );
        assert_eq!(per_ch.channels(), 0);

        // Synchronized layout builds the grid, clamping zero char_width and mapping unknown kind.
        let (grid, ch_names, col_labels) = build_pattern_state_from_parts(
            RVVizCaps::PATTERN_CELLS,
            RVScrollMode::Synchronized,
            &channels,
            &columns,
            64,
        );
        assert_eq!(grid.channels(), 1);
        assert_eq!(grid.columns()[0].width, 1);
        assert_eq!(grid.columns()[0].kind, RVColumnKind::Note);
        assert_eq!(grid.columns()[1].width, 3);
        assert_eq!(grid.columns()[1].kind, RVColumnKind::Custom);
        assert_eq!(ch_names, vec!["Ch 1"]);
        assert_eq!(col_labels, vec!["Note", ""]);
    }

    #[test]
    fn remap_scope_capture_skips_leading_master_channel() {
        let raw_names = vec![
            "Master".to_owned(),
            "Channel 1".to_owned(),
            "Channel 2".to_owned(),
        ];
        let indices = select_voice_scope_indices(&raw_names);
        assert_eq!(indices, vec![1, 2]);

        let raw_samples: [&[f32]; 3] = [&[0.9, -0.9], &[0.25, -0.25], &[0.5, -0.5]];
        let raw_levels = [0.95_f32, 0.30, 0.60];
        let mut traces = vec![ScopeTrace::new(4), ScopeTrace::new(4)];
        let mut peaks = vec![0.0_f32; 2];

        remap_scope_capture(&indices, &mut traces, &mut peaks, &raw_levels, |t, src| {
            t.fill(raw_samples[src]);
        });

        assert!((peaks[0] - 0.30).abs() < f32::EPSILON);
        assert!((peaks[1] - 0.60).abs() < f32::EPSILON);
        assert!((traces[0].points()[0].y - 0.25).abs() < f32::EPSILON);
        assert!((traces[1].points()[0].y - 0.50).abs() < f32::EPSILON);
    }

    fn sample_plugin_module() -> PluginSettingsModule {
        use retrovert_host::service::Choice;

        PluginSettingsModule {
            reg_id: "libopenmpt".to_owned(),
            schemas: vec![
                SettingSchema {
                    id: "MasterGain".to_owned(),
                    name: "Master Gain".to_owned(),
                    desc: "Master gain in percent".to_owned(),
                    setting: HostSetting::Float {
                        value: 100.0,
                        start_range: 0.0,
                        end_range: 400.0,
                    },
                },
                SettingSchema {
                    id: "UnboundedFloat".to_owned(),
                    name: "Unbounded".to_owned(),
                    desc: String::new(),
                    setting: HostSetting::Float {
                        value: 1.0,
                        start_range: 0.0,
                        end_range: 0.0,
                    },
                },
                SettingSchema {
                    id: "StereoSeparation".to_owned(),
                    name: "Stereo Separation".to_owned(),
                    desc: "Stereo width".to_owned(),
                    setting: HostSetting::Int {
                        value: 100,
                        start_range: 0,
                        end_range: 200,
                    },
                },
                SettingSchema {
                    id: "AmigaModResampling".to_owned(),
                    name: "Amiga Resampling".to_owned(),
                    desc: "Hardware resampling".to_owned(),
                    setting: HostSetting::Bool { value: false },
                },
                SettingSchema {
                    id: "SampleRate".to_owned(),
                    name: "Sample Rate".to_owned(),
                    desc: "Output sample rate".to_owned(),
                    setting: HostSetting::IntChoice {
                        value: 48_000,
                        choices: vec![
                            Choice {
                                name: "44100 Hz".to_owned(),
                                value: 44_100,
                            },
                            Choice {
                                name: "48000 Hz".to_owned(),
                                value: 48_000,
                            },
                        ],
                    },
                },
                SettingSchema {
                    id: "AmigaModResamplerFilter".to_owned(),
                    name: "Amiga Resampler Filter".to_owned(),
                    desc: "Filter type".to_owned(),
                    setting: HostSetting::StrChoice {
                        value: "auto".to_owned(),
                        choices: vec![
                            Choice {
                                name: "Auto".to_owned(),
                                value: "auto".to_owned(),
                            },
                            Choice {
                                name: "A500".to_owned(),
                                value: "a500filter".to_owned(),
                            },
                        ],
                    },
                },
                SettingSchema {
                    id: "GmDlsPath".to_owned(),
                    name: "GM.DLS Path".to_owned(),
                    desc: "Path to gm.dls".to_owned(),
                    setting: HostSetting::File {
                        value: String::new(),
                        extensions: "dls".to_owned(),
                    },
                },
            ],
        }
    }

    #[test]
    fn plugin_settings_roundtrip_all_five_abi_kinds() {
        use settings_store::{Layer, SettingKey, SettingsError};

        let mut store = SettingsStore::with_scopes(&["ext"]);
        let mut tracked = HashSet::new();
        reconcile_plugin_modules(&mut store, &mut tracked, &[sample_plugin_module()]);
        assert!(tracked.contains("libopenmpt"));
        assert_eq!(store.categories(), vec![PLAYBACK_PLUGINS_CATEGORY]);

        let view = store.module_view("libopenmpt");
        assert!(view.is_some());
        if let Some(view) = view {
            assert_eq!(view.rows[0].ceiling, ScopeLevel::GLOBAL);
            assert!(matches!(
                view.rows[1].value,
                SettingValue::Float { range: None, .. }
            ));
        }

        // Edits pass store validation and serialize back to host Values.
        assert_eq!(
            store.set_at(
                SettingKey::new("libopenmpt", "MasterGain"),
                Layer::Global,
                &SettingValue::Float {
                    value: 120.0,
                    range: None,
                },
            ),
            Ok(())
        );
        assert_eq!(
            store.set_at(
                SettingKey::new("libopenmpt", "AmigaModResampling"),
                Layer::Global,
                &SettingValue::Bool(true),
            ),
            Ok(())
        );
        assert_eq!(
            store.set_at(
                SettingKey::new("libopenmpt", "SampleRate"),
                Layer::Global,
                &SettingValue::Int {
                    value: 44_100,
                    range: None,
                },
            ),
            Ok(())
        );
        assert_eq!(
            store.set_at(
                SettingKey::new("libopenmpt", "AmigaModResamplerFilter"),
                Layer::Global,
                &SettingValue::Text("a500filter".to_owned()),
            ),
            Ok(())
        );
        // Extension overrides are rejected until forwarded to playback decoders.
        assert_eq!(
            store.set_at(
                SettingKey::new("libopenmpt", "StereoSeparation"),
                Layer::override_at("ext", "mod"),
                &SettingValue::Int {
                    value: 50,
                    range: None,
                },
            ),
            Err(SettingsError::ScopeAboveCeiling)
        );

        let writes = collect_plugin_writes(&store, "libopenmpt");
        assert!(writes.iter().any(|w| w.id == "MasterGain" && w.value == HostValue::Float(120.0)));
        assert!(writes.iter().any(|w| w.id == "AmigaModResampling" && w.value == HostValue::Bool(true)));
        assert!(writes.iter().any(|w| w.id == "SampleRate" && w.value == HostValue::Int(44_100)));
        assert!(writes.iter().any(|w| {
            w.id == "AmigaModResamplerFilter" && w.value == HostValue::Str("a500filter".to_owned())
        }));

        // Out-of-range edit is rejected by settings-store.
        assert!(
            store
                .set_at(
                    SettingKey::new("libopenmpt", "StereoSeparation"),
                    Layer::Global,
                    &SettingValue::Int {
                        value: 500,
                        range: None,
                    },
                )
                .is_err()
        );
    }

    #[test]
    fn file_setting_roundtrips_set_and_clear() {
        use settings_store::{Layer, SettingKey};

        let mut store = SettingsStore::with_scopes(&["ext"]);
        let mut tracked = HashSet::new();
        reconcile_plugin_modules(&mut store, &mut tracked, &[sample_plugin_module()]);
        assert_eq!(
            store.set_at(
                SettingKey::new("libopenmpt", "GmDlsPath"),
                Layer::Global,
                &SettingValue::Text("/tmp/gm.dls".to_owned()),
            ),
            Ok(())
        );
        let writes = collect_plugin_writes(&store, "libopenmpt");
        assert!(writes
            .iter()
            .any(|w| w.id == "GmDlsPath" && w.value == HostValue::Str("/tmp/gm.dls".to_owned())));
        assert_eq!(
            store.set_at(
                SettingKey::new("libopenmpt", "GmDlsPath"),
                Layer::Global,
                &SettingValue::Text(String::new()),
            ),
            Ok(())
        );
        let writes = collect_plugin_writes(&store, "libopenmpt");
        assert!(writes
            .iter()
            .any(|w| w.id == "GmDlsPath" && w.value == HostValue::Str(String::new())));
    }

    #[test]
    fn reconcile_plugin_modules_updates_schema_preserves_valid_values_and_prunes() {
        use settings_store::{Layer, Lookup, SettingKey};

        let mut store = SettingsStore::with_scopes(&["ext"]);
        let mut tracked = HashSet::new();
        let initial = sample_plugin_module();
        reconcile_plugin_modules(&mut store, &mut tracked, &[initial]);
        assert_eq!(
            store.set_at(
                SettingKey::new("libopenmpt", "MasterGain"),
                Layer::Global,
                &SettingValue::Float {
                    value: 150.0,
                    range: None,
                },
            ),
            Ok(())
        );
        assert_eq!(store.take_changed_modules(), vec!["libopenmpt".to_owned()]);

        // Upgrade schema: keep MasterGain, narrow StereoSeparation range, drop UnboundedFloat, add NewFlag.
        let upgraded = PluginSettingsModule {
            reg_id: "libopenmpt".to_owned(),
            schemas: vec![
                SettingSchema {
                    id: "MasterGain".to_owned(),
                    name: "Master Gain".to_owned(),
                    desc: "Updated desc".to_owned(),
                    setting: HostSetting::Float {
                        value: 100.0,
                        start_range: 0.0,
                        end_range: 400.0,
                    },
                },
                SettingSchema {
                    id: "NewFlag".to_owned(),
                    name: "New Flag".to_owned(),
                    desc: String::new(),
                    setting: HostSetting::Bool { value: true },
                },
            ],
        };
        reconcile_plugin_modules(&mut store, &mut tracked, &[upgraded]);
        // Must not emit a synthetic change back to the worker.
        assert_eq!(store.take_changed_modules(), [] as [String; 0]);
        assert_eq!(
            store.get_f32(SettingKey::new("libopenmpt", "MasterGain"), Lookup::GLOBAL),
            Some(150.0)
        );
        assert_eq!(
            store.get_bool(SettingKey::new("libopenmpt", "NewFlag"), Lookup::GLOBAL),
            Some(true)
        );
        assert!(store
            .resolve(SettingKey::new("libopenmpt", "UnboundedFloat"), Lookup::GLOBAL)
            .is_none());

        // Empty snapshot prunes removed playback plugins without touching non-plugin modules.
        assert_eq!(
            store.register_module(ModuleSpec {
                id: "retrovert.scopes",
                category: Some("Plugins"),
                display_name: "Scopes",
                rows: &[],
            }),
            Ok(())
        );
        reconcile_plugin_modules(&mut store, &mut tracked, &[]);
        assert!(tracked.is_empty());
        assert!(store.module_view("libopenmpt").is_none());
        assert!(store.module_view("retrovert.scopes").is_some());
    }

    #[test]
    fn ui_observer_stores_pending_plugin_settings() {
        let shared = Arc::new(Mutex::new(SharedAudioFrame::default()));
        let mut observer = UiObserver {
            shared: Arc::clone(&shared),
            viz: None,
        };
        let modules = vec![PluginSettingsModule {
            reg_id: "libopenmpt".to_owned(),
            schemas: Vec::new(),
        }];
        observer.on_plugin_settings_registered(&modules);
        let taken = lock_unpoison(&shared).pending_plugin_settings.take();
        assert_eq!(taken, Some(modules));
        assert!(lock_unpoison(&shared).pending_plugin_settings.is_none());
    }

    #[test]
    fn reconcile_skips_colliding_view_module_and_clamps_stale_values() {
        use retrovert_host::service::Choice;
        let mut store = SettingsStore::new();
        let view_rows = [Setting::new("visible", "Visible", SettingValue::Bool(true))];
        assert_eq!(
            store.register_module(ModuleSpec {
                id: "retrovert.scopes",
                category: Some("Plugins"),
                display_name: "Scopes",
                rows: &view_rows,
            }),
            Ok(())
        );
        let mut tracked = HashSet::new();
        let incoming = [
            PluginSettingsModule {
                reg_id: "retrovert.scopes".to_owned(),
                schemas: vec![SettingSchema {
                    id: "bad".to_owned(),
                    name: "Bad".to_owned(),
                    desc: String::new(),
                    setting: HostSetting::Bool { value: false },
                }],
            },
            PluginSettingsModule {
                reg_id: "clamped".to_owned(),
                schemas: vec![
                    SettingSchema {
                        id: "gain".to_owned(),
                        name: "Gain".to_owned(),
                        desc: String::new(),
                        setting: HostSetting::Float {
                            value: 999.0,
                            start_range: 0.0,
                            end_range: 100.0,
                        },
                    },
                    SettingSchema {
                        id: "ch".to_owned(),
                        name: "Channels".to_owned(),
                        desc: String::new(),
                        setting: HostSetting::IntChoice {
                            value: 4,
                            choices: vec![
                                Choice {
                                    name: "Mono".to_owned(),
                                    value: 1,
                                },
                                Choice {
                                    name: "Stereo".to_owned(),
                                    value: 2,
                                },
                            ],
                        },
                    },
                    SettingSchema {
                        id: "empty".to_owned(),
                        name: "Empty".to_owned(),
                        desc: String::new(),
                        setting: HostSetting::IntChoice {
                            value: 0,
                            choices: vec![],
                        },
                    },
                ],
            },
        ];
        let corrected = reconcile_plugin_modules(&mut store, &mut tracked, &incoming);
        assert_eq!(corrected, vec!["clamped".to_owned()]);
        // Colliding view module was left untouched and not tracked as a playback plugin.
        assert!(!tracked.contains("retrovert.scopes"));
        assert_eq!(
            store.get_bool(
                settings_store::SettingKey::new("retrovert.scopes", "visible"),
                settings_store::Lookup::GLOBAL,
            ),
            Some(true)
        );
        // Out-of-range restored values were clamped/defaulted; empty choice row skipped.
        assert!(tracked.contains("clamped"));
        assert_eq!(
            store.get_f32(
                settings_store::SettingKey::new("clamped", "gain"),
                settings_store::Lookup::GLOBAL,
            ),
            Some(100.0)
        );
        assert_eq!(
            store.get_i32(
                settings_store::SettingKey::new("clamped", "ch"),
                settings_store::Lookup::GLOBAL,
            ),
            Some(1)
        );
        assert_eq!(
            store.module_view("clamped").map(|v| v.rows.len()),
            Some(2)
        );
        // Pruning playback plugins leaves the view module intact.
        reconcile_plugin_modules(&mut store, &mut tracked, &[]);
        assert!(store.module_view("retrovert.scopes").is_some());
        assert!(store.module_view("clamped").is_none());
    }

    #[test]
    #[ignore = "requires OPENMPT_PLUGIN pointing to a built openmpt_playback.so"]
    fn openmpt_real_schemas_register_into_settings_store() {
        use retrovert_host::session::StreamFormat;
        use retrovert_host::visualization::VisualizationConfig;
        use retrovert_player::PlayerBackend;

        let Some(plugin_path) = std::env::var_os("OPENMPT_PLUGIN").map(PathBuf::from) else {
            panic!("OPENMPT_PLUGIN must point to a built openmpt_playback.so");
        };
        let backend = PlayerBackend::new(
            &[plugin_path],
            VisualizationConfig::default(),
            StreamFormat {
                sample_rate: 48_000,
                channels: 2,
            },
            4_096,
        );
        let handle = backend.settings();
        let modules: Vec<PluginSettingsModule> = handle
            .reg_ids()
            .into_iter()
            .map(|reg_id| {
                let schemas = handle.schemas(&reg_id);
                PluginSettingsModule { reg_id, schemas }
            })
            .collect();
        assert_eq!(modules.len(), 1);
        assert_eq!(modules[0].reg_id, "libopenmpt");
        assert_eq!(modules[0].schemas.len(), 10);

        let mut store = SettingsStore::with_scopes(&["ext"]);
        let mut tracked = HashSet::new();
        reconcile_plugin_modules(&mut store, &mut tracked, &modules);
        assert!(tracked.contains("libopenmpt"));
        let view = store.module_view("libopenmpt");
        assert!(view.is_some());
        if let Some(view) = view {
            assert_eq!(view.rows.len(), 10);
        }
    }
}
