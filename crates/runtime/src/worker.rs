//! Shared background audio and plugin-catalog worker runtime.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use retrovert_host::ffi::playback::RVSettingsUpdate;
use retrovert_host::service::{
    Extension, RegistrationId, SettingId, SettingSchema, SettingsHandle, SettingsUpdate,
    TrackMetadata, Value,
};
use retrovert_host::session::StreamFormat;
use retrovert_host::visualization::{VisualizationConfig, VizLayout, VizSnapshot};
use retrovert_player::{BackendError, PlaybackBackend, PlaybackStatus, PlayerBackend};
use retrovert_plugin_catalog::{CatalogConfig, Event, PluginCatalog, StatusSnapshot};

use crate::channel::{dev_catalog_config, discover_plugin_files};
use crate::output::{
    AudioOutput, AudioRingProducer, CHANNELS, MAX_FRAMES, SAMPLE_RATE, audio_ring,
    start_cpal_output,
};

const WORKER_SLEEP: Duration = Duration::from_millis(2);
/// Default amount of decoded audio kept buffered ahead of the audio device (~60 ms).
pub const DEFAULT_BUFFER_SAMPLES: usize = (SAMPLE_RATE as usize / 1_000 * 60) * CHANNELS as usize;
/// Default cadence for polling catalog status updates.
pub const DEFAULT_CATALOG_POLL_INTERVAL: Duration = Duration::from_millis(250);

/// Where the runtime obtains its decoder plugins.
#[derive(Clone, Debug)]
pub enum PluginSource {
    /// Follow the signed TUF plugin catalog channel beneath `root`.
    Catalog {
        /// Directory owning catalog trust state, cache, payloads, and activation log.
        root: PathBuf,
        /// Minimum interval between channel update checks.
        check_interval: Duration,
        /// Whether discovered updates are downloaded automatically.
        auto_apply: bool,
        /// Whether to fall back to local plugin discovery if catalog init fails.
        fallback_to_local: bool,
    },
    /// Load plugins directly from local directories (for dev overrides or offline runs).
    Local(Vec<PathBuf>),
}

/// Configuration for [`AudioRuntime::start`].
#[derive(Clone, Debug)]
pub struct RuntimeConfig {
    /// Plugin source (signed catalog or local directories).
    pub source: PluginSource,
    /// Whether to open the default `cpal` audio output device.
    pub enable_audio_output: bool,
    /// Target buffered samples ahead of the output device.
    pub buffer_samples: usize,
    /// Optional visualization capture cadence (`None` disables capture).
    pub capture_interval: Option<Duration>,
    /// Cadence for publishing catalog status snapshots to the observer.
    pub catalog_poll_interval: Duration,
    /// Initial output gain in `0.0..=1.0`.
    pub initial_volume: f32,
}

impl RuntimeConfig {
    /// Creates a configuration with standard buffer and polling defaults.
    #[must_use]
    pub fn new(source: PluginSource, enable_audio_output: bool) -> Self {
        Self {
            source,
            enable_audio_output,
            buffer_samples: DEFAULT_BUFFER_SAMPLES,
            capture_interval: None,
            catalog_poll_interval: DEFAULT_CATALOG_POLL_INTERVAL,
            initial_volume: 1.0,
        }
    }
}

/// Initialization summary delivered once when the worker starts.
#[derive(Clone, Debug)]
pub struct InitInfo {
    /// Whether the signed plugin catalog store is active.
    pub store_enabled: bool,
    /// Number of local plugins discovered (0 when driven by the catalog).
    pub loaded_plugins: usize,
    /// Non-fatal catalog initialization error, if any.
    pub catalog_error: Option<String>,
    /// Non-fatal audio output initialization error, if any.
    pub audio_device_error: Option<String>,
}

/// Details of a newly mounted track.
#[derive(Debug)]
pub struct MountedTrack {
    /// Caller-supplied request identifier for correlating rapid track switches.
    pub req_id: u64,
    /// Mounted media path.
    pub path: PathBuf,
    /// Zero-based subsong index.
    pub subsong: u16,
    /// Name of the decoder plugin handling the track.
    pub plugin_name: String,
    /// Normalized media extension reported by the decoder.
    pub media_extension: String,
    /// Probed static track metadata, if available.
    pub metadata: Option<TrackMetadata>,
    /// Visualization layout advertised by the decoder, if any.
    pub layout: Option<Arc<VizLayout>>,
    /// Active catalog generation id at mount time, if any.
    pub active_generation: Option<String>,
}

/// Snapshot of the plugin catalog and updater state.
#[derive(Clone, Debug)]
pub struct CatalogSnapshot {
    /// Currently active generation id.
    pub active_generation: Option<String>,
    /// Generation id queued for activation at the next stop/mount boundary.
    pub pending_generation: Option<String>,
    /// Underlying updater status snapshot.
    pub updater: StatusSnapshot,
}

/// Full point-in-time playback and catalog status returned on [`AudioRuntime::request_status`].
#[derive(Clone, Debug)]
pub struct RuntimeStatus {
    /// Current playback status.
    pub playback: PlaybackStatus,
    /// Selected decoder plugin name, or empty when idle.
    pub plugin_name: String,
    /// Mounted media extension, or empty when idle.
    pub media_extension: String,
    /// Current playhead position in milliseconds, if known.
    pub position_ms: Option<i64>,
    /// Catalog snapshot, when running with a signed catalog.
    pub catalog: Option<CatalogSnapshot>,
    /// Recent catalog activation history events.
    pub history: Vec<Event>,
}

/// Snapshot of one playback plugin's registered settings module.
#[derive(Clone, Debug, PartialEq)]
pub struct PluginSettingsModule {
    /// Registration identifier reported by the plugin (for example `"libopenmpt"`).
    pub reg_id: String,
    /// Declared setting rows and their current global values.
    pub schemas: Vec<SettingSchema>,
}

