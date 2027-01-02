//! Headless playback coordination for Retrovert decoder plugins.

mod extensions;

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use retrovert_host::ffi::playback::RVSettingsUpdate;
use retrovert_host::loader::{load_plugins, PluginError, PluginKind, PluginSet};
use retrovert_host::service::{
    LogCrate, MemorySettingsStore, ServiceHost, SettingsHandle, SettingsStore, StdFsIo,
    StoredValue, TrackMetadata,
};
use retrovert_host::session::{
    OwnedPlaybackRuntime, OwnedPreparedSession, OwnedSessionError, SessionError, StreamFormat,
};
use retrovert_host::visualization::{
    VisualizationConfig, VisualizationError, VizLayout, VizSnapshot,
};
use thiserror::Error;

const MEDIA_PROBE_BYTES: usize = 16_384;

/// Playback state observed by the host adapter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PlaybackStatus {
    /// No session is currently mounted.
    #[default]
    Idle,
    /// A session is being prepared.
    Loading,
    /// Audio is actively decoding and playing.
    Playing,
    /// Playback is paused.
    Paused,
    /// Playback stopped due to an error.
    Error,
    /// The mounted track reached its end.
    Finished,
}

/// Failures while selecting, opening, rendering, or capturing a session.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum BackendError {
    /// Failed to read media bytes from disk.
    #[error("could not read media")]
    Media(#[source] std::io::Error),
    /// No loaded playback plugin accepted the media file.
    #[error("no playback plugin accepted the media")]
    NoPlugin,
    /// The underlying decode session returned an error.
    #[error("decode session failed")]
    Session(#[source] SessionError),
    /// Visualization capture failed.
    #[error("visualization capture failed")]
    Visualization(#[source] VisualizationError),
    /// The owned playback runtime returned an error.
    #[error("decode runtime failed")]
    Runtime(#[source] OwnedSessionError),
}

impl From<SessionError> for BackendError {
    fn from(error: SessionError) -> Self {
        Self::Session(error)
    }
}

impl From<OwnedSessionError> for BackendError {
    fn from(error: OwnedSessionError) -> Self {
        match error {
            OwnedSessionError::Session(error) => Self::Session(error),
            OwnedSessionError::Visualization(error) => Self::Visualization(error),
            // Required because retrovert-host may add owned-session failures.
            error => Self::Runtime(error),
        }
    }
}

impl From<VisualizationError> for BackendError {
    fn from(error: VisualizationError) -> Self {
        Self::Visualization(error)
    }
}

/// Synchronous decode-session operations driven by a host-owned run loop.
pub trait PlaybackBackend {
    /// Reports whether a media session is mounted.
    fn is_live(&self) -> bool;
    /// Replaces the current session with the selected media and subsong.
    fn mount(&mut self, path: &Path, subsong: u16) -> Result<(), BackendError>;
    /// Drops the current session.
    fn close(&mut self);
    /// Toggles a live session and reports whether it is now playing.
    fn toggle_pause(&mut self) -> Option<bool>;
    /// Reads static metadata through the selected decoder.
    fn probe_metadata(&self, path: &Path) -> Result<Option<TrackMetadata>, BackendError>;
    /// Checks a normalized or dot-prefixed media extension.
    fn can_handle_extension(&self, extension: &str) -> bool;
    /// Decodes at most `frames` and lends the produced interleaved samples.
    fn render(&mut self, frames: u32) -> Result<&[f32], BackendError>;
    /// Moves the playhead to `position_ms`, reporting where the decoder landed.
    ///
    /// `None` when nothing is mounted, when the decoder cannot seek, or when it
    /// refuses the request.
    fn seek(&mut self, position_ms: i64) -> Option<i64>;
    /// Reports how far into the mounted song the delivered output has reached.
    fn position_ms(&self) -> Option<i64>;
    /// Returns the layout required to allocate a caller-owned capture slot.
    fn visualization_layout(&self) -> Option<&Arc<VizLayout>>;
    /// Captures the current visualization into a compatible caller-owned slot.
    fn capture(&mut self, snapshot: &mut VizSnapshot) -> Result<(), BackendError>;
    /// Reports the current session status.
    fn status(&self) -> PlaybackStatus;
    /// Reports the selected decoder name, or an empty string when idle.
    fn plugin_name(&self) -> &str;
    /// Reports the mounted media extension, or an empty string when idle.
    fn media_extension(&self) -> &str;
}

/// The outcome of one decoder-set swap.
#[derive(Debug)]
pub struct SwapReport {
    /// How many playback plugins the replacement set holds.
    pub loaded: usize,
    /// The paths rejected while loading the replacement set.
    pub errors: Vec<PluginError>,
}

#[derive(Debug)]
struct Session {
    player: OwnedPreparedSession,
    plugin_name: String,
    media_extension: String,
    status: PlaybackStatus,
    output_frame: u64,
}

/// Process-local [`SettingsStore`] shared across `swap_plugins` rebuilds so
/// plugin setting overrides survive catalog updates.
#[derive(Clone, Default)]
struct SharedSettingsStore(Arc<MemorySettingsStore>);

impl SettingsStore for SharedSettingsStore {
    fn load(&self, reg_id: &str) -> Vec<StoredValue> {
        self.0.load(reg_id)
    }

    fn save(&self, reg_id: &str, values: &[StoredValue]) {
        self.0.save(reg_id, values);
    }
}

fn build_runtime(plugins: PluginSet, store: SharedSettingsStore) -> (OwnedPlaybackRuntime, SettingsHandle) {
    let host = ServiceHost::new(Box::new(StdFsIo), Arc::new(LogCrate), Box::new(store));
    let settings = host.settings();
    let runtime = OwnedPlaybackRuntime::new(plugins, host);
    (runtime, settings)
}

/// Decoder catalog and optional prepared session owned by one host thread.
pub struct PlayerBackend {
    runtime: OwnedPlaybackRuntime,
    settings_store: SharedSettingsStore,
    settings: SettingsHandle,
    extensions: std::collections::HashSet<String>,
    visualization: VisualizationConfig,
    target: StreamFormat,
    max_frames: u32,
    session: Option<Session>,
}

impl std::fmt::Debug for PlayerBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlayerBackend")
            .field("runtime", &self.runtime)
            .field("extensions", &self.extensions)
            .field("target", &self.target)
            .field("max_frames", &self.max_frames)
            .field("session", &self.session)
            .finish_non_exhaustive()
    }
}

impl PlayerBackend {
    /// Loads decoder plugins and fixes the render and visualization budgets.
    #[must_use]
    pub fn new(
        plugin_paths: &[PathBuf],
        visualization: VisualizationConfig,
        target: StreamFormat,
        max_frames: u32,
    ) -> Self {
        let report = load_plugins(plugin_paths);
        for error in &report.errors {
            log::error!("player: {error}");
        }
        let extensions = extensions::supported_extensions(&report.plugins);
        let settings_store = SharedSettingsStore::default();
        let (runtime, settings) = build_runtime(report.plugins, settings_store.clone());
        Self {
            runtime,
            settings_store,
            settings,
            extensions,
            visualization,
            target,
            max_frames,
            session: None,
        }
    }

    /// Returns a cloneable handle to the loaded plugins' settings registry.
    #[must_use]
    pub fn settings(&self) -> SettingsHandle {
        self.settings.clone()
    }

    /// Notifies the active decoder session that settings changed.
    ///
    /// Always invokes the active plugin's `settings_updated` callback when a
    /// session is mounted, because a plugin's display `name` is not guaranteed
    /// to equal its settings registration id. Returns [`RVSettingsUpdate::Default`]
    /// when idle.
    pub fn notify_settings_updated(&mut self) -> RVSettingsUpdate {
        let Some(session) = self.session.as_mut() else {
            return RVSettingsUpdate::Default;
        };
        session.player.settings_updated()
    }

    /// Replaces the decoder set and the extension index together.
    ///
    /// The current session and the old decoder set are fully dropped before
    /// anything from `plugin_paths` loads, so at most one set is ever
    /// resident. A rejected path rolls nothing back — the old set is already
    /// gone — so the caller judges the report and swaps back to the previous
    /// set's paths if it refuses the new one. Settings values registered on the
    /// old set are flushed and carried forward into the replacement set.
    pub fn swap_plugins(&mut self, plugin_paths: &[PathBuf]) -> SwapReport {
        self.session = None;
        self.settings.flush();
        self.extensions = std::collections::HashSet::new();
        self.runtime = OwnedPlaybackRuntime::new(PluginSet::default(), ServiceHost::default());
        let report = load_plugins(plugin_paths);
        let loaded = report.plugins.of_kind(PluginKind::Playback).count();
        self.extensions = extensions::supported_extensions(&report.plugins);
        let (runtime, settings) = build_runtime(report.plugins, self.settings_store.clone());
        self.runtime = runtime;
        self.settings = settings;
        SwapReport {
            loaded,
            errors: report.errors,
        }
    }

    fn select(
        &self,
        path: &Path,
    ) -> Result<retrovert_host::session::OwnedPlaybackPlugin, BackendError> {
        let mut file = File::open(path).map_err(BackendError::Media)?;
        let total_size = file.metadata().map_err(BackendError::Media)?.len();
        let mut probe = [0_u8; MEDIA_PROBE_BYTES];
        let probe_size = read_probe(&mut file, &mut probe).map_err(BackendError::Media)?;
        let path_text = path.to_string_lossy();
        self.runtime
            .select(&probe[..probe_size], &path_text, total_size)
            .ok_or(BackendError::NoPlugin)
    }
}

fn read_probe<R: Read>(reader: &mut R, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(filled)
}

fn media_extension_for(extensions: &std::collections::HashSet<String>, path: &Path) -> String {
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .map_or_default(str::to_ascii_lowercase);
    if !extension.is_empty() && extensions.contains(&extension) {
        return extension;
    }
    if let Some(prefix) = path
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.split_once('.'))
        .filter(|(head, tail)| !head.is_empty() && !tail.is_empty())
        .map(|(head, _)| head.to_ascii_lowercase())
    {
        if extensions.contains(&prefix) {
            return prefix;
        }
    }
    extension
}

