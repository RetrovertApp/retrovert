use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use retrovert_host::service::{MetadataValue, TrackMetadata};
use retrovert_host::session::StreamFormat;
use retrovert_host::visualization::{VisualizationConfig, VizLayout, VizSnapshot};
use retrovert_library::Entry;
use retrovert_player::{PlaybackBackend, PlaybackStatus, PlayerBackend};
use retrovert_plugin_catalog::{CatalogConfig, ChannelConfig, Phase, PluginCatalog};
use retrovert_present::{ScopeTrace, VuMeter};

use crate::model::{CoverArtKey, TrackMeta};

const DEV_ROOT: &[u8] = include_bytes!("../../../channels/dev/root.json");
const DEV_METADATA: &str =
    "https://github.com/RetrovertApp/playback_plugins/releases/download/dev/channel-metadata/";
const DEV_ARTIFACTS: &str =
    "https://github.com/RetrovertApp/playback_plugins/releases/download/dev/v{version}/";

const SAMPLE_RATE: u32 = 48_000;
const CHANNELS: u16 = 2;
const MAX_FRAMES: u32 = 4_096;
const BUFFERED_SAMPLES: usize = (SAMPLE_RATE as usize / 1_000 * 60) * CHANNELS as usize;
const WORKER_SLEEP: Duration = Duration::from_millis(2);
const CAPTURE_INTERVAL: Duration = Duration::from_micros(16_667);
const CATALOG_POLL_INTERVAL: Duration = Duration::from_millis(250);
const CATALOG_CHECK_INTERVAL: Duration = Duration::from_secs(60 * 60);
const SCOPE_CAPACITY: usize = 256;
const VU_FALL_PER_FRAME: f32 = 0.06;

