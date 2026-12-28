//! The desktop Retrovert player: the shared engine fed by the plugin catalog.
//!
//! One audio worker thread owns the [`PlayerBackend`] and its
//! [`PluginCatalog`], ticking the catalog every loop so the decoder set
//! follows the update channel: pulled, verified, and activated at the
//! mount/stop boundary without a restart. The main thread reads commands from
//! stdin and renders status; samples reach the device through cpal.
//!
//! ```text
//! retrovert [--root DIR] [--interval SECS] [--no-auto-apply] [FILES..]
//!
//! > play <path|index>   mount media (bare index picks from FILES)
//! > stop                drop the session
//! > seek <ms>           move the playhead, when the decoder can
//! > status              catalog, updater, and playback state
//! > check               ask the channel now
//! > quit
//! ```

use std::collections::VecDeque;
use std::io::BufRead;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use retrovert_host::session::StreamFormat;
use retrovert_host::visualization::VisualizationConfig;
use retrovert_player::{PlaybackBackend, PlaybackStatus, PlayerBackend};
use retrovert_plugin_catalog::{CatalogConfig, ChannelConfig, PluginCatalog};

/// The dev channel this binary is built to follow.
const DEV_ROOT: &[u8] = include_bytes!("dev-root.json");
const DEV_METADATA: &str =
    "https://github.com/RetrovertApp/playback_plugins/releases/download/dev/channel-metadata/";
const DEV_ARTIFACTS: &str =
    "https://github.com/RetrovertApp/playback_plugins/releases/download/dev/v{version}/";

const SAMPLE_RATE: u32 = 48_000;
const CHANNELS: u16 = 2;
const MAX_FRAMES: u32 = 4_096;
/// How much audio the worker keeps decoded ahead of the device.
const BUFFERED_SAMPLES: usize = (SAMPLE_RATE as usize / 5) * CHANNELS as usize;
/// The worker's pace between render top-ups.
const WORKER_SLEEP_MS: u64 = 2;
const WORKER_SLEEP: Duration = Duration::from_millis(WORKER_SLEEP_MS);
/// Frames decoded per worker tick when running silently without an output stream.
const SILENT_FRAMES: u32 = (SAMPLE_RATE / 1_000) * WORKER_SLEEP_MS as u32;

#[derive(Debug, PartialEq, Eq)]
enum Command {
    Play(PathBuf),
    Stop,
    Seek(i64),
    Status,
    Check,
    Quit,
}

struct Options {
    root: PathBuf,
    interval: Duration,
    auto_apply: bool,
    files: Vec<PathBuf>,
}

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let options = match parse_args() {
        Ok(options) => options,
        Err(message) => {
            eprintln!("{message}");
            std::process::exit(2);
        }
    };

    let Some(target) = CatalogConfig::native_target() else {
        eprintln!("this platform is not a published release target");
        std::process::exit(1);
    };
    println!(
        "following the dev channel for {target}; root {}",
        options.root.display()
    );

    // The device pulls from this ring; the worker keeps it topped up.
    let ring: Arc<Mutex<VecDeque<f32>>> = Arc::new(Mutex::new(VecDeque::new()));
    let stream = match start_output(&ring) {
        Ok(stream) => Some(stream),
        Err(message) => {
            eprintln!("no audio output ({message}); decoding continues silently");
            None
        }
    };

    let worker_ring = stream.as_ref().map(|_| Arc::clone(&ring));
    let files = options.files.clone();
    let (commands, worker_commands) = channel();
    let worker = std::thread::Builder::new()
        .name("audio-worker".to_string())
        .spawn(move || worker_main(&options, worker_ring.as_deref(), &worker_commands));
    let worker = match worker {
        Ok(worker) => worker,
        Err(e) => {
            eprintln!("could not start the audio worker: {e}");
            std::process::exit(1);
        }
    };

    repl(&commands, &files);
    let _ = commands.send(Command::Quit);
    let _ = worker.join();
}

fn parse_args() -> Result<Options, String> {
    let mut options = Options {
        root: default_root()?,
        interval: Duration::from_secs(30),
        auto_apply: true,
        files: Vec::new(),
    };
    let mut args = std::env::args().skip(1);
    while let Some(argument) = args.next() {
        match argument.as_str() {
            "--root" => {
                options.root = PathBuf::from(
                    args.next()
                        .ok_or_else(|| "--root needs a path".to_string())?,
                );
            }
            "--interval" => {
                let seconds = args
                    .next()
                    .and_then(|s| s.parse::<u64>().ok())
                    .ok_or_else(|| "--interval needs whole seconds".to_string())?;
                options.interval = Duration::from_secs(seconds);
            }
            "--no-auto-apply" => options.auto_apply = false,
            "--help" | "-h" => {
                return Err("usage: retrovert [--root DIR] [--interval SECS] \
                     [--no-auto-apply] [FILES..]"
                    .to_string());
            }
            _ => options.files.push(PathBuf::from(argument)),
        }
    }
    Ok(options)
}