impl PlaybackBackend for PlayerBackend {
    fn is_live(&self) -> bool {
        self.session.is_some()
    }

    fn mount(&mut self, path: &Path, subsong: u16) -> Result<(), BackendError> {
        self.session = None;
        let plugin = self.select(path)?;
        let plugin_name = plugin.name().to_owned();
        let media_extension = media_extension_for(&self.extensions, path);
        let mut player = plugin.open_prepared_with_target(
            &path.to_string_lossy(),
            u32::from(subsong),
            self.target,
            self.max_frames,
            Some(self.visualization),
        )?;
        // Plugins such as libopenmpt only read settings inside `settings_updated`,
        // not during `open`. Invoking it before the first `read` applies both
        // format overrides and module ctl parameters cleanly.
        let _ = player.settings_updated();
        player.set_scope_enabled(true);
        self.session = Some(Session {
            player,
            plugin_name,
            media_extension,
            status: PlaybackStatus::Playing,
            output_frame: 0,
        });
        Ok(())
    }

    fn close(&mut self) {
        self.session = None;
    }

    fn toggle_pause(&mut self) -> Option<bool> {
        let session = self.session.as_mut()?;
        session.status = match session.status {
            PlaybackStatus::Playing => PlaybackStatus::Paused,
            PlaybackStatus::Paused => PlaybackStatus::Playing,
            PlaybackStatus::Idle
            | PlaybackStatus::Loading
            | PlaybackStatus::Error
            | PlaybackStatus::Finished => return None,
        };
        Some(session.status == PlaybackStatus::Playing)
    }