#[derive(Clone, Debug)]
pub enum PluginSource {
    /// Follow the signed TUF plugin store channel beneath `root`.
    Catalog { root: PathBuf },
    /// Load plugins directly from local directories (for dev overrides or offline/headless runs).
    Local(Vec<PathBuf>),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CatalogPhase {
    #[default]
    Idle,
    Checking,
    Applying,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CatalogStatus {
    pub store_enabled: bool,
    pub active_generation: Option<String>,
    pub pending_generation: Option<String>,
    pub phase: CatalogPhase,
    pub progress: f32,
    pub loaded_plugins: usize,
    pub last_error: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WorkerStatus {
    #[default]
    Idle,
    Playing,
    Paused,
    Finished,
    Error,
}

pub struct SharedAudioFrame {
    pub status: WorkerStatus,
    pub mount_req_id: u64,
    pub position_ms: i64,
    pub duration_ms: i64,
    pub subsong: u16,
    pub subsong_count: u16,
    pub order: u8,
    pub pattern: u8,
    pub row: u8,
    pub traces: Vec<ScopeTrace>,
    pub channel_names: Vec<String>,
    pub peaks: Vec<f32>,
    pub plugin_name: String,
    pub loaded_plugins: usize,
    pub catalog: CatalogStatus,
    pub audio_device_error: Option<String>,
    pub error: Option<String>,
    pub track_meta: Option<TrackMeta>,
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
    Quit,
}

pub struct AudioSession {
    cmd_tx: Sender<WorkerCmd>,
    shared: Arc<Mutex<SharedAudioFrame>>,
    _stream: Option<cpal::Stream>,
    worker: Option<JoinHandle<()>>,
}

impl AudioSession {
    pub fn start(source: PluginSource, enable_audio_output: bool) -> Self {
        let ring: Arc<Mutex<VecDeque<f32>>> = Arc::new(Mutex::new(VecDeque::new()));
        let shared = Arc::new(Mutex::new(SharedAudioFrame::default()));
        let (cmd_tx, cmd_rx) = mpsc::channel();

        let stream = if enable_audio_output {
            match start_cpal_output(&ring) {
                Ok(s) => Some(s),
                Err(err) => {
                    lock_unpoison(&shared).audio_device_error =
                        Some(format!("audio device: {err}"));
                    None
                }
            }
        } else {
            None
        };
        let has_audio_output = stream.is_some();

        let worker_ring = Arc::clone(&ring);
        let worker_shared = Arc::clone(&shared);
        let worker = match thread::Builder::new()
            .name("retrovert-audio".to_owned())
            .spawn(move || {
                worker_loop(
                    source,
                    has_audio_output,
                    &worker_ring,
                    &worker_shared,
                    &cmd_rx,
                );
            }) {
            Ok(handle) => Some(handle),
            Err(err) => {
                let mut s = lock_unpoison(&shared);
                s.status = WorkerStatus::Error;
                s.error = Some(format!("audio worker failed to start: {err}"));
                None
            }
        };

        Self {
            cmd_tx,
            shared,
            _stream: stream,
            worker,
        }
    }

    pub fn open(&self, req_id: u64, path: PathBuf, subsong: u16) {
        let _ = self.cmd_tx.send(WorkerCmd::Open {
            req_id,
            path,
            subsong,
        });
    }

    pub fn toggle_pause(&self) {
        let _ = self.cmd_tx.send(WorkerCmd::TogglePause);
    }

    pub fn stop(&self) {
        let _ = self.cmd_tx.send(WorkerCmd::Stop);
    }

    pub fn seek_ms(&self, ms: i64) {
        let _ = self.cmd_tx.send(WorkerCmd::SeekMs(ms));
    }

    pub fn set_volume(&self, gain: f32) {
        let _ = self.cmd_tx.send(WorkerCmd::SetVolume(gain.clamp(0.0, 1.0)));
    }

    pub fn check_plugin_updates(&self) {
        let _ = self.cmd_tx.send(WorkerCmd::CheckUpdates);
    }

    pub fn catalog_status(&self) -> CatalogStatus {
        lock_unpoison(&self.shared).catalog.clone()
    }

    pub fn shared(&self) -> MutexGuard<'_, SharedAudioFrame> {
        lock_unpoison(&self.shared)
    }
}

pub fn default_catalog_root() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(|home| PathBuf::from(home).join(".retrovert-player"))
}

impl Drop for AudioSession {
    fn drop(&mut self) {
        let _ = self.cmd_tx.send(WorkerCmd::Quit);
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

fn lock_unpoison<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    match m.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    }
}

fn start_cpal_output(ring: &Arc<Mutex<VecDeque<f32>>>) -> Result<cpal::Stream, String> {
    let host = cpal::default_host();
    let device = host
        .default_output_device()
        .ok_or_else(|| "no default output device".to_owned())?;
    let config = cpal::StreamConfig {
        channels: CHANNELS,
        sample_rate: cpal::SampleRate(SAMPLE_RATE),
        buffer_size: cpal::BufferSize::Default,
    };
    let ring = Arc::clone(ring);
    let stream = device
        .build_output_stream(
            &config,
            move |out: &mut [f32], _: &cpal::OutputCallbackInfo| {
                let mut q = lock_unpoison(&ring);
                for sample in out.iter_mut() {
                    *sample = q.pop_front().unwrap_or(0.0);
                }
            },
            |err| eprintln!("audio output error: {err}"),
            None,
        )
        .map_err(|e| e.to_string())?;
    stream.play().map_err(|e| e.to_string())?;
    Ok(stream)
}

struct ActiveDecode {
    snapshot: VizSnapshot,
    layout: Arc<VizLayout>,
    vu: VuMeter,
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

fn init_backend_and_catalog(
    source: PluginSource,
) -> (PlayerBackend, Option<PluginCatalog>, usize, Option<String>) {
    let format = StreamFormat {
        sample_rate: SAMPLE_RATE,
        channels: u32::from(CHANNELS),
    };
    match source {
        PluginSource::Local(dirs) => {
            let plugin_files = discover_plugin_files(&dirs);
            let count = plugin_files.len();
            let backend = PlayerBackend::new(
                &plugin_files,
                VisualizationConfig::default(),
                format,
                MAX_FRAMES,
            );
            (backend, None, count, None)
        }
        PluginSource::Catalog { root } => {
            let Some(target) = CatalogConfig::native_target() else {
                let plugin_files = discover_plugin_files(&[]);
                let count = plugin_files.len();
                let backend = PlayerBackend::new(
                    &plugin_files,
                    VisualizationConfig::default(),
                    format,
                    MAX_FRAMES,
                );
                return (
                    backend,
                    None,
                    count,
                    Some("unsupported store target; using local plugins".to_owned()),
                );
            };
            let mut config = CatalogConfig::beneath(
                root,
                ChannelConfig {
                    metadata_base_url: DEV_METADATA.to_owned(),
                    artifact_base_url: DEV_ARTIFACTS.to_owned(),
                },
                DEV_ROOT.to_vec(),
                target,
            );
            config.check_interval = CATALOG_CHECK_INTERVAL;
            config.auto_apply = true;
            match PluginCatalog::new(config) {
                Ok(catalog) => {
                    let backend =
                        PlayerBackend::new(&[], VisualizationConfig::default(), format, MAX_FRAMES);
                    (backend, Some(catalog), 0, None)
                }
                Err(err) => {
                    let plugin_files = discover_plugin_files(&[]);
                    let count = plugin_files.len();
                    let backend = PlayerBackend::new(
                        &plugin_files,
                        VisualizationConfig::default(),
                        format,
                        MAX_FRAMES,
                    );
                    (backend, None, count, Some(format!("catalog init: {err}")))
                }
            }
        }
    }
}

fn sync_catalog_status(catalog: &PluginCatalog, shared: &Arc<Mutex<SharedAudioFrame>>) {
    let updater = catalog.updater_status();
    let phase = match updater.phase {
        Phase::Checking => CatalogPhase::Checking,
        Phase::Applying => CatalogPhase::Applying,
        _ => CatalogPhase::Idle,
    };
    let mut s = lock_unpoison(shared);
    s.catalog.store_enabled = true;
    s.catalog.active_generation = catalog.active_generation().map(str::to_owned);
    s.catalog.pending_generation = catalog.pending_generation().map(str::to_owned);
    s.catalog.phase = phase;
    s.catalog.progress = updater.progress;
    s.catalog.last_error = updater.last_error;
}

fn worker_loop(
    source: PluginSource,
    has_audio_output: bool,
    ring: &Arc<Mutex<VecDeque<f32>>>,
    shared: &Arc<Mutex<SharedAudioFrame>>,
    cmd_rx: &Receiver<WorkerCmd>,
) {
    let (mut backend, mut catalog, local_count, init_err) = init_backend_and_catalog(source);

    {
        let mut s = lock_unpoison(shared);
        s.loaded_plugins = local_count;
        s.catalog.store_enabled = catalog.is_some();
        s.catalog.loaded_plugins = local_count;
        s.catalog.last_error = init_err;
    }

    let mut active: Option<ActiveDecode> = None;
    let mut draining_finish = false;
    let mut pacer = Pacer::new();
    let mut last_capture = Instant::now();
    let mut last_catalog_sync = Instant::now() - CATALOG_POLL_INTERVAL;
    let mut volume: f32 = 0.78;

    loop {
        let mut pending_seek: Option<i64> = None;
        loop {
            match cmd_rx.try_recv() {
                Ok(WorkerCmd::Open {
                    req_id,
                    path,
                    subsong,
                }) => {
                    pending_seek = None;
                    draining_finish = false;
                    lock_unpoison(ring).clear();
                    pacer.reset();
                    active = mount_track(
                        &mut backend,
                        catalog.as_mut(),
                        shared,
                        req_id,
                        &path,
                        subsong,
                    );
                }
                Ok(WorkerCmd::TogglePause) => {
                    if let Some(playing) = backend.toggle_pause() {
                        if !playing {
                            lock_unpoison(ring).clear();
                        } else {
                            pacer.reset();
                        }
                        lock_unpoison(shared).status = if playing {
                            WorkerStatus::Playing
                        } else {
                            WorkerStatus::Paused
                        };
                    }
                }
                Ok(WorkerCmd::Stop) => {
                    pending_seek = None;
                    draining_finish = false;
                    backend.close();
                    active = None;
                    lock_unpoison(ring).clear();
                    let mut s = lock_unpoison(shared);
                    s.status = WorkerStatus::Idle;
                    s.position_ms = 0;
                    s.order = 0;
                    s.pattern = 0;
                    s.row = 0;
                    s.error = None;
                    for t in &mut s.traces {
                        t.fill(&[]);
                    }
                    s.peaks.fill(0.0);
                }
                Ok(WorkerCmd::SeekMs(ms)) => {
                    pending_seek = Some(ms);
                }
                Ok(WorkerCmd::SetVolume(gain)) => {
                    volume = gain.clamp(0.0, 1.0);
                }
                Ok(WorkerCmd::CheckUpdates) => {
                    if let Some(cat) = catalog.as_ref() {
                        cat.check_now();
                        sync_catalog_status(cat, shared);
                    }
                }
                Ok(WorkerCmd::Quit) | Err(TryRecvError::Disconnected) => {
                    backend.close();
                    lock_unpoison(ring).clear();
                    return;
                }
                Err(TryRecvError::Empty) => break,
            }
        }

        if let Some(ms) = pending_seek {
            if let Some(reached) = backend.seek(ms) {
                draining_finish = false;
                lock_unpoison(ring).clear();
                pacer.reset();
                lock_unpoison(shared).position_ms = reached;
            }
        }

        if let Some(cat) = catalog.as_mut() {
            cat.tick(&mut backend);
            if last_catalog_sync.elapsed() >= CATALOG_POLL_INTERVAL {
                last_catalog_sync = Instant::now();
                sync_catalog_status(cat, shared);
            }
        }

        if draining_finish {
            if !has_audio_output || lock_unpoison(ring).is_empty() {
                draining_finish = false;
                lock_unpoison(shared).status = WorkerStatus::Finished;
            }
        } else if backend.status() == PlaybackStatus::Playing {
            let want_frames = if has_audio_output {
                let buffered = lock_unpoison(ring).len();
                if buffered < BUFFERED_SAMPLES {
                    let missing = (BUFFERED_SAMPLES - buffered) / usize::from(CHANNELS);
                    u32::try_from(missing).unwrap_or(MAX_FRAMES).min(MAX_FRAMES)
                } else {
                    0
                }
            } else {
                pacer.earn().min(MAX_FRAMES)
            };
            if want_frames > 0 {
                match backend.render(want_frames) {
                    Ok(samples) if !samples.is_empty() => {
                        let rendered_frames = (samples.len() / usize::from(CHANNELS)) as u32;
                        if has_audio_output {
                            let mut q = lock_unpoison(ring);
                            for &s in samples {
                                q.push_back(s * volume);
                            }
                        } else {
                            pacer.spend(rendered_frames);
                        }
                    }
                    Ok(_) => {}
                    Err(err) => {
                        lock_unpoison(ring).clear();
                        let mut s = lock_unpoison(shared);
                        s.status = WorkerStatus::Error;
                        s.error = Some(format!("decode error: {err}"));
                        backend.close();
                        active = None;
                    }
                }
            }

            if backend.status() == PlaybackStatus::Finished {
                backend.close();
                active = None;
                if has_audio_output && !lock_unpoison(ring).is_empty() {
                    draining_finish = true;
                } else {
                    lock_unpoison(shared).status = WorkerStatus::Finished;
                }
            } else if last_capture.elapsed() >= CAPTURE_INTERVAL {
                last_capture = Instant::now();
                if let Some(act) = active.as_mut() {
                    if backend.capture(&mut act.snapshot).is_ok() {
                        act.vu.tick_from(&act.snapshot);
                        let levels = act.vu.levels();
                        let mut s = lock_unpoison(shared);
                        s.position_ms = backend.position_ms().unwrap_or(s.position_ms);
                        if let Some(tp) = act.snapshot.position {
                            s.order = u8::try_from(tp.order).unwrap_or(u8::MAX);
                            s.pattern = u8::try_from(tp.pattern).unwrap_or(u8::MAX);
                            s.row = u8::try_from(tp.row).unwrap_or(u8::MAX);
                        }
                        let ch_count = act.layout.scope_channels.len();
                        for ch in 0..ch_count {
                            if let Some(trace) = s.traces.get_mut(ch) {
                                trace.fill_from(&act.snapshot, ch);
                            }
                            if let Some(peak) = s.peaks.get_mut(ch) {
                                *peak = levels.get(ch).copied().unwrap_or(0.0);
                            }
                        }
                    } else if let Some(pos) = backend.position_ms() {
                        lock_unpoison(shared).position_ms = pos;
                    }
                } else if let Some(pos) = backend.position_ms() {
                    lock_unpoison(shared).position_ms = pos;
                }
            }
        }

        thread::sleep(WORKER_SLEEP);
    }
}

fn mount_track(
    backend: &mut PlayerBackend,
    catalog: Option<&mut PluginCatalog>,
    shared: &Arc<Mutex<SharedAudioFrame>>,
    req_id: u64,
    path: &Path,
    subsong: u16,
) -> Option<ActiveDecode> {
    let mount_result = if let Some(cat) = catalog {
        let res = cat.mount(backend, path, subsong);
        sync_catalog_status(cat, shared);
        res
    } else {
        backend.mount(path, subsong)
    };
    if let Err(err) = mount_result {
        let mut s = lock_unpoison(shared);
        s.mount_req_id = req_id;
        s.status = WorkerStatus::Error;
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
            path.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string()),
        ));
        return None;
    }
    let metadata = backend.probe_metadata(path).ok().flatten();

    let plugin_name = backend.plugin_name().to_owned();
    let media_ext = backend.media_extension().to_owned();
    let layout = backend.visualization_layout().cloned();

    let (active, ch_names, ch_count) = if let Some(layout) = layout {
        let ch_names: Vec<String> = layout
            .scope_channels
            .iter()
            .map(|c| padded_str(&c.name).to_owned())
            .collect();
        let ch_count = ch_names.len();
        let active = layout.new_snapshot().ok().map(|snapshot| ActiveDecode {
            snapshot,
            layout,
            vu: VuMeter::new(ch_count.max(1), VU_FALL_PER_FRAME),
        });
        (active, ch_names, ch_count)
    } else {
        (None, Vec::new(), 0)
    };

    let meta = build_track_meta(path, &media_ext, &plugin_name, ch_count, metadata.as_ref());
    let duration_ms = (meta.duration_sec * 1000.0) as i64;
    let subsong_count = meta.subsong_count;

    {
        let mut s = lock_unpoison(shared);
        s.mount_req_id = req_id;
        s.status = WorkerStatus::Playing;
        s.position_ms = 0;
        s.duration_ms = duration_ms;
        s.subsong = subsong.saturating_add(1);
        s.subsong_count = subsong_count;
        s.order = 0;
        s.pattern = 0;
        s.row = 0;
        s.traces = (0..ch_count)
            .map(|_| ScopeTrace::new(SCOPE_CAPACITY))
            .collect();
        s.channel_names = ch_names;
        s.peaks = vec![0.0; ch_count];
        s.plugin_name = plugin_name;
        s.error = None;
        s.track_meta = Some(meta);
        s.track_rev = s.track_rev.wrapping_add(1);
    }

    active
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
        path.extension()
            .map(|e| e.to_string_lossy().to_ascii_uppercase())
            .unwrap_or_else(|| "MOD".to_owned())
    } else {
        media_ext.trim_start_matches('.').to_ascii_uppercase()
    };
    let entry = Entry::describe(0, parent, path, &ext_clean, metadata);

    let subsong_count = entry.subsongs.clamp(1, u32::from(u16::MAX)) as u16;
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
        year: entry.year.min(u32::from(u16::MAX)) as u16,
        sound_chip,
        format_ext,
        channels: scope_channels.clamp(1, 32) as u8,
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