fn default_root() -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .ok_or_else(|| "no HOME to place --root under".to_string())?;
    Ok(PathBuf::from(home).join(".retrovert-player"))
}

/// Open the default output device at the engine's fixed format.
fn start_output(ring: &Arc<Mutex<VecDeque<f32>>>) -> Result<cpal::Stream, String> {
    let host = cpal::default_host();
    let device = host
        .default_output_device()
        .ok_or_else(|| "no default output device".to_string())?;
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
                let mut ring = match ring.lock() {
                    Ok(ring) => ring,
                    Err(poisoned) => poisoned.into_inner(),
                };
                for sample in out.iter_mut() {
                    *sample = ring.pop_front().unwrap_or(0.0);
                }
            },
            |e| log::error!("audio output: {e}"),
            None,
        )
        .map_err(|e| e.to_string())?;
    stream.play().map_err(|e| e.to_string())?;
    Ok(stream)
}

/// The audio worker: owns the backend and the catalog, drains commands,
/// keeps the ring fed, and closes finished sessions so the catalog can
/// activate at the stop boundary.
fn worker_main(
    options: &Options,
    ring: Option<&Mutex<VecDeque<f32>>>,
    commands: &Receiver<Command>,
) {
    let mut backend = PlayerBackend::new(
        &[],
        VisualizationConfig::default(),
        StreamFormat {
            sample_rate: SAMPLE_RATE,
            channels: u32::from(CHANNELS),
        },
        MAX_FRAMES,
    );
    let mut config = CatalogConfig::beneath(
        &options.root,
        ChannelConfig {
            metadata_base_url: DEV_METADATA.to_string(),
            artifact_base_url: DEV_ARTIFACTS.to_string(),
        },
        DEV_ROOT.to_vec(),
        // Checked in main before the worker starts.
        CatalogConfig::native_target().unwrap_or("linux-x86_64"),
    );
    config.check_interval = options.interval;
    config.auto_apply = options.auto_apply;
    let mut catalog = match PluginCatalog::new(config) {
        Ok(catalog) => catalog,
        Err(e) => {
            eprintln!("the catalog could not be constructed: {e}");
            return;
        }
    };
    let mut announced: Option<String> = None;

    loop {
        match commands.try_recv() {
            Ok(Command::Play(path)) => {
                clear_ring(ring);
                match catalog.mount(&mut backend, &path, 0) {
                    Ok(()) => println!(
                        "playing {} via {} (generation {})",
                        path.display(),
                        backend.plugin_name(),
                        catalog.active_generation().unwrap_or("none")
                    ),
                    Err(e) => eprintln!("could not play {}: {e}", path.display()),
                }
            }
            Ok(Command::Stop) => {
                backend.close();
                clear_ring(ring);
            }
            Ok(Command::Seek(ms)) => match backend.seek(ms) {
                Some(reached) => {
                    // The queued audio belongs to where the song was.
                    clear_ring(ring);
                    println!("seeked to {reached} ms");
                }
                None => eprintln!("{} cannot seek this song", backend.plugin_name()),
            },
            Ok(Command::Status) => print_status(&backend, &catalog),
            Ok(Command::Check) => catalog.check_now(),
            Ok(Command::Quit) => return,
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => return,
        }

        // A finished song leaves the boundary open for activation.
        if backend.status() == PlaybackStatus::Finished {
            println!("finished");
            backend.close();
        }

        catalog.tick(&mut backend);
        if catalog.active_generation() != announced.as_deref() {
            announced = catalog.active_generation().map(str::to_string);
            println!(
                "catalog: active generation is now {}",
                announced.as_deref().unwrap_or("none")
            );
        }

        top_up(&mut backend, ring);
        std::thread::sleep(WORKER_SLEEP);
    }
}

fn clear_ring(ring: Option<&Mutex<VecDeque<f32>>>) {
    if let Some(ring) = ring {
        ring.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }
}

fn top_up(backend: &mut impl PlaybackBackend, ring: Option<&Mutex<VecDeque<f32>>>) {
    let frames = match ring {
        Some(ring) => {
            let buffered = ring
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .len();
            if buffered >= BUFFERED_SAMPLES {
                return;
            }
            let missing_frames = (BUFFERED_SAMPLES - buffered) / CHANNELS as usize;
            u32::try_from(missing_frames)
                .unwrap_or(MAX_FRAMES)
                .min(MAX_FRAMES)
        }
        None => SILENT_FRAMES,
    };
    match backend.render(frames) {
        Ok(samples) if !samples.is_empty() => {
            if let Some(ring) = ring {
                ring.lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .extend(samples.iter().copied());
            }
        }
        Ok(_) => {}
        Err(e) => {
            eprintln!("render failed: {e}");
            backend.close();
        }
    }
}

