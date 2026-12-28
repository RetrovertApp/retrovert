use std::path::{Path, PathBuf};

use flowi::{Image, ImageHandle};

use crate::model::CoverArtKey;

/// Preloaded cover-art textures for the UI.
pub struct CoverAssets {
    sid_silicon: ImageHandle,
    amiga_copper: ImageHandle,
    wireframe_ridge: ImageHandle,
    magnetic_tape: ImageHandle,
}

impl CoverAssets {
    /// Loads cover-art PNG assets from disk, falling back to empty handles if absent.
    #[must_use]
    pub fn load() -> Self {
        let Some(dir) = locate_assets_dir() else {
            return Self::empty();
        };

        let load_file = |name: &str| dir.join(name).to_str().map_or(ImageHandle(0), Image::load);

        Self {
            sid_silicon: load_file("cover_sid_silicon.png"),
            amiga_copper: load_file("cover_amiga_copper.png"),
            wireframe_ridge: load_file("cover_wireframe_ridge.png"),
            magnetic_tape: load_file("cover_magnetic_tape.png"),
        }
    }

    /// Returns the loaded image handle for `key`.
    #[must_use]
    pub fn get(&self, key: CoverArtKey) -> ImageHandle {
        match key {
            CoverArtKey::SidSilicon => self.sid_silicon,
            CoverArtKey::AmigaCopper => self.amiga_copper,
            CoverArtKey::WireframeRidge => self.wireframe_ridge,
            CoverArtKey::MagneticTape => self.magnetic_tape,
        }
    }

    fn empty() -> Self {
        Self {
            sid_silicon: ImageHandle(0),
            amiga_copper: ImageHandle(0),
            wireframe_ridge: ImageHandle(0),
            magnetic_tape: ImageHandle(0),
        }
    }
}

fn locate_assets_dir() -> Option<PathBuf> {
    let manifest_assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
    if manifest_assets.is_dir() {
        return Some(manifest_assets);
    }
    let cwd_assets = PathBuf::from("crates/ui/assets");
    if cwd_assets.is_dir() {
        return Some(cwd_assets);
    }
    None
}
