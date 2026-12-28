use std::path::Path;

use flowi::{Font, FontId, OwnedMount, Vfs};

const DEFAULT_FONT_SIZE_PX: u16 = 14;

const SANS_SYSTEM_FONTS: &[&str] = &[
    "/usr/share/fonts/Adwaita/AdwaitaSans-Regular.ttf",
    "/usr/share/fonts/TTF/DejaVuSans.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
    "/usr/share/fonts/liberation/LiberationSans-Regular.ttf",
    "/usr/share/fonts/TTF/JetBrainsMono-Regular.ttf",
];

const MONO_SYSTEM_FONTS: &[&str] = &[
    "/usr/share/fonts/TTF/JetBrainsMono-Regular.ttf",
    "/usr/share/fonts/TTF/JetBrainsMonoNerdFont-Regular.ttf",
    "/usr/share/fonts/Adwaita/AdwaitaMono-Regular.ttf",
    "/usr/share/fonts/TTF/DejaVuSansMono.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
    "/usr/share/fonts/liberation/LiberationMono-Regular.ttf",
];

/// Loaded font handles and their backing VFS mounts.
pub struct UiFonts {
    /// Primary proportional UI font.
    pub ui: Option<FontId>,
    /// Monospace font used for technical readouts and labels.
    pub mono: Option<FontId>,
    _mounts: Vec<OwnedMount>,
}

fn load_ttf_font(path: &Path, size_px: u16) -> Option<(FontId, OwnedMount)> {
    let parent = path.parent()?.to_str()?;
    let mount_dir = if parent.is_empty() { "." } else { parent };
    let file_name = path.file_name()?.to_str()?;
    let mount = Vfs::mount(mount_dir).ok()?;
    let font_id = Font::load_mount(&mount, file_name, size_px);
    if font_id == FontId(0) {
        return None;
    }
    let _ = Font::ensure_loaded();
    if !Font::is_loaded(font_id) {
        return None;
    }
    Some((font_id, mount))
}

fn find_system_font(candidates: &[&str], size_px: u16) -> Option<(FontId, OwnedMount)> {
    candidates
        .iter()
        .map(Path::new)
        .filter(|path| path.is_file())
        .find_map(|path| load_ttf_font(path, size_px))
}

/// Discovers and loads startup UI and monospace fonts.
#[must_use]
pub fn load_startup_fonts(explicit: Option<&Path>) -> UiFonts {
    let mut mounts = Vec::new();

    let ui = explicit
        .and_then(|p| load_ttf_font(p, DEFAULT_FONT_SIZE_PX))
        .or_else(|| find_system_font(SANS_SYSTEM_FONTS, DEFAULT_FONT_SIZE_PX))
        .map(|(id, mount)| {
            mounts.push(mount);
            Font::set(id);
            id
        });

    let ui = ui.or_else(|| {
        let id = Font::load_default(DEFAULT_FONT_SIZE_PX);
        if id == FontId(0) {
            None
        } else {
            Font::set(id);
            Some(id)
        }
    });

    let mono = find_system_font(MONO_SYSTEM_FONTS, DEFAULT_FONT_SIZE_PX)
        .map(|(id, mount)| {
            mounts.push(mount);
            id
        })
        .or(ui);

    UiFonts {
        ui,
        mono,
        _mounts: mounts,
    }
}