/// One setting value update directed to a playback plugin.
#[derive(Clone, Debug, PartialEq)]
pub struct PluginSettingWrite {
    /// Normalized extension selector (empty for global scope).
    pub ext: String,
    /// Setting identifier within the plugin registration.
    pub id: String,
    /// New typed value.
    pub value: Value,
}

/// Callbacks invoked on the audio worker thread as runtime state changes.
pub trait RuntimeObserver: Send + 'static {
    /// Called once after backend and catalog initialization completes.
    fn on_initialized(&mut self, _info: InitInfo) {}
    /// Called when playback plugin settings schemas are registered or updated after a swap.
    fn on_plugin_settings_registered(&mut self, _modules: &[PluginSettingsModule]) {}
    /// Called when a track mounts successfully.
    fn on_mounted(&mut self, _track: MountedTrack) {}
    /// Called when mounting a track fails.
    fn on_mount_error(&mut self, _req_id: u64, _path: &Path, _err: &BackendError) {}
    /// Called when pause state toggles (`true` = playing, `false` = paused).
    fn on_pause_changed(&mut self, _playing: bool) {}
    /// Called when playback is explicitly stopped.
    fn on_stopped(&mut self) {}
    /// Called after a seek attempt (`reached_ms` is `None` if unsupported/refused).
    fn on_seeked(&mut self, _requested_ms: i64, _reached_ms: Option<i64>, _plugin_name: &str) {}
    /// Called when playback finishes (after draining any buffered output).
    fn on_finished(&mut self) {}
    /// Called when decoding fails mid-track.
    fn on_decode_error(&mut self, _err: &BackendError) {}
    /// Called at `capture_interval` while playing, with the latest visualization snapshot.
    fn on_capture(&mut self, _position_ms: Option<i64>, _snapshot: Option<&VizSnapshot>) {}
    /// Called periodically and on manual checks when running with a catalog.
    fn on_catalog_updated(&mut self, _snapshot: &CatalogSnapshot) {}
    /// Called in response to [`AudioRuntime::request_status`].
    fn on_status_requested(&mut self, _status: &RuntimeStatus) {}
}

enum WorkerCmd {
    Open {
        req_id: u64,
        path: PathBuf,
        subsong: u16,
    },
    TogglePause,
    Stop,
    SeekMs(i64),
    SetVolume(f32),
    CheckUpdates,
    RequestStatus,
    SetCaptureEnabled(bool),
    SetPluginSettings {
        reg_id: String,
        values: Vec<PluginSettingWrite>,
    },
    Quit,
}

/// Handle to the running audio/catalog worker thread and optional `cpal` stream.
pub struct AudioRuntime {
    cmd_tx: Sender<WorkerCmd>,
    _output: Option<AudioOutput>,
    worker: Option<JoinHandle<()>>,
}

impl AudioRuntime {
    /// Starts the audio/catalog worker thread and optionally opens `cpal` output.
    pub fn start(
        config: RuntimeConfig,
        observer: impl RuntimeObserver,
    ) -> Result<Self, std::io::Error> {
        let min_ring = config
            .buffer_samples
            .max(MAX_FRAMES as usize * usize::from(CHANNELS));
        let ring_capacity = min_ring.saturating_mul(2);
        let (producer, consumer) = audio_ring(ring_capacity);

        let (output, audio_device_error) = if config.enable_audio_output {
            match start_cpal_output(consumer) {
                Ok(out) => (Some(out), None),
                Err(err) => (None, Some(err)),
            }
        } else {
            (None, None)
        };

        let worker_producer = output.as_ref().map(|_| producer);
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let worker = thread::Builder::new()
            .name("retrovert-audio".to_owned())
            .spawn(move || {
                worker_loop(
                    &config,
                    audio_device_error,
                    worker_producer,
                    &cmd_rx,
                    observer,
                );
            })?;

        Ok(Self {
            cmd_tx,
            _output: output,
            worker: Some(worker),
        })
    }

    /// Requests mounting `path` at `subsong` (zero-based) tagged with `req_id`.
    pub fn open(&self, req_id: u64, path: PathBuf, subsong: u16) {
        let _ = self.cmd_tx.send(WorkerCmd::Open {
            req_id,
            path,
            subsong,
        });
    }

    /// Toggles pause on the active session.
    pub fn toggle_pause(&self) {
        let _ = self.cmd_tx.send(WorkerCmd::TogglePause);
    }

    /// Stops playback and closes the current session.
    pub fn stop(&self) {
        let _ = self.cmd_tx.send(WorkerCmd::Stop);
    }

    /// Seeks the active session to `ms` milliseconds.
    pub fn seek_ms(&self, ms: i64) {
        let _ = self.cmd_tx.send(WorkerCmd::SeekMs(ms));
    }

    /// Sets output volume gain clamped to `0.0..=1.0` (non-finite values map to `0.0`).
    pub fn set_volume(&self, gain: f32) {
        let _ = self.cmd_tx.send(WorkerCmd::SetVolume(gain));
    }

    /// Triggers an immediate catalog channel check.
    pub fn check_plugin_updates(&self) {
        let _ = self.cmd_tx.send(WorkerCmd::CheckUpdates);
    }

    /// Requests a full [`RuntimeStatus`] callback on the observer.
    pub fn request_status(&self) {
        let _ = self.cmd_tx.send(WorkerCmd::RequestStatus);
    }

    /// Enables or disables visualization snapshot capture while keeping
    /// `position_ms` observer updates active (no-op if `capture_interval` is `None`).
    pub fn set_capture_enabled(&self, enabled: bool) {
        let _ = self.cmd_tx.send(WorkerCmd::SetCaptureEnabled(enabled));
    }