    fn probe_metadata(&self, path: &Path) -> Result<Option<TrackMetadata>, BackendError> {
        self.select(path)?
            .metadata(&path.to_string_lossy())
            .map_err(BackendError::from)
    }

    fn can_handle_extension(&self, extension: &str) -> bool {
        self.extensions.contains(
            extension
                .trim_start_matches('.')
                .to_ascii_lowercase()
                .as_str(),
        )
    }

    fn render(&mut self, frames: u32) -> Result<&[f32], BackendError> {
        let Some(session) = self.session.as_mut() else {
            return Ok(&[]);
        };
        if session.status != PlaybackStatus::Playing || frames == 0 {
            return Ok(&[]);
        }
        let chunk = session.player.read(frames.min(self.max_frames))?;
        let produced = chunk.frames() as u64;
        let finished = chunk.finished;
        session.output_frame = session.output_frame.saturating_add(produced);
        if finished {
            session.status = PlaybackStatus::Finished;
            log::info!("player: music playback finished");
        }
        Ok(chunk.samples)
    }

    fn seek(&mut self, position_ms: i64) -> Option<i64> {
        let rate = u64::from(self.target.sample_rate);
        let session = self.session.as_mut()?;
        let reached = session.player.seek(position_ms)?;
        // The frame counter is what the visualization is stamped with, so it
        // follows the playhead rather than counting decodes.
        session.output_frame = u64::try_from(reached).unwrap_or(0).saturating_mul(rate) / 1_000;
        if session.status == PlaybackStatus::Finished {
            session.status = PlaybackStatus::Playing;
        }
        Some(reached)
    }

