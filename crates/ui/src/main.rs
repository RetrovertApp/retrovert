//! Retrovert desktop UI binary entry point.

use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Instant;

use flowi::{AppSettings, Application, Renderer};
use retrovert_ui::app::RetrovertUi;
use retrovert_ui::assets::CoverAssets;
use retrovert_ui::font::load_startup_fonts;
use retrovert_ui::player_session::{default_catalog_root, AudioSession, PluginSource};
use retrovert_ui::screenshot::{write_png, FrameImage};

const DEFAULT_WIDTH: u32 = 1416;
const DEFAULT_HEIGHT: u32 = 850;
const DEFAULT_HEADLESS_FRAMES: u32 = 12;
const HEADLESS_DT: f32 = 1.0 / 60.0;

struct CliArgs {
    width: u32,
    height: u32,
    headless: bool,
    screenshot_path: Option<PathBuf>,
    frames: u32,
    renderer: Renderer,
    font_path: Option<PathBuf>,
    plugin_dirs: Vec<PathBuf>,
    catalog_root: Option<PathBuf>,
    offline: bool,
    settings: bool,
    settings_module: Option<String>,
    files: Vec<PathBuf>,
}

fn next_val(args: &mut impl Iterator<Item = OsString>, flag: &str) -> Result<OsString, String> {
    args.next()
        .ok_or_else(|| format!("missing value after {flag}"))
}

fn parse_u32(val: &OsStr, flag: &str) -> Result<u32, String> {
    let parsed = val
        .to_string_lossy()
        .parse::<u32>()
        .map_err(|_| format!("invalid integer for {flag}"))?;
    if parsed == 0 {
        return Err(format!("{flag} must be greater than zero"));
    }
    Ok(parsed)
}

fn parse_args() -> Result<CliArgs, String> {
    let mut width = DEFAULT_WIDTH;
    let mut height = DEFAULT_HEIGHT;
    let mut headless = false;
    let mut screenshot_path = None;
    let mut frames = DEFAULT_HEADLESS_FRAMES;
    let mut renderer: Option<Renderer> = None;
    let mut font_path = None;
    let mut plugin_dirs = Vec::new();
    let mut catalog_root = None;
    let mut offline = false;
    let mut settings = false;
    let mut settings_module = None;
    let mut files = Vec::new();

    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--width") => width = parse_u32(&next_val(&mut args, "--width")?, "--width")?,
            Some("--height") => height = parse_u32(&next_val(&mut args, "--height")?, "--height")?,
            Some("--headless") => headless = true,
            Some("--screenshot") => {
                screenshot_path = Some(PathBuf::from(next_val(&mut args, "--screenshot")?));
                headless = true;
            }
            Some("--frames") => frames = parse_u32(&next_val(&mut args, "--frames")?, "--frames")?,
            Some("--font") => font_path = Some(PathBuf::from(next_val(&mut args, "--font")?)),
            Some("--plugins" | "--plugin-dir") => {
                plugin_dirs.push(PathBuf::from(next_val(&mut args, "--plugins")?));
            }
            Some("--catalog-root") => {
                catalog_root = Some(PathBuf::from(next_val(&mut args, "--catalog-root")?));
            }
            Some("--offline") => offline = true,
            Some("--settings") => settings = true,
            Some("--settings-module") => {
                settings = true;
                settings_module = Some(
                    next_val(&mut args, "--settings-module")?
                        .to_string_lossy()
                        .into_owned(),
                );
            }
            Some("--renderer") => {
                let raw = next_val(&mut args, "--renderer")?;
                renderer = Some(match raw.to_string_lossy().as_ref() {
                    "gpu" => Renderer::Gpu,
                    "software" => Renderer::Software,
                    other => {
                        return Err(format!(
                            "unknown renderer `{other}` (expected gpu or software)"
                        ))
                    }
                });
            }
            Some(flag) if flag.starts_with("--") => {
                return Err(format!("unknown argument: {flag}"));
            }
            _ => files.push(PathBuf::from(arg)),
        }
    }

    let renderer = renderer.unwrap_or(if headless {
        Renderer::Software
    } else {
        Renderer::Gpu
    });

    Ok(CliArgs {
        width,
        height,
        headless,
        screenshot_path,
        frames,
        renderer,
        font_path,
        plugin_dirs,
        catalog_root,
        offline,
        settings,
        settings_module,
        files,
    })
}

fn run_headless(
    mut app: Application,
    mut ui: RetrovertUi,
    frames: u32,
    screenshot_path: Option<&Path>,
) -> Result<(), String> {
    app.set_test_dt(HEADLESS_DT);
    for _ in 0..frames {
        let keep_going = app.tick(&mut ui, |ui| {
            ui.tick_and_draw(HEADLESS_DT);
        });
        if !keep_going {
            break;
        }
    }
    let Some(path) = screenshot_path else {
        return Ok(());
    };
    let view = app
        .read_pixels()
        .ok_or_else(|| "renderer did not return readable pixels".to_owned())?;
    let image = FrameImage {
        width: view.width,
        height: view.height,
        channels: view.channels,
        pixels: &view.pixels,
    };
    write_png(path, &image)
}

fn main() {
    // flowi's log bridge forwards TRACE globally; clamp noisy HTTP/TLS crates.
    // flowi matches target prefixes, so "ureq" covers "ureq_proto" as well.
    flowi::set_target_level("rustls", log::LevelFilter::Warn);
    flowi::set_target_level("ureq", log::LevelFilter::Warn);

    let cli = match parse_args() {
        Ok(c) => c,
        Err(err) => {
            let _ = writeln!(std::io::stderr(), "{err}");
            std::process::exit(2);
        }
    };

    let settings = AppSettings::new(cli.width, cli.height)
        .with_title("Retrovert")
        .headless(cli.headless)
        .with_renderer(cli.renderer);
    let app = Application::with_settings(settings);
    let fonts = load_startup_fonts(cli.font_path.as_deref());
    let assets = CoverAssets::load();
    let use_local = cli.offline
        || cli.headless
        || !cli.plugin_dirs.is_empty()
        || std::env::var_os("RETROVERT_PLUGINS").is_some();
    let plugin_source = if use_local {
        PluginSource::Local(cli.plugin_dirs)
    } else if let Some(root) = cli.catalog_root.or_else(default_catalog_root) {
        PluginSource::Catalog { root }
    } else {
        PluginSource::Local(cli.plugin_dirs)
    };
    let audio = AudioSession::start(plugin_source, !cli.headless);
    let mut ui = RetrovertUi::new(fonts, assets, audio, cli.files);
    if cli.settings {
        ui.open_settings(cli.settings_module.as_deref());
    }

    if cli.headless {
        if let Err(err) = run_headless(app, ui, cli.frames, cli.screenshot_path.as_deref()) {
            let _ = writeln!(std::io::stderr(), "error: {err}");
            std::process::exit(1);
        }
    } else {
        let mut last = Instant::now();
        app.run(ui, move |ui: &mut RetrovertUi| {
            let now = Instant::now();
            let dt = now.duration_since(last).as_secs_f32().clamp(0.0, 0.1);
            last = now;
            ui.tick_and_draw(dt);
        });
    }
}