    /// Applies one or more settings updates for playback plugin `reg_id` and
    /// notifies the active session once if any value changed.
    pub fn set_plugin_settings(&self, reg_id: String, values: Vec<PluginSettingWrite>) {
        if values.is_empty() {
            return;
        }
        let _ = self.cmd_tx.send(WorkerCmd::SetPluginSettings { reg_id, values });
    }

    /// Returns `true` while the background audio worker thread is still alive.
    #[must_use]
    pub fn is_running(&self) -> bool {
        self.worker.as_ref().is_some_and(|h| !h.is_finished())
    }
}

impl Drop for AudioRuntime {
    fn drop(&mut self) {
        let _ = self.cmd_tx.send(WorkerCmd::Quit);
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

struct Pacer {
    last: Instant,
    owed: f64,
}

impl Pacer {
    fn new() -> Self {
        Self {
            last: Instant::now(),
            owed: 0.0,
        }
    }

    fn reset(&mut self) {
        self.last = Instant::now();
        self.owed = 0.0;
    }

    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    fn earn(&mut self) -> u32 {
        let now = Instant::now();
        self.owed += now.duration_since(self.last).as_secs_f64() * f64::from(SAMPLE_RATE);
        self.last = now;
        self.owed = self.owed.min(f64::from(MAX_FRAMES));
        self.owed.max(0.0) as u32
    }

    fn spend(&mut self, frames: u32) {
        self.owed = (self.owed - f64::from(frames)).max(0.0);
    }
}

fn sanitize_gain(gain: f32) -> f32 {
    if gain.is_finite() {
        gain.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// Maximum pattern rows allocated for visualization snapshots.
/// `retrovert-host`'s default of 64 rejects XM/IT/MPTM patterns (e.g. 128–1024 rows),
/// which aborts the entire `capture()` call and freezes scopes.
const PATTERN_ROW_BUDGET: u32 = 1_024;

fn visualization_config() -> VisualizationConfig {
    VisualizationConfig {
        pattern_row_budget: PATTERN_ROW_BUDGET,
        ..VisualizationConfig::default()
    }
}

fn init_backend_and_catalog(
    source: &PluginSource,
) -> Result<(PlayerBackend, Option<PluginCatalog>, usize, Option<String>), String> {
    let format = StreamFormat {
        sample_rate: SAMPLE_RATE,
        channels: u32::from(CHANNELS),
    };
    let viz_config = visualization_config();
    let open_local = |dirs: &[PathBuf], err: Option<String>| {
        let plugin_files = discover_plugin_files(dirs);
        let count = plugin_files.len();
        let backend = PlayerBackend::new(&plugin_files, viz_config, format, MAX_FRAMES);
        Ok((backend, None, count, err))
    };
    match source {
        PluginSource::Local(dirs) => open_local(dirs, None),
        PluginSource::Catalog {
            root,
            check_interval,
            auto_apply,
            fallback_to_local,
        } => {
            let Some(target) = CatalogConfig::native_target() else {
                return if *fallback_to_local {
                    open_local(
                        &[],
                        Some("unsupported store target; using local plugins".to_owned()),
                    )
                } else {
                    Err("unsupported store target".to_owned())
                };
            };
            let mut config = dev_catalog_config(root, target);
            config.check_interval = *check_interval;
            config.auto_apply = *auto_apply;
            match PluginCatalog::new(config) {
                Ok(catalog) => {
                    let backend = PlayerBackend::new(&[], viz_config, format, MAX_FRAMES);
                    Ok((backend, Some(catalog), 0, None))
                }
                Err(err) => {
                    let msg = format!("catalog init: {err}");
                    if *fallback_to_local {
                        open_local(&[], Some(msg))
                    } else {
                        Err(msg)
                    }
                }
            }
        }
    }
}

fn snapshot_catalog(catalog: &PluginCatalog) -> CatalogSnapshot {
    CatalogSnapshot {
        active_generation: catalog.active_generation().map(str::to_owned),
        pending_generation: catalog.pending_generation().map(str::to_owned),
        updater: catalog.updater_status(),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum CaptureTick<'a, S> {
    NotDue,
    Empty,
    Captured(&'a S),
}

struct VizCaptureState<S = VizSnapshot> {
    interval: Option<Duration>,
    enabled: bool,
    snapshot: Option<S>,
    alloc_attempted: bool,
    capture_failed: bool,
    last_capture: Instant,
}

impl<S> VizCaptureState<S> {
    fn new(interval: Option<Duration>) -> Self {
        Self {
            interval,
            enabled: interval.is_some(),
            snapshot: None,
            alloc_attempted: false,
            capture_failed: false,
            last_capture: Instant::now(),
        }
    }

    fn set_enabled(&mut self, enabled: bool) {
        let next = enabled && self.interval.is_some();
        if next && !self.enabled {
            self.capture_failed = false;
            if self.snapshot.is_none() {
                self.alloc_attempted = false;
            }
        }
        self.enabled = next;
    }

    fn reset(&mut self) {
        self.snapshot = None;
        self.alloc_attempted = false;
        self.capture_failed = false;
    }

    fn capture_if_due<C>(
        &mut self,
        ctx: &mut C,
        alloc: impl FnOnce(&C) -> Option<S>,
        capture: impl FnOnce(&mut C, &mut S) -> Result<(), BackendError>,
        warn: impl FnMut(String),
    ) -> CaptureTick<'_, S> {
        let Some(interval) = self.interval else {
            return CaptureTick::NotDue;
        };
        if self.last_capture.elapsed() < interval {
            return CaptureTick::NotDue;
        }
        self.last_capture = Instant::now();
        if !self.enabled {
            return CaptureTick::Empty;
        }
        if !self.alloc_attempted {
            self.alloc_attempted = true;
            self.snapshot = alloc(ctx);
        }
        let Some(snap) = self.snapshot.as_mut() else {
            return CaptureTick::Empty;
        };
        if record_capture_result(capture(ctx, snap), &mut self.capture_failed, warn) {
            CaptureTick::Captured(snap)
        } else {
            CaptureTick::Empty
        }
    }
}

#[allow(clippy::too_many_lines)]
fn worker_loop(
    config: &RuntimeConfig,
    audio_device_error: Option<String>,
    mut ring: Option<AudioRingProducer>,
    cmd_rx: &Receiver<WorkerCmd>,
    mut observer: impl RuntimeObserver,
) {
    let (mut backend, mut catalog, local_count, catalog_error) =
        match init_backend_and_catalog(&config.source) {
            Ok(init) => init,
            Err(err) => {
                observer.on_initialized(InitInfo {
                    store_enabled: false,
                    loaded_plugins: 0,
                    catalog_error: Some(err),
                    audio_device_error,
                });
                return;
            }
        };

    observer.on_initialized(InitInfo {
        store_enabled: catalog.is_some(),
        loaded_plugins: local_count,
        catalog_error,
        audio_device_error,
    });
    let initial_settings = snapshot_plugin_settings(&backend.settings());
    if !initial_settings.is_empty() {
        observer.on_plugin_settings_registered(&initial_settings);
    }

    let mut last_catalog_gen = catalog
        .as_ref()
        .and_then(PluginCatalog::active_generation)
        .map(str::to_owned);
    let mut active_track: Option<(u64, PathBuf, u16)> = None;
    let mut viz = VizCaptureState::new(config.capture_interval);
    let mut draining_finish = false;
    let mut pacer = Pacer::new();
    let mut last_catalog_sync = Instant::now()
        .checked_sub(config.catalog_poll_interval)
        .unwrap_or_else(Instant::now);
    let mut volume = sanitize_gain(config.initial_volume);

    loop {
        let mut pending_seek: Option<i64> = None;
        let mut next_cmd = cmd_rx.try_recv().ok();
        if next_cmd.is_none() && !draining_finish && backend.status() != PlaybackStatus::Playing {
            let waited = if catalog.is_some() {
                match cmd_rx.recv_timeout(config.catalog_poll_interval) {
                    Ok(cmd) => Some(cmd),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => Some(WorkerCmd::Quit),
                }
            } else {
                Some(cmd_rx.recv().unwrap_or(WorkerCmd::Quit))
            };
            next_cmd = waited;
        }
        while let Some(cmd) = next_cmd {
            if !matches!(cmd, WorkerCmd::SeekMs(_))
                && let Some(ms) = pending_seek.take()
            {
                apply_seek(
                    ms,
                    &mut backend,
                    &mut ring,
                    &mut draining_finish,
                    &mut pacer,
                    &mut observer,
                );
            }
            match cmd {
                WorkerCmd::Open {
                    req_id,
                    path,
                    subsong,
                } => {
                    active_track = open_track(
                        &mut backend,
                        catalog.as_mut(),
                        &mut last_catalog_gen,
                        &mut observer,
                        &mut ring,
                        &mut pacer,
                        &mut draining_finish,
                        &mut viz,
                        req_id,
                        path,
                        subsong,
                    );
                }
                WorkerCmd::TogglePause => {
                    if let Some(playing) = backend.toggle_pause() {
                        if playing {
                            pacer.reset();
                        } else {
                            clear_ring(&mut ring);
                        }
                        observer.on_pause_changed(playing);
                    }
                }
                WorkerCmd::Stop => {
                    draining_finish = false;
                    active_track = None;
                    backend.close();
                    viz.reset();
                    clear_ring(&mut ring);
                    observer.on_stopped();
                }
                WorkerCmd::SeekMs(ms) => {
                    pending_seek = Some(ms);
                }
                WorkerCmd::SetVolume(gain) => {
                    volume = sanitize_gain(gain);
                }
                WorkerCmd::CheckUpdates => {
                    if let Some(cat) = catalog.as_ref() {
                        cat.check_now();
                        observer.on_catalog_updated(&snapshot_catalog(cat));
                    }
                }
                WorkerCmd::RequestStatus => {
                    observer.on_status_requested(&RuntimeStatus {
                        playback: backend.status(),
                        plugin_name: backend.plugin_name().to_owned(),
                        media_extension: backend.media_extension().to_owned(),
                        position_ms: backend.position_ms(),
                        catalog: catalog.as_ref().map(snapshot_catalog),
                        history: catalog
                            .as_ref()
                            .map_or_else(Vec::new, |cat| cat.history().to_vec()),
                    });
                }
                WorkerCmd::SetCaptureEnabled(enabled) => {
                    viz.set_enabled(enabled);
                }
                WorkerCmd::SetPluginSettings { reg_id, values } => {
                    if apply_plugin_settings(&mut backend, &reg_id, values)
                        == RVSettingsUpdate::RequireRestart
                        && let Some((req_id, path, subsong)) = active_track.take()
                    {
                        let was_paused = backend.status() == PlaybackStatus::Paused;
                        let resume_ms = backend.position_ms();
                        active_track = open_track(
                            &mut backend,
                            catalog.as_mut(),
                            &mut last_catalog_gen,
                            &mut observer,
                            &mut ring,
                            &mut pacer,
                            &mut draining_finish,
                            &mut viz,
                            req_id,
                            path,
                            subsong,
                        );
                        if active_track.is_some() {
                            if let Some(ms) = resume_ms
                                && ms > 0
                            {
                                apply_seek(
                                    ms,
                                    &mut backend,
                                    &mut ring,
                                    &mut draining_finish,
                                    &mut pacer,
                                    &mut observer,
                                );
                            }
                            if was_paused {
                                let _ = backend.toggle_pause();
                                observer.on_pause_changed(false);
                            }
                        }
                    }
                }
                WorkerCmd::Quit => {
                    backend.close();
                    clear_ring(&mut ring);
                    return;
                }
            }
            next_cmd = match cmd_rx.try_recv() {
                Ok(cmd) => Some(cmd),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => Some(WorkerCmd::Quit),
            };
        }

        if let Some(ms) = pending_seek {
            apply_seek(
                ms,
                &mut backend,
                &mut ring,
                &mut draining_finish,
                &mut pacer,
                &mut observer,
            );
        }

        if let Some(cat) = catalog.as_mut() {
            cat.tick(&mut backend);
            sync_plugin_settings_if_gen_changed(
                &backend,
                Some(cat),
                &mut last_catalog_gen,
                &mut observer,
            );
            if last_catalog_sync.elapsed() >= config.catalog_poll_interval {
                last_catalog_sync = Instant::now();
                observer.on_catalog_updated(&snapshot_catalog(cat));
            }
        }

        if draining_finish {
            let drained = ring.as_ref().is_none_or(AudioRingProducer::is_empty);
            if drained {
                draining_finish = false;
                observer.on_finished();
            }
        } else if backend.status() == PlaybackStatus::Playing {
            let silent_budget = if ring.is_none() {
                pacer.earn().min(MAX_FRAMES)
            } else {
                0
            };
            match top_up_backend(
                &mut backend,
                ring.as_mut(),
                config.buffer_samples,
                silent_budget,
                volume,
            ) {
                Ok(rendered_frames) => {
                    if ring.is_none() && rendered_frames > 0 {
                        pacer.spend(rendered_frames);
                    }
                }
                Err(err) => {
                    clear_ring(&mut ring);
                    active_track = None;
                    backend.close();
                    viz.reset();
                    observer.on_decode_error(&err);
                }
            }

            if backend.status() == PlaybackStatus::Finished {
                active_track = None;
                backend.close();
                viz.reset();
                let has_buffered = ring.as_ref().is_some_and(|p| !p.is_empty());
                if has_buffered {
                    draining_finish = true;
                } else {
                    observer.on_finished();
                }
            } else {
                match viz.capture_if_due(
                    &mut backend,
                    |b| allocate_viz_snapshot(b.visualization_layout()),
                    PlaybackBackend::capture,
                    |msg| log::warn!("{msg}"),
                ) {
                    CaptureTick::NotDue => {}
                    CaptureTick::Empty => observer.on_capture(backend.position_ms(), None),
                    CaptureTick::Captured(snap) => {
                        observer.on_capture(backend.position_ms(), Some(snap));
                    }
                }
            }
        }

        if draining_finish || backend.status() == PlaybackStatus::Playing {
            thread::sleep(WORKER_SLEEP);
        }
    }
}

fn clear_ring(ring: &mut Option<AudioRingProducer>) {
    if let Some(producer) = ring.as_mut() {
        producer.clear();
    }
}

fn format_error_chain(err: &dyn std::error::Error) -> String {
    let mut out = err.to_string();
    let mut source = err.source();
    while let Some(cause) = source {
        out.push_str(": ");
        out.push_str(&cause.to_string());
        source = cause.source();
    }
    out
}

fn record_capture_result(
    result: Result<(), BackendError>,
    capture_failed: &mut bool,
    mut on_error: impl FnMut(String),
) -> bool {
    match result {
        Ok(()) => {
            *capture_failed = false;
            true
        }
        Err(err) => {
            if !*capture_failed {
                on_error(format_error_chain(&err));
                *capture_failed = true;
            }
            false
        }
    }
}

fn apply_seek(
    ms: i64,
    backend: &mut PlayerBackend,
    ring: &mut Option<AudioRingProducer>,
    draining_finish: &mut bool,
    pacer: &mut Pacer,
    observer: &mut impl RuntimeObserver,
) {
    let reached = backend.seek(ms);
    if reached.is_some() {
        *draining_finish = false;
        clear_ring(ring);
        pacer.reset();
    }
    observer.on_seeked(ms, reached, backend.plugin_name());
}

fn allocate_viz_snapshot(layout: Option<&Arc<VizLayout>>) -> Option<VizSnapshot> {
    layout.and_then(|layout| match layout.new_snapshot() {
        Ok(snapshot) => Some(snapshot),
        Err(err) => {
            log::warn!("visualization snapshot allocation failed: {err}");
            None
        }
    })
}

fn snapshot_plugin_settings(settings: &SettingsHandle) -> Vec<PluginSettingsModule> {
    settings
        .reg_ids()
        .into_iter()
        .filter_map(|reg_id| {
            let schemas = settings.schemas(&reg_id);
            (!schemas.is_empty()).then_some(PluginSettingsModule { reg_id, schemas })
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn open_track(
    backend: &mut PlayerBackend,
    mut catalog: Option<&mut PluginCatalog>,
    last_catalog_gen: &mut Option<String>,
    observer: &mut impl RuntimeObserver,
    ring: &mut Option<AudioRingProducer>,
    pacer: &mut Pacer,
    draining_finish: &mut bool,
    viz: &mut VizCaptureState,
    req_id: u64,
    path: PathBuf,
    subsong: u16,
) -> Option<(u64, PathBuf, u16)> {
    *draining_finish = false;
    clear_ring(ring);
    pacer.reset();
    let mounted = mount_track(backend, catalog.as_deref_mut(), observer, req_id, &path, subsong);
    sync_plugin_settings_if_gen_changed(backend, catalog.as_deref(), last_catalog_gen, observer);
    viz.reset();
    mounted.then_some((req_id, path, subsong))
}

fn sync_plugin_settings_if_gen_changed(
    backend: &PlayerBackend,
    catalog: Option<&PluginCatalog>,
    last_catalog_gen: &mut Option<String>,
    observer: &mut impl RuntimeObserver,
) {
    let current = catalog.and_then(PluginCatalog::active_generation);
    if current == last_catalog_gen.as_deref() {
        return;
    }
    *last_catalog_gen = current.map(str::to_owned);
    let modules = snapshot_plugin_settings(&backend.settings());
    // Publish even empty snapshots so the UI can prune removed playback plugins.
    observer.on_plugin_settings_registered(&modules);
}

fn apply_plugin_settings(
    backend: &mut PlayerBackend,
    reg_id: &str,
    values: Vec<PluginSettingWrite>,
) -> RVSettingsUpdate {
    let handle = backend.settings();
    let mut changed = false;
    for write in values {
        match handle.set_value(
            RegistrationId::new(reg_id),
            Extension::new(&write.ext),
            SettingId::new(&write.id),
            write.value,
        ) {
            Ok(SettingsUpdate::Default) => {}
            Ok(SettingsUpdate::RequireRestart) => changed = true,
            Err(err) => {
                log::warn!("runtime: failed to set plugin setting {reg_id}.{}: {err}", write.id);
            }
        }
    }
    if changed {
        backend.notify_settings_updated()
    } else {
        RVSettingsUpdate::Default
    }
}

fn mount_track(
    backend: &mut PlayerBackend,
    catalog: Option<&mut PluginCatalog>,
    observer: &mut impl RuntimeObserver,
    req_id: u64,
    path: &Path,
    subsong: u16,
) -> bool {
    let (mount_result, active_generation) = if let Some(cat) = catalog {
        let res = cat.mount(backend, path, subsong);
        observer.on_catalog_updated(&snapshot_catalog(cat));
        (res, cat.active_generation().map(str::to_owned))
    } else {
        (backend.mount(path, subsong), None)
    };

    if let Err(err) = mount_result {
        observer.on_mount_error(req_id, path, &err);
        return false;
    }

    let metadata = backend.probe_metadata(path).ok().flatten();
    let plugin_name = backend.plugin_name().to_owned();
    let media_extension = backend.media_extension().to_owned();
    let layout = backend.visualization_layout().cloned();

    observer.on_mounted(MountedTrack {
        req_id,
        path: path.to_path_buf(),
        subsong,
        plugin_name,
        media_extension,
        metadata,
        layout,
        active_generation,
    });
    true
}

/// Renders enough frames from `backend` to keep `ring` filled up to
/// `target_buffer_samples` (or renders `silent_frames` when running headless).
/// Returns the number of frames rendered.
pub(crate) fn top_up_backend(
    backend: &mut impl PlaybackBackend,
    ring: Option<&mut AudioRingProducer>,
    target_buffer_samples: usize,
    silent_frames: u32,
    volume: f32,
) -> Result<u32, BackendError> {
    let want_frames = match ring.as_deref() {
        Some(producer) => {
            let buffered = producer.buffered_samples();
            if buffered >= target_buffer_samples {
                0
            } else {
                let missing_frames = (target_buffer_samples - buffered) / usize::from(CHANNELS);
                u32::try_from(missing_frames)
                    .unwrap_or(MAX_FRAMES)
                    .min(producer.free_frames())
                    .min(MAX_FRAMES)
            }
        }
        None => silent_frames.min(MAX_FRAMES),
    };
    if want_frames == 0 {
        return Ok(0);
    }

    let samples = backend.render(want_frames)?;
    if samples.is_empty() {
        return Ok(0);
    }
    let rendered_frames = u32::try_from(samples.len() / usize::from(CHANNELS)).unwrap_or(u32::MAX);
    if let Some(producer) = ring {
        producer.push_samples(samples, volume);
    }
    Ok(rendered_frames)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeBackend {
        render_calls: usize,
        rendered_frames: u64,
        buf: Vec<f32>,
    }

    impl FakeBackend {
        fn new() -> Self {
            Self {
                render_calls: 0,
                rendered_frames: 0,
                buf: Vec::new(),
            }
        }
    }

    impl PlaybackBackend for FakeBackend {
        fn is_live(&self) -> bool {
            true
        }
        fn mount(&mut self, _path: &Path, _subsong: u16) -> Result<(), BackendError> {
            Ok(())
        }
        fn close(&mut self) {}
        fn toggle_pause(&mut self) -> Option<bool> {
            None
        }
        fn probe_metadata(&self, _path: &Path) -> Result<Option<TrackMetadata>, BackendError> {
            Ok(None)
        }
        fn can_handle_extension(&self, _extension: &str) -> bool {
            false
        }
        fn render(&mut self, frames: u32) -> Result<&[f32], BackendError> {
            self.render_calls += 1;
            self.rendered_frames += u64::from(frames);
            self.buf
                .resize(frames as usize * usize::from(CHANNELS), 0.25);
            Ok(&self.buf)
        }
        fn seek(&mut self, _position_ms: i64) -> Option<i64> {
            None
        }
        fn position_ms(&self) -> Option<i64> {
            None
        }
        fn visualization_layout(&self) -> Option<&Arc<VizLayout>> {
            None
        }
        fn capture(&mut self, _snapshot: &mut VizSnapshot) -> Result<(), BackendError> {
            Ok(())
        }
        fn status(&self) -> PlaybackStatus {
            PlaybackStatus::Playing
        }
        fn plugin_name(&self) -> &'static str {
            "fake"
        }
        fn media_extension(&self) -> &'static str {
            "mod"
        }
    }

    #[test]
    fn silent_top_up_never_stalls_and_buffered_top_up_fills_ring() {
        let mut backend = FakeBackend::new();
        for _ in 0..50 {
            let rendered = top_up_backend(&mut backend, None, 1024, 96, 1.0).unwrap();
            assert_eq!(rendered, 96);
        }
        assert_eq!(backend.render_calls, 50);
        assert_eq!(backend.rendered_frames, 50 * 96);

        let (mut tx, mut rx) = audio_ring(2048);
        let mut buffered_backend = FakeBackend::new();
        let rendered = top_up_backend(&mut buffered_backend, Some(&mut tx), 512, 0, 0.5).unwrap();
        assert_eq!(rendered, 256);
        assert_eq!(tx.buffered_samples(), 512);

        tx.clear();
        assert_eq!(tx.buffered_samples(), 0);
        // Immediately after clear(), before fill_output() drains stale samples,
        // top_up_backend must decode fresh audio into the remaining headroom.
        let refilled = top_up_backend(&mut buffered_backend, Some(&mut tx), 512, 0, 1.0).unwrap();
        assert_eq!(refilled, 256);
        assert_eq!(tx.buffered_samples(), 512);

        let mut out = [0.0; 16];
        rx.fill_output(&mut out);
        assert_eq!(out, [0.25; 16]);
    }

    #[test]
    fn sanitize_gain_clamps_and_rejects_nan() {
        assert!((sanitize_gain(0.5) - 0.5).abs() < f32::EPSILON);
        assert!(sanitize_gain(-1.0).abs() < f32::EPSILON);
        assert!((sanitize_gain(2.0) - 1.0).abs() < f32::EPSILON);
        assert!(sanitize_gain(f32::NAN).abs() < f32::EPSILON);
        assert!(sanitize_gain(f32::INFINITY).abs() < f32::EPSILON);
    }

    #[test]
    fn runtime_worker_handles_lifecycle_commands_and_clean_drop() {
        #[derive(Debug, PartialEq, Eq)]
        enum Ev {
            Init { store: bool },
            MountErr(u64),
            Stopped,
            Status(PlaybackStatus),
        }

        struct RecordingObserver(Sender<Ev>);
        impl RuntimeObserver for RecordingObserver {
            fn on_initialized(&mut self, info: InitInfo) {
                let _ = self.0.send(Ev::Init {
                    store: info.store_enabled,
                });
            }
            fn on_mount_error(&mut self, req_id: u64, _path: &Path, _err: &BackendError) {
                let _ = self.0.send(Ev::MountErr(req_id));
            }
            fn on_stopped(&mut self) {
                let _ = self.0.send(Ev::Stopped);
            }
            fn on_status_requested(&mut self, status: &RuntimeStatus) {
                let _ = self.0.send(Ev::Status(status.playback));
            }
        }

        let (tx, rx) = mpsc::channel();
        let config = RuntimeConfig::new(PluginSource::Local(Vec::new()), false);
        let runtime = AudioRuntime::start(config, RecordingObserver(tx)).unwrap();

        let timeout = Duration::from_secs(5);
        assert_eq!(rx.recv_timeout(timeout).unwrap(), Ev::Init { store: false });

        runtime.open(42, PathBuf::from("/nonexistent/song.mod"), 0);
        assert_eq!(rx.recv_timeout(timeout).unwrap(), Ev::MountErr(42));

        runtime.stop();
        assert_eq!(rx.recv_timeout(timeout).unwrap(), Ev::Stopped);

        runtime.request_status();
        assert_eq!(
            rx.recv_timeout(timeout).unwrap(),
            Ev::Status(PlaybackStatus::Idle)
        );

        // Dropping while blocked in recv() must exit and join promptly.
        drop(runtime);
    }

    #[test]
    fn visualization_config_supports_extended_pattern_rows() {
        assert_eq!(visualization_config().pattern_row_budget, 1_024);
    }

    #[test]
    fn record_capture_result_warns_once_with_source_chain_and_resets() {
        let dim_err = || {
            Err(BackendError::Visualization(
                retrovert_host::visualization::VisualizationError::DimensionLimit {
                    dimension: "pattern row count",
                    actual: 128,
                    limit: 64,
                },
            ))
        };
        let mut failed = false;
        let mut warnings = Vec::new();

        assert!(!record_capture_result(dim_err(), &mut failed, |m| {
            warnings.push(m);
        }));
        assert!(!record_capture_result(dim_err(), &mut failed, |m| {
            warnings.push(m);
        }));
        assert_eq!(warnings.len(), 1);
        assert!(
            warnings[0].contains("pattern row count") && warnings[0].contains("128"),
            "expected underlying VisualizationError in warning: {}",
            warnings[0]
        );

        assert!(record_capture_result(Ok(()), &mut failed, |m| {
            warnings.push(m);
        }));
        assert!(!failed);

        assert!(!record_capture_result(dim_err(), &mut failed, |m| {
            warnings.push(m);
        }));
        assert_eq!(warnings.len(), 2);
    }

    #[test]
    fn viz_capture_state_gates_allocates_lazily_and_resets_failure() {
        fn run_alloc_none<'a>(
            s: &'a mut VizCaptureState<u32>,
            ctx: &mut u8,
            a: &mut usize,
        ) -> CaptureTick<'a, u32> {
            s.capture_if_due(
                ctx,
                |_| {
                    *a += 1;
                    None
                },
                |_, _| Ok(()),
                |_| {},
            )
        }

        let mut ctx = 0u8;
        let mut disabled_forever = VizCaptureState::<u32>::new(None);
        disabled_forever.set_enabled(true);
        assert!(!disabled_forever.enabled);
        assert_eq!(
            disabled_forever.capture_if_due(&mut ctx, |_| Some(1), |_, _| Ok(()), |_| {}),
            CaptureTick::NotDue
        );

        let mut state = VizCaptureState::<u32>::new(Some(Duration::ZERO));
        let (mut allocs, mut captures, mut warnings) = (0usize, 0usize, Vec::new());
        let fail_err = || {
            Err(BackendError::Visualization(
                retrovert_host::visualization::VisualizationError::DimensionLimit {
                    dimension: "rows",
                    actual: 128,
                    limit: 64,
                },
            ))
        };

        // Disabled: no alloc, tick emits Empty so position updates still flow.
        state.set_enabled(false);
        state.reset();
        let alloc_must_not_run = |_: &u8| panic!("must not allocate while disabled");
        assert_eq!(
            state.capture_if_due(&mut ctx, alloc_must_not_run, |_, _| Ok(()), |_| {}),
            CaptureTick::Empty
        );

        // Failed alloc is not retried every frame while staying enabled, but retries on off/on.
        state.set_enabled(true);
        assert_eq!(
            run_alloc_none(&mut state, &mut ctx, &mut allocs),
            CaptureTick::Empty
        );
        assert_eq!(
            run_alloc_none(&mut state, &mut ctx, &mut allocs),
            CaptureTick::Empty
        );
        assert_eq!(allocs, 1);

        state.set_enabled(false);
        state.set_enabled(true);
        assert_eq!(
            state.capture_if_due(
                &mut ctx,
                |_| {
                    allocs += 1;
                    Some(42)
                },
                |_, snap| {
                    captures += 1;
                    *snap += 1;
                    Ok(())
                },
                |m| warnings.push(m),
            ),
            CaptureTick::Captured(&43)
        );
        assert_eq!((allocs, captures), (2, 1));

        // Capture error warns once; disable/re-enable resets capture_failed without reallocating.
        for _ in 0..2 {
            assert_eq!(
                state.capture_if_due(
                    &mut ctx,
                    |_| Some(0),
                    |_, _| fail_err(),
                    |m| warnings.push(m)
                ),
                CaptureTick::Empty
            );
        }
        assert_eq!(warnings.len(), 1);
        state.set_enabled(false);
        state.set_enabled(true);
        assert_eq!(
            state.capture_if_due(
                &mut ctx,
                |_| Some(0),
                |_, _| fail_err(),
                |m| warnings.push(m)
            ),
            CaptureTick::Empty
        );
        assert_eq!((allocs, warnings.len()), (2, 2));

        state.reset();
        assert!(state.snapshot.is_none() && !state.alloc_attempted && !state.capture_failed);
    }

    #[test]
    fn plugin_settings_bridge_snapshots_applies_and_publishes_empty_on_gen_change() {
        use retrovert_host::service::Setting;
        struct RecordingObserver(Vec<Vec<PluginSettingsModule>>);
        impl RuntimeObserver for RecordingObserver {
            fn on_plugin_settings_registered(&mut self, modules: &[PluginSettingsModule]) {
                self.0.push(modules.to_vec());
            }
        }

        let mut backend = PlayerBackend::new(
            &[],
            VisualizationConfig::default(),
            StreamFormat {
                sample_rate: SAMPLE_RATE,
                channels: u32::from(CHANNELS),
            },
            MAX_FRAMES,
        );
        let handle = backend.settings();
        assert_eq!(
            handle.register(
                "libopenmpt",
                vec![
                    SettingSchema {
                        id: "StereoSeparation".to_owned(),
                        name: "Stereo Separation".to_owned(),
                        desc: String::new(),
                        setting: Setting::Int {
                            value: 100,
                            start_range: 0,
                            end_range: 200,
                        },
                    },
                    SettingSchema {
                        id: "AmigaModResampling".to_owned(),
                        name: "Amiga Resampling".to_owned(),
                        desc: String::new(),
                        setting: Setting::Bool { value: false },
                    },
                ],
            ),
            Ok(())
        );

        let snap = snapshot_plugin_settings(&handle);
        assert_eq!(snap.len(), 1);
        assert_eq!(snap[0].reg_id, "libopenmpt");
        assert_eq!(snap[0].schemas.len(), 2);

        let writes = vec![
            PluginSettingWrite {
                ext: String::new(),
                id: "StereoSeparation".to_owned(),
                value: Value::Int(160),
            },
            PluginSettingWrite {
                ext: String::new(),
                id: "AmigaModResampling".to_owned(),
                value: Value::Bool(true),
            },
        ];
        assert_eq!(
            apply_plugin_settings(&mut backend, "libopenmpt", writes),
            RVSettingsUpdate::Default
        );
        assert_eq!(
            handle.value(
                RegistrationId::new("libopenmpt"),
                Extension::global(),
                SettingId::new("StereoSeparation"),
            ),
            Ok(Value::Int(160))
        );
        assert_eq!(
            handle.value(
                RegistrationId::new("libopenmpt"),
                Extension::global(),
                SettingId::new("AmigaModResampling"),
            ),
            Ok(Value::Bool(true))
        );

        // No-op when generation matches; publishes even when empty when generation changes.
        let mut obs = RecordingObserver(Vec::new());
        let mut last_gen = None;
        sync_plugin_settings_if_gen_changed(&backend, None, &mut last_gen, &mut obs);
        assert_eq!(obs.0.len(), 0);

        let empty_backend = PlayerBackend::new(
            &[],
            VisualizationConfig::default(),
            StreamFormat {
                sample_rate: SAMPLE_RATE,
                channels: u32::from(CHANNELS),
            },
            MAX_FRAMES,
        );
        let mut prev_gen = Some("old".to_owned());
        sync_plugin_settings_if_gen_changed(&empty_backend, None, &mut prev_gen, &mut obs);
        assert_eq!(obs.0, vec![Vec::<PluginSettingsModule>::new()]);
        assert!(prev_gen.is_none());
    }
}