pub fn discover_plugin_files(explicit_dirs: &[PathBuf]) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = explicit_dirs.to_vec();

    if let Some(env_dir) = std::env::var_os("RETROVERT_PLUGINS") {
        dirs.push(PathBuf::from(env_dir));
    }
    dirs.push(PathBuf::from("/usr/lib/retrovert/plugins"));

    // Standard sibling playback_plugins dev build dir (debug builds only so
    // release binaries never probe a compile-time build-machine path).
    #[cfg(debug_assertions)]
    {
        let dev_playback =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../playback_plugins/build/plugins");
        if dev_playback.is_dir() {
            dirs.push(dev_playback);
        }
    }

    // Catalog-extracted plugins under ~/.retrovert-player/payloads/<active-gen>
    if let Some(cat_root) = default_catalog_root() {
        append_catalog_payload_dirs(&cat_root, &mut dirs);
    }

    let mut found = Vec::new();
    let mut seen_names = std::collections::HashSet::new();
    for dir in dirs {
        if dir.is_file() {
            if let Some(name) = dir.file_name().map(std::ffi::OsStr::to_os_string) {
                if seen_names.insert(name) {
                    found.push(dir);
                }
            }
            continue;
        }
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                let is_lib = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| matches!(e, "so" | "dylib" | "dll"));
                if is_lib && path.is_file() {
                    if let Some(name) = path.file_name().map(std::ffi::OsStr::to_os_string) {
                        if seen_names.insert(name) {
                            found.push(path);
                        }
                    }
                }
            }
        }
    }
    found
}

