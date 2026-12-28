//! Canonical update-channel configuration and local plugin discovery.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use retrovert_plugin_catalog::{CatalogConfig, ChannelConfig, active_payload_dir};

/// Embedded TUF root anchor for the Retrovert `dev` plugin channel.
pub const DEV_ROOT: &[u8] = include_bytes!("../../../channels/dev/root.json");

/// Base URL serving signed TUF metadata for the `dev` plugin channel.
pub const DEV_METADATA: &str =
    "https://github.com/RetrovertApp/playback_plugins/releases/download/dev/channel-metadata/";

/// Base URL template serving versioned plugin artifacts for the `dev` channel.
pub const DEV_ARTIFACTS: &str =
    "https://github.com/RetrovertApp/playback_plugins/releases/download/dev/v{version}/";

/// Returns the canonical [`ChannelConfig`] for the `dev` plugin channel.
#[must_use]
pub fn dev_channel_config() -> ChannelConfig {
    ChannelConfig {
        metadata_base_url: DEV_METADATA.to_owned(),
        artifact_base_url: DEV_ARTIFACTS.to_owned(),
    }
}

/// Resolves the default per-user catalog root (`~/.retrovert-player`).
#[must_use]
pub fn default_catalog_root() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(|home| PathBuf::from(home).join(".retrovert-player"))
}

/// Builds a [`CatalogConfig`] pointing at the canonical `dev` channel beneath `root`.
#[must_use]
pub fn dev_catalog_config(root: impl Into<PathBuf>, target: impl Into<String>) -> CatalogConfig {
    CatalogConfig::beneath(root, dev_channel_config(), DEV_ROOT.to_vec(), target)
}

/// Discovers decoder plugin libraries from explicit directories, environment
/// overrides, system install paths, and any active catalog payload directory.
#[must_use]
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

    if let Some(cat_root) = default_catalog_root() {
        append_catalog_payload_dirs(&cat_root, &mut dirs);
    }

    collect_plugin_libraries(&dirs)
}

fn collect_plugin_libraries(dirs: &[PathBuf]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut seen_names = HashSet::new();
    for dir in dirs {
        if dir.is_file() {
            if let Some(name) = dir.file_name().map(std::ffi::OsStr::to_os_string)
                && seen_names.insert(name)
            {
                found.push(dir.clone());
            }
            continue;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let is_lib = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| matches!(e, "so" | "dylib" | "dll"));
            if is_lib
                && path.is_file()
                && let Some(name) = path.file_name().map(std::ffi::OsStr::to_os_string)
                && seen_names.insert(name)
            {
                found.push(path);
            }
        }
    }
    found
}

fn append_catalog_payload_dirs(cat_root: &Path, dirs: &mut Vec<PathBuf>) {
    if let Some(active_dir) = active_payload_dir(cat_root) {
        dirs.push(active_dir);
        return;
    }
    let payloads = cat_root.join("payloads");
    if !payloads.is_dir() {
        return;
    }
    // Fallback when activation.json is absent: pick the newest committed payload tree.
    let newest = std::fs::read_dir(&payloads)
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
        .max_by_key(|(modified, _)| *modified);
    if let Some((_, path)) = newest {
        dirs.push(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn append_catalog_payload_dirs_prefers_recorded_active_generation() {
        let dir = tempfile::tempdir().unwrap();
        let payloads = dir.path().join("payloads");
        std::fs::create_dir_all(payloads.join("gen_old")).unwrap();
        std::fs::create_dir_all(payloads.join("gen_active")).unwrap();
        std::fs::create_dir_all(payloads.join(".staging-gen_wip")).unwrap();
        std::fs::write(
            dir.path().join("activation.json"),
            r#"{"schema":1,"active":"gen_active","previous":"gen_old"}"#,
        )
        .unwrap();

        let mut dirs = Vec::new();
        append_catalog_payload_dirs(dir.path(), &mut dirs);

        assert_eq!(dirs, vec![payloads.join("gen_active")]);
    }

    #[test]
    fn dev_root_is_embedded_valid_json() {
        let text = std::str::from_utf8(DEV_ROOT).unwrap();
        assert!(text.contains("\"signed\""));
    }
}