fn print_status(backend: &PlayerBackend, catalog: &PluginCatalog) {
    let updater = catalog.updater_status();
    println!(
        "playback: {:?} plugin '{}' media '{}' at {} ms",
        backend.status(),
        backend.plugin_name(),
        backend.media_extension(),
        backend.position_ms().unwrap_or(0),
    );
    println!(
        "catalog: active {} pending {}",
        catalog.active_generation().unwrap_or("none"),
        catalog.pending_generation().unwrap_or("none"),
    );
    println!(
        "updater: {:?} progress {:.0}% available {}",
        updater.phase,
        f64::from(updater.progress) * 100.0,
        updater
            .available
            .map(|plan| plan.generation_id)
            .unwrap_or_else(|| "none".to_string()),
    );
    if let Some(check) = updater.last_check {
        println!("last check: {check:?}");
    }
    if let Some(error) = updater.last_error {
        println!("last error: {error}");
    }
    for event in catalog.history().iter().rev().take(5) {
        println!(
            "history: {:?} {} {}",
            event.what,
            event.generation,
            event.detail.as_deref().unwrap_or("")
        );
    }
}

/// Read commands until stdin closes or the user quits.
fn repl(commands: &Sender<Command>, files: &[PathBuf]) {
    let stdin = std::io::stdin();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        match parse_command(&line, files) {
            Ok(Some(Command::Quit)) => break,
            Ok(Some(command)) => {
                if commands.send(command).is_err() {
                    break;
                }
            }
            Ok(None) => {}
            Err(message) => eprintln!("{message}"),
        }
    }
}

fn parse_command(line: &str, files: &[PathBuf]) -> Result<Option<Command>, String> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let (verb, rest) = trimmed
        .split_once(char::is_whitespace)
        .map_or((trimmed, ""), |(v, r)| (v, r.trim_start()));
    match verb {
        "play" if !rest.is_empty() => Ok(Some(Command::Play(resolve_file(files, rest)))),
        "play" => Err("play needs a path or index".to_string()),
        "stop" => Ok(Some(Command::Stop)),
        "seek" => rest
            .parse::<i64>()
            .map(|ms| Some(Command::Seek(ms)))
            .map_err(|_| "seek takes whole milliseconds".to_string()),
        "status" => Ok(Some(Command::Status)),
        "check" => Ok(Some(Command::Check)),
        "quit" | "exit" => Ok(Some(Command::Quit)),
        other => Err(format!("unknown command: {other}")),
    }
}

/// A bare index picks from the files given on the command line.
fn resolve_file(files: &[PathBuf], what: &str) -> PathBuf {
    if let Ok(index) = what.parse::<usize>() {
        if let Some(file) = files.get(index) {
            return file.clone();
        }
    }
    PathBuf::from(what)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    use retrovert_host::service::TrackMetadata;
    use retrovert_host::visualization::{VizLayout, VizSnapshot};
    use retrovert_player::BackendError;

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
        fn plugin_name(&self) -> &str {
            "fake"
        }
        fn media_extension(&self) -> &str {
            "mod"
        }
    }

    #[test]
    fn parse_command_preserves_spaces_in_play_paths() {
        let files = [PathBuf::from("/music/first song.mod")];
        assert_eq!(
            parse_command("play /music/My Favorite Song.mod", &files),
            Ok(Some(Command::Play(PathBuf::from(
                "/music/My Favorite Song.mod"
            ))))
        );
        assert_eq!(
            parse_command("  play   0  ", &files),
            Ok(Some(Command::Play(PathBuf::from("/music/first song.mod"))))
        );
        assert!(parse_command("play", &files).is_err());
        assert_eq!(
            parse_command("seek 1500", &files),
            Ok(Some(Command::Seek(1500)))
        );
        assert_eq!(parse_command("stop", &files), Ok(Some(Command::Stop)));
        assert_eq!(parse_command("quit", &files), Ok(Some(Command::Quit)));
        assert_eq!(parse_command("   ", &files), Ok(None));
    }

    #[test]
    fn silent_top_up_never_stalls_and_clear_ring_drains_buffered_audio() {
        let mut backend = FakeBackend::new();
        for _ in 0..250 {
            top_up(&mut backend, None);
        }
        assert_eq!(backend.render_calls, 250);
        assert_eq!(backend.rendered_frames, 250 * u64::from(SILENT_FRAMES));

        let ring = Mutex::new(VecDeque::new());
        let mut buffered_backend = FakeBackend::new();
        top_up(&mut buffered_backend, Some(&ring));
        assert!(!ring
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty());
        clear_ring(Some(&ring));
        assert!(ring
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty());
    }
}