fn append_catalog_payload_dirs(cat_root: &Path, dirs: &mut Vec<PathBuf>) {
    let payloads = cat_root.join("payloads");
    if !payloads.is_dir() {
        return;
    }
    if let Some(active_id) = read_active_generation_id(&cat_root.join("activation.json")) {
        let active_dir = payloads.join(&active_id);
        if active_dir.is_dir() {
            dirs.push(active_dir);
            return;
        }
    }
    // Fallback when activation.json is absent: pick the newest committed payload tree.
    let mut candidates: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(&payloads)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let name = entry.file_name();
            let name = name.to_str()?;
            if !path.is_dir() || name.starts_with(".staging-") {
                return None;
            }
            let modified = entry
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
            Some((modified, path))
        })
        .collect();
    candidates.sort_by_key(|a| std::cmp::Reverse(a.0));
    if let Some((_, newest)) = candidates.into_iter().next() {
        dirs.push(newest);
    }
}

fn read_active_generation_id(activation_json: &Path) -> Option<String> {
    let text = std::fs::read_to_string(activation_json).ok()?;
    let idx = text.find("\"active\"")?;
    let rest = &text[idx + "\"active\"".len()..];
    let colon = rest.find(':')?;
    let after_colon = rest[colon + 1..].trim_start();
    let quoted = after_colon.strip_prefix('"')?;
    let end = quoted.find('"')?;
    let id = &quoted[..end];
    if id.is_empty()
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return None;
    }
    Some(id.to_owned())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn append_catalog_payload_dirs_prefers_recorded_active_generation() {
        let base =
            std::env::temp_dir().join(format!("retrovert_ui_cat_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let payloads = base.join("payloads");
        std::fs::create_dir_all(payloads.join("gen_old")).unwrap();
        std::fs::create_dir_all(payloads.join("gen_active")).unwrap();
        std::fs::create_dir_all(payloads.join(".staging-gen_wip")).unwrap();
        std::fs::write(
            base.join("activation.json"),
            r#"{"schema":1,"active":"gen_active","previous":"gen_old"}"#,
        )
        .unwrap();

        let mut dirs = Vec::new();
        append_catalog_payload_dirs(&base, &mut dirs);
        let _ = std::fs::remove_dir_all(&base);

        assert_eq!(dirs, vec![payloads.join("gen_active")]);
    }

    #[test]
    fn read_active_generation_id_rejects_path_traversal() {
        let path =
            std::env::temp_dir().join(format!("retrovert_ui_act_bad_{}.json", std::process::id()));
        std::fs::write(&path, r#"{"schema":1,"active":"../escape"}"#).unwrap();
        let parsed = read_active_generation_id(&path);
        let _ = std::fs::remove_file(&path);
        assert_eq!(parsed, None);
    }
}
