//! The desktop Retrovert player: the shared audio/catalog runtime driven by a
//! stdin command loop.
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

use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::time::Duration;

use retrovert_player::BackendError;
use retrovert_plugin_catalog::CatalogConfig;
use retrovert_runtime::{
    default_catalog_root, AudioRuntime, CatalogSnapshot, InitInfo, MountedTrack, PluginSource,
    RuntimeConfig, RuntimeObserver, RuntimeStatus, CHANNELS, SAMPLE_RATE,
};

/// How much audio the desktop CLI keeps decoded ahead of the device (200 ms).
const DESKTOP_BUFFER_SAMPLES: usize = (SAMPLE_RATE as usize / 5) * CHANNELS as usize;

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

struct DesktopObserver {
    announced: Option<String>,
}

impl RuntimeObserver for DesktopObserver {
    fn on_initialized(&mut self, info: InitInfo) {
        if let Some(err) = info.audio_device_error {
            eprintln!("no audio output ({err}); decoding continues silently");
        }
        if let Some(err) = info.catalog_error {
            eprintln!("the catalog could not be constructed: {err}");
        }
    }

    fn on_mounted(&mut self, track: MountedTrack) {
        println!(
            "playing {} via {} (generation {})",
            track.path.display(),
            track.plugin_name,
            track.active_generation.as_deref().unwrap_or("none")
        );
    }

    fn on_mount_error(&mut self, _req_id: u64, path: &Path, err: &BackendError) {
        eprintln!("could not play {}: {err}", path.display());
    }

    fn on_seeked(&mut self, _requested_ms: i64, reached_ms: Option<i64>, plugin_name: &str) {
        match reached_ms {
            Some(reached) => println!("seeked to {reached} ms"),
            None => eprintln!("{plugin_name} cannot seek this song"),
        }
    }

    fn on_finished(&mut self) {
        println!("finished");
    }

    fn on_decode_error(&mut self, err: &BackendError) {
        eprintln!("render failed: {err}");
    }

    fn on_catalog_updated(&mut self, snapshot: &CatalogSnapshot) {
        if snapshot.active_generation != self.announced {
            self.announced.clone_from(&snapshot.active_generation);
            println!(
                "catalog: active generation is now {}",
                self.announced.as_deref().unwrap_or("none")
            );
        }
    }

    fn on_status_requested(&mut self, status: &RuntimeStatus) {
        print_status(status);
    }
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

    let mut config = RuntimeConfig::new(
        PluginSource::Catalog {
            root: options.root,
            check_interval: options.interval,
            auto_apply: options.auto_apply,
            fallback_to_local: false,
        },
        true,
    );
    config.buffer_samples = DESKTOP_BUFFER_SAMPLES;

    let runtime = match AudioRuntime::start(config, DesktopObserver { announced: None }) {
        Ok(runtime) => runtime,
        Err(e) => {
            eprintln!("could not start the audio worker: {e}");
            std::process::exit(1);
        }
    };

    repl(&runtime, &options.files);
}

fn parse_args() -> Result<Options, String> {
    let mut options = Options {
        root: default_catalog_root().ok_or_else(|| "no HOME to place --root under".to_string())?,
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

fn print_status(status: &RuntimeStatus) {
    println!(
        "playback: {:?} plugin '{}' media '{}' at {} ms",
        status.playback,
        status.plugin_name,
        status.media_extension,
        status.position_ms.unwrap_or(0),
    );
    if let Some(catalog) = &status.catalog {
        println!(
            "catalog: active {} pending {}",
            catalog.active_generation.as_deref().unwrap_or("none"),
            catalog.pending_generation.as_deref().unwrap_or("none"),
        );
        let updater = &catalog.updater;
        println!(
            "updater: {:?} progress {:.0}% available {}",
            updater.phase,
            f64::from(updater.progress) * 100.0,
            updater
                .available
                .as_ref()
                .map_or("none", |plan| plan.generation_id.as_str()),
        );
        if let Some(check) = &updater.last_check {
            println!("last check: {check:?}");
        }
        if let Some(error) = &updater.last_error {
            println!("last error: {error}");
        }
        for event in status.history.iter().rev().take(5) {
            println!(
                "history: {:?} {} {}",
                event.what,
                event.generation,
                event.detail.as_deref().unwrap_or("")
            );
        }
    }
}

/// Read commands until stdin closes or the user quits.
fn repl(runtime: &AudioRuntime, files: &[PathBuf]) {
    let stdin = std::io::stdin();
    let mut req_id = 0_u64;
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if !runtime.is_running() {
            break;
        }
        match parse_command(&line, files) {
            Ok(Some(Command::Play(path))) => {
                req_id = req_id.wrapping_add(1);
                runtime.open(req_id, path, 0);
            }
            Ok(Some(Command::Stop)) => runtime.stop(),
            Ok(Some(Command::Seek(ms))) => runtime.seek_ms(ms),
            Ok(Some(Command::Status)) => runtime.request_status(),
            Ok(Some(Command::Check)) => runtime.check_plugin_updates(),
            Ok(Some(Command::Quit)) => break,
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
}