    fn position_ms(&self) -> Option<i64> {
        let rate = u64::from(self.target.sample_rate);
        let session = self.session.as_ref()?;
        if rate == 0 {
            return Some(0);
        }
        i64::try_from(session.output_frame.saturating_mul(1_000) / rate).ok()
    }

    fn visualization_layout(&self) -> Option<&Arc<VizLayout>> {
        self.session
            .as_ref()
            .and_then(|session| session.player.layout())
    }

    fn capture(&mut self, snapshot: &mut VizSnapshot) -> Result<(), BackendError> {
        let Some(session) = self.session.as_mut() else {
            return Ok(());
        };
        session
            .player
            .capture_visualization(session.output_frame, snapshot)
            .map_err(BackendError::from)
    }

    fn status(&self) -> PlaybackStatus {
        self.session
            .as_ref()
            .map_or(PlaybackStatus::Idle, |session| session.status)
    }

    fn plugin_name(&self) -> &str {
        self.session
            .as_ref()
            .map_or("", |session| session.plugin_name.as_str())
    }

    fn media_extension(&self) -> &str {
        self.session
            .as_ref()
            .map_or("", |session| session.media_extension.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn environment() -> (PathBuf, PathBuf) {
        let Some(build_dir) = std::env::var_os("BUILD_DIR") else {
            panic!("BUILD_DIR must identify the CMake build tree");
        };
        let Some(project_root) = std::env::var_os("PROJECT_ROOT") else {
            panic!("PROJECT_ROOT must identify the Replay source tree");
        };
        (PathBuf::from(build_dir), PathBuf::from(project_root))
    }

    fn backend(plugin_path: PathBuf) -> PlayerBackend {
        PlayerBackend::new(
            &[plugin_path],
            VisualizationConfig::default(),
            StreamFormat {
                sample_rate: 48_000,
                channels: 2,
            },
            4_096,
        )
    }

    fn check_decoder(plugin: &str, media: &str, expected_name: &str, expected_extension: &str) {
        let (build_dir, project_root) = environment();
        let plugin_path = build_dir
            .join("plugins/music_player/playback_plugins")
            .join(plugin);
        let media_path = project_root.join(media);
        assert!(plugin_path.is_file(), "{}", plugin_path.display());
        assert!(media_path.is_file(), "{}", media_path.display());

        let mut backend = backend(plugin_path);
        let metadata = backend.probe_metadata(&media_path);
        assert!(metadata.is_ok(), "{metadata:?}");
        assert!(metadata.ok().flatten().is_some());
        assert!(backend.can_handle_extension(expected_extension));
        assert!(backend.can_handle_extension(&format!(".{expected_extension}")));
        assert!(backend.can_handle_extension(&expected_extension.to_ascii_uppercase()));
        assert!(!backend.can_handle_extension("not-a-media-extension"));
        let mounted = backend.mount(&media_path, 0);
        assert!(mounted.is_ok(), "{mounted:?}");
        let rendered = backend.render(2_048);
        assert!(rendered.is_ok(), "{rendered:?}");
        assert!(rendered.is_ok_and(|samples| !samples.is_empty()));
        // Position tracks the output delivered, and a decoder that seeks rebases it.
        // A decoder that refuses is reporting a real limitation, not a failure.
        assert_eq!(backend.position_ms(), Some(2_048 * 1_000 / 48_000));
        if let Some(reached) = backend.seek(5_000) {
            assert_eq!(backend.position_ms(), Some(reached));
            let rendered = backend.render(2_048);
            assert!(rendered.is_ok(), "{rendered:?}");
            assert!(rendered.is_ok_and(|samples| !samples.is_empty()));
        }
        assert_eq!(backend.plugin_name(), expected_name);
        assert_eq!(backend.media_extension(), expected_extension);
        let Some(layout) = backend.visualization_layout().cloned() else {
            panic!("{expected_name} did not publish a visualization layout");
        };
        let mut snapshot = layout
            .new_snapshot()
            .unwrap_or_else(|error| panic!("{error}"));
        let captured = backend.capture(&mut snapshot);
        assert!(captured.is_ok(), "{captured:?}");
    }

    fn synthetic_mod(title: &[u8; 16]) -> Vec<u8> {
        let mut module = vec![0_u8; 1_084 + 1_024 + 4];
        module[..16].copy_from_slice(title);
        module[42..44].copy_from_slice(&2_u16.to_be_bytes());
        module[45] = 64;
        module[48..50].copy_from_slice(&1_u16.to_be_bytes());
        module[950] = 1;
        module[1_080..1_084].copy_from_slice(b"M.K.");
        module[1_084..1_088].copy_from_slice(&[1, 172, 16, 0]);
        module[2_108..].copy_from_slice(&[0, 127, 0, 129]);
        module
    }

    #[test]
    #[ignore = "requires the CMake-built OpenMPT playback plugin"]
    fn openmpt_decoder_drives_a_prepared_session() {
        let (build_dir, _) = environment();
        let media_path = build_dir.join("test_data/generated_player_engine.mod");
        let module = synthetic_mod(b"Replay PT oracle");
        let created = std::fs::create_dir_all(media_path.parent().unwrap_or(Path::new(".")));
        assert!(created.is_ok(), "{created:?}");
        let written = std::fs::write(&media_path, module);
        assert!(written.is_ok(), "{written:?}");
        let plugin_path =
            build_dir.join("plugins/music_player/playback_plugins/openmpt_playback.so");
        let mut backend = backend(plugin_path);
        let mounted = backend.mount(&media_path, 0);
        assert!(mounted.is_ok(), "{mounted:?}");
        assert!(backend
            .render(2_048)
            .is_ok_and(|samples| !samples.is_empty()));
    }

    #[test]
    #[ignore = "requires the CMake-built libvgm playback plugin"]
    fn libvgm_decoder_drives_a_prepared_session() {
        check_decoder(
            "libvgm_playback.so",
            "data/test_data/music/libvgm/earthworm_jim.vgm",
            "libvgm",
            "vgm",
        );
    }

    #[test]
    #[ignore = "requires the CMake-built sidplayfp playback plugin"]
    fn sidplayfp_decoder_drives_a_prepared_session() {
        check_decoder(
            "sidplayfp_playback.so",
            "data/test_data/music/sidplayfp/artefacts.sid",
            "sidplayfp",
            "sid",
        );
    }

    #[test]
    #[ignore = "requires the CMake-built TFMX playback plugin"]
    fn tfmx_decoder_drives_a_prepared_session() {
        check_decoder(
            "tfmx_playback.so",
            "data/test_data/music/tfmx/mdat.lovely_feelings",
            "tfmx",
            "mdat",
        );
    }

    #[test]
    fn read_probe_retries_eintr_and_loops_short_reads() {
        struct ChunkedReader<'a> {
            steps: &'a [std::io::Result<&'a [u8]>],
            index: usize,
        }

        impl Read for ChunkedReader<'_> {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                let Some(step) = self.steps.get(self.index) else {
                    return Ok(0);
                };
                self.index += 1;
                match step {
                    Ok(bytes) => {
                        let n = bytes.len().min(buf.len());
                        buf[..n].copy_from_slice(&bytes[..n]);
                        Ok(n)
                    }
                    Err(error) => Err(std::io::Error::new(error.kind(), "injected")),
                }
            }
        }

        let steps = [
            Err(std::io::Error::new(
                std::io::ErrorKind::Interrupted,
                "eintr",
            )),
            Ok(&b"M."[..]),
            Err(std::io::Error::new(
                std::io::ErrorKind::Interrupted,
                "eintr",
            )),
            Ok(&b"K.!"[..]),
            Ok(&b""[..]),
        ];
        let mut reader = ChunkedReader {
            steps: &steps,
            index: 0,
        };
        let mut probe = [0_u8; 8];
        let read = read_probe(&mut reader, &mut probe);
        assert!(read.is_ok(), "{read:?}");
        assert_eq!(read.ok(), Some(5));
        assert_eq!(&probe[..5], b"M.K.!");

        let err_steps = [Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "denied",
        ))];
        let mut failing = ChunkedReader {
            steps: &err_steps,
            index: 0,
        };
        let failed = read_probe(&mut failing, &mut probe);
        assert!(failed.is_err());
    }

    #[test]
    fn media_extension_for_handles_suffix_and_prefix_formats() {
        let extensions: std::collections::HashSet<String> = ["mod", "mdat", "sid"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        assert_eq!(
            media_extension_for(&extensions, Path::new("/music/song.MOD")),
            "mod"
        );
        assert_eq!(
            media_extension_for(&extensions, Path::new("/music/MDAT.lovely_feelings")),
            "mdat"
        );
        assert_eq!(
            media_extension_for(&extensions, Path::new("/music/mdat.a.b")),
            "mdat"
        );
        assert_eq!(
            media_extension_for(&extensions, Path::new("/music/unknown.bin")),
            "bin"
        );
        assert_eq!(
            media_extension_for(&extensions, Path::new("/music/.hidden")),
            ""
        );
    }

    #[test]
    fn shared_settings_store_persists_values_across_swap_plugins() {
        use retrovert_host::service::{
            Extension, RegistrationId, Setting, SettingId, SettingSchema, SettingsUpdate, Value,
        };

        let mut backend = PlayerBackend::new(
            &[],
            VisualizationConfig::default(),
            StreamFormat {
                sample_rate: 48_000,
                channels: 2,
            },
            4_096,
        );
        let schema = SettingSchema {
            id: "StereoSeparation".to_owned(),
            name: "Stereo Separation".to_owned(),
            desc: "Width".to_owned(),
            setting: Setting::Int {
                value: 100,
                start_range: 0,
                end_range: 200,
            },
        };
        assert_eq!(
            backend.settings().register("libopenmpt", vec![schema.clone()]),
            Ok(())
        );
        assert_eq!(
            backend.settings().set_value(
                RegistrationId::new("libopenmpt"),
                Extension::global(),
                SettingId::new("StereoSeparation"),
                Value::Int(140),
            ),
            Ok(SettingsUpdate::RequireRestart)
        );

        let _ = backend.swap_plugins(&[]);
        assert_eq!(backend.settings().register("libopenmpt", vec![schema]), Ok(()));
        assert_eq!(
            backend.settings().value(
                RegistrationId::new("libopenmpt"),
                Extension::global(),
                SettingId::new("StereoSeparation"),
            ),
            Ok(Value::Int(140))
        );
    }

    #[test]
    #[ignore = "requires OPENMPT_PLUGIN pointing to a built openmpt_playback.so"]
    fn openmpt_registers_expected_settings_and_accepts_updates() {
        use retrovert_host::service::{Extension, RegistrationId, SettingId, Value};

        let Some(plugin_path) = std::env::var_os("OPENMPT_PLUGIN").map(PathBuf::from) else {
            panic!("OPENMPT_PLUGIN must point to a built openmpt_playback.so");
        };
        assert!(plugin_path.is_file(), "{}", plugin_path.display());

        let media_path = std::env::temp_dir().join("retrovert_openmpt_settings_test.mod");
        let module = synthetic_mod(b"Retrovert test  ");
        assert!(std::fs::write(&media_path, module).is_ok());

        let mut backend = backend(plugin_path);
        let settings = backend.settings();
        assert_eq!(settings.reg_ids(), vec!["libopenmpt".to_owned()]);
        let schemas = settings.schemas("libopenmpt");
        let ids: Vec<&str> = schemas.iter().map(|s| s.id.as_str()).collect();
        for expected in [
            "SampleRate",
            "Channels",
            "MasterGain",
            "StereoSeparation",
            "VolumeRamping",
            "InterpolationFilter",
            "TempoFactor",
            "PitchFactor",
            "AmigaModResampling",
            "AmigaModResamplerFilter",
        ] {
            assert!(ids.contains(&expected), "missing setting {expected} in {ids:?}");
        }

        // Mount (exercises settings_updated with defaults before first read), render,
        // apply a live setting, render again, then verify format change requests restart.
        let mounted = backend.mount(&media_path, 0);
        assert!(mounted.is_ok(), "{mounted:?}");
        let rendered = backend.render(1_024);
        assert!(rendered.is_ok_and(|samples| !samples.is_empty()));

        assert!(settings
            .set_value(
                RegistrationId::new("libopenmpt"),
                Extension::global(),
                SettingId::new("StereoSeparation"),
                Value::Int(150),
            )
            .is_ok());
        assert_eq!(backend.notify_settings_updated(), RVSettingsUpdate::Default);
        let rendered = backend.render(1_024);
        assert!(rendered.is_ok_and(|samples| !samples.is_empty()));

        assert!(settings
            .set_value(
                RegistrationId::new("libopenmpt"),
                Extension::global(),
                SettingId::new("SampleRate"),
                Value::Int(44_100),
            )
            .is_ok());
        assert_eq!(
            backend.notify_settings_updated(),
            RVSettingsUpdate::RequireRestart
        );
        // Existing live stream must keep rendering without FormatChanged until restarted.
        let rendered = backend.render(1_024);
        assert!(rendered.is_ok_and(|samples| !samples.is_empty()));

        let _ = std::fs::remove_file(&media_path);
    }
}
