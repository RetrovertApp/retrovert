//! Extracted payload trees: the loadable form of an installed generation.
//!
//! A generation as the updater publishes it holds the release set's archives,
//! verbatim. Loading needs the flat tree inside them, so each generation is
//! extracted once into `payloads/<generation id>/` beside the updater's own
//! root. Extraction lands in a staging directory, validates every expected
//! library inside staging, and renames it into place; a damaged committed
//! tree is re-extracted once from its archives before being refused.

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};

use retrovert_updater::Installed;

/// The archive form every plugin artifact ships in.
const ARCHIVE_SUFFIX: &str = ".tar.zst";

/// Where an extraction stages before its tree commits. Never a valid
/// generation id, so a crashed extraction cannot shadow one.
const STAGING_PREFIX: &str = ".staging-";

/// Maximum cumulative decompressed bytes allowed across one generation's
/// archives, bounding zstd decompression bombs.
const MAX_EXTRACTED_BYTES: u64 = 512 * 1024 * 1024;

/// Refuse an identifier that would not be a single plain path segment.
///
/// Used for artifact names (in `<name>_playback.<ext>`) and generation ids
/// (in `payloads/<id>`), so separators or `..` cannot place a load outside
/// the payload tree.
pub(crate) fn check_name(name: &str) -> Result<(), String> {
    let plain = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    if name.is_empty() || !name.chars().all(plain) {
        return Err(format!("identifier is not a plain path segment: {name}"));
    }
    Ok(())
}

/// Validates and normalizes a tar entry path to a relative path composed
/// strictly of normal segments. Returns `Ok(None)` for a bare `.` directory
/// entry, which refers to the staging root itself.
fn sanitize_entry_path(path: &Path, is_dir: bool) -> Result<Option<PathBuf>, String> {
    // Check raw path bytes before `Path::components()` runs: on Windows,
    // `components()` treats `\` as a separator and splits `a\b` into normal
    // segments, hiding backslashes from a per-component check.
    if path
        .as_os_str()
        .as_encoded_bytes()
        .iter()
        .any(|&b| matches!(b, b'\\' | b':' | 0))
    {
        return Err(format!("unsafe archive entry path: {}", path.display()));
    }

    let mut clean = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!("unsafe archive entry path: {}", path.display()));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        if is_dir {
            return Ok(None);
        }
        return Err(format!("empty archive entry path: {}", path.display()));
    }
    Ok(Some(clean))
}

/// Wraps a reader with a shared cumulative byte budget, failing with an I/O
/// error as soon as the stream produces a byte beyond the remaining budget.
struct BoundedReader<'a, R> {
    inner: R,
    remaining: &'a mut u64,
}

impl<'a, R> BoundedReader<'a, R> {
    fn new(inner: R, remaining: &'a mut u64) -> Self {
        Self { inner, remaining }
    }
}

impl<R: Read> Read for BoundedReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let max_read = usize::try_from(self.remaining.saturating_add(1))
            .unwrap_or(usize::MAX)
            .min(buf.len());
        let n = self.inner.read(&mut buf[..max_read])?;
        if n as u64 > *self.remaining {
            return Err(io::Error::other("decompressed payload exceeds size limit"));
        }
        *self.remaining -= n as u64;
        Ok(n)
    }
}

/// Removes a staging directory on drop unless explicitly disarmed after commit.
struct StagingGuard<'a> {
    path: &'a Path,
    armed: bool,
}

impl<'a> StagingGuard<'a> {
    fn new(path: &'a Path) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for StagingGuard<'_> {
    fn drop(&mut self) {
        if self.armed && self.path.exists() {
            if let Err(e) = fs::remove_dir_all(self.path) {
                log::warn!(
                    "catalog: could not remove staging directory {}: {e}",
                    self.path.display()
                );
            }
        }
    }
}

/// Result of ensuring a generation's payload tree is present on disk.
#[derive(Debug)]
pub(crate) struct EnsuredPayload {
    pub(crate) libraries: Vec<PathBuf>,
    /// `true` when an already-committed tree was reused without extracting.
    pub(crate) reused: bool,
}

pub(crate) struct PayloadStore {
    root: PathBuf,
    max_extracted_bytes: u64,
}

impl PayloadStore {
    pub(crate) fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            max_extracted_bytes: MAX_EXTRACTED_BYTES,
        }
    }

    #[cfg(test)]
    fn with_max_extracted_bytes(root: impl Into<PathBuf>, max_extracted_bytes: u64) -> Self {
        Self {
            root: root.into(),
            max_extracted_bytes,
        }
    }

    /// Where the committed tree for `id` sits.
    pub(crate) fn dir_of(&self, id: &str) -> PathBuf {
        self.root.join(id)
    }

    /// The library each artifact loads from, inside a tree.
    fn libraries(dir: &Path, artifacts: &[Installed]) -> Vec<PathBuf> {
        artifacts
            .iter()
            .map(|artifact| {
                dir.join(format!(
                    "{}_playback{}",
                    artifact.name,
                    std::env::consts::DLL_SUFFIX
                ))
            })
            .collect()
    }

    /// Verify that every expected library exists as a regular file inside `dir`.
    fn verify_libraries(dir: &Path, artifacts: &[Installed]) -> Result<Vec<PathBuf>, String> {
        let libraries = Self::libraries(dir, artifacts);
        for library in &libraries {
            // `symlink_metadata` does not follow links, so a symlinked library
            // cannot redirect loading outside the tree.
            if !fs::symlink_metadata(library).is_ok_and(|meta| meta.is_file()) {
                return Err(format!(
                    "{} is missing from the extracted payload",
                    library.display()
                ));
            }
        }
        Ok(libraries)
    }

    /// The loadable libraries for a generation, extracting its tree if absent
    /// or re-extracting once if a previously committed tree is damaged.
    ///
    /// The error is a description for the activation record: extraction
    /// failing is a fact about one generation, never fatal to the catalog.
    pub(crate) fn ensure(
        &self,
        id: &str,
        generation_dir: &Path,
        artifacts: &[Installed],
    ) -> Result<EnsuredPayload, String> {
        check_name(id)?;
        for artifact in artifacts {
            check_name(&artifact.name)?;
        }
        let dir = self.dir_of(id);
        let damaged = if fs::symlink_metadata(&dir).is_ok_and(|meta| meta.is_dir()) {
            if let Ok(libraries) = Self::verify_libraries(&dir, artifacts) {
                return Ok(EnsuredPayload {
                    libraries,
                    reused: true,
                });
            }
            log::warn!("catalog: payload {id} is damaged; re-extracting once");
            true
        } else {
            false
        };
        match self.extract(id, generation_dir, artifacts) {
            Ok(libraries) => Ok(EnsuredPayload {
                libraries,
                reused: false,
            }),
            Err(err) => {
                if damaged {
                    let _ = fs::remove_dir_all(&dir);
                }
                Err(err)
            }
        }
    }

    /// Force a fresh re-extraction of `id`, replacing any existing tree.
    pub(crate) fn reextract(
        &self,
        id: &str,
        generation_dir: &Path,
        artifacts: &[Installed],
    ) -> Result<Vec<PathBuf>, String> {
        check_name(id)?;
        for artifact in artifacts {
            check_name(&artifact.name)?;
        }
        self.extract(id, generation_dir, artifacts)
    }

    fn extract(
        &self,
        id: &str,
        generation_dir: &Path,
        artifacts: &[Installed],
    ) -> Result<Vec<PathBuf>, String> {
        let staging = self.root.join(format!("{STAGING_PREFIX}{id}"));
        // A crashed run's leftovers would otherwise merge into this one.
        if staging.exists() {
            fs::remove_dir_all(&staging)
                .map_err(|e| format!("could not clear {}: {e}", staging.display()))?;
        }
        fs::create_dir_all(&staging)
            .map_err(|e| format!("could not create {}: {e}", staging.display()))?;
        let mut guard = StagingGuard::new(&staging);

        let mut remaining = self.max_extracted_bytes;
        for artifact in artifacts {
            if !artifact.path.ends_with(ARCHIVE_SUFFIX) {
                return Err(format!(
                    "artifact {} is not a {ARCHIVE_SUFFIX} archive: {}",
                    artifact.name, artifact.path
                ));
            }
            let archive = generation_dir.join(&artifact.path);
            Self::unpack_archive(&archive, &staging, &mut remaining)?;
        }

        // Validate all expected libraries inside staging before committing.
        Self::verify_libraries(&staging, artifacts)?;

        let dir = self.dir_of(id);
        if let Ok(meta) = fs::symlink_metadata(&dir) {
            let removed = if meta.is_dir() {
                fs::remove_dir_all(&dir)
            } else {
                fs::remove_file(&dir)
            };
            removed.map_err(|e| format!("could not replace {}: {e}", dir.display()))?;
        }

        fs::rename(&staging, &dir).map_err(|e| {
            format!(
                "could not commit {} to {}: {e}",
                staging.display(),
                dir.display()
            )
        })?;
        guard.disarm();
        Ok(Self::libraries(&dir, artifacts))
    }

    fn unpack_archive(archive: &Path, staging: &Path, remaining: &mut u64) -> Result<(), String> {
        let opened = File::open(archive)
            .map_err(|e| format!("could not open {}: {e}", archive.display()))?;
        let decoder = zstd::stream::read::Decoder::new(opened)
            .map_err(|e| format!("could not decode {}: {e}", archive.display()))?;
        let mut tar = tar::Archive::new(BoundedReader::new(decoder, remaining));
        {
            // `.raw(true)` yields GNU/PAX extension headers directly so the
            // entry-type allowlist rejects them before `tar` buffers their bodies.
            let entries = tar
                .entries()
                .map_err(|e| format!("could not read {}: {e}", archive.display()))?
                .raw(true);

            for entry in entries {
                let mut entry =
                    entry.map_err(|e| format!("could not unpack {}: {e}", archive.display()))?;
                let entry_type = entry.header().entry_type();
                let is_dir = match entry_type {
                    tar::EntryType::Regular => false,
                    tar::EntryType::Directory => true,
                    other => {
                        return Err(format!(
                            "unsafe entry type {other:?} in {}",
                            archive.display()
                        ));
                    }
                };
                let rel_path = entry.path().map_err(|e| {
                    format!("could not read entry path in {}: {e}", archive.display())
                })?;
                let Some(clean) = sanitize_entry_path(&rel_path, is_dir)? else {
                    continue;
                };
                let dest = staging.join(clean);
                if is_dir {
                    fs::create_dir_all(&dest)
                        .map_err(|e| format!("could not create {}: {e}", dest.display()))?;
                } else {
                    if let Some(parent) = dest.parent() {
                        fs::create_dir_all(parent)
                            .map_err(|e| format!("could not create {}: {e}", parent.display()))?;
                    }
                    // `create_new` refuses collisions both within one archive and
                    // across artifacts unpacking into the same generation tree.
                    let mut file = OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&dest)
                        .map_err(|e| format!("could not unpack {}: {e}", archive.display()))?;
                    io::copy(&mut entry, &mut file)
                        .map_err(|e| format!("could not unpack {}: {e}", archive.display()))?;
                    #[cfg(unix)]
                    if let Ok(mode) = entry.header().mode() {
                        use std::os::unix::fs::PermissionsExt;
                        let perm = fs::Permissions::from_mode((mode & 0o755) | 0o600);
                        if let Err(e) = file.set_permissions(perm) {
                            log::warn!(
                                "catalog: could not set permissions on {}: {e}",
                                dest.display()
                            );
                        }
                    }
                    file.sync_all()
                        .map_err(|e| format!("could not sync {}: {e}", dest.display()))?;
                }
            }
        }
        // Drain any trailing bytes after the tar EOF blocks through the same
        // bounded zstd reader so trailing bombs or corrupt frames are caught.
        let mut reader = tar.into_inner();
        io::copy(&mut reader, &mut io::sink())
            .map_err(|e| format!("could not finish decoding {}: {e}", archive.display()))?;
        Ok(())
    }

    /// Remove every committed tree but the ones `live` names, and every
    /// staging leftover.
    pub(crate) fn retain(&self, live: &[String]) {
        let live: HashSet<&str> = live.iter().map(String::as_str).collect();
        let Ok(entries) = fs::read_dir(&self.root) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if live.contains(name) {
                continue;
            }
            let path = entry.path();
            if path.is_dir() {
                if let Err(e) = fs::remove_dir_all(&path) {
                    log::warn!("catalog: could not remove payload {}: {e}", path.display());
                }
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn archive_with(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        for (name, bytes) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_size(bytes.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder.append_data(&mut header, name, *bytes).unwrap();
        }
        let tarred = builder.into_inner().unwrap();
        zstd::stream::encode_all(tarred.as_slice(), 0).unwrap()
    }

    fn installed(name: &str, path: &str) -> Installed {
        Installed {
            name: name.to_string(),
            target: None,
            version: None,
            revision: "abc1234".to_string(),
            sha256: "ab".repeat(32),
            size: 0,
            path: path.to_string(),
        }
    }

    fn lib_name(name: &str) -> String {
        format!("{}_playback{}", name, std::env::consts::DLL_SUFFIX)
    }

    #[test]
    fn an_archive_extracts_into_a_committed_tree() {
        let dir = tempfile::tempdir().unwrap();
        let generation_dir = dir.path().join("generation");
        fs::create_dir_all(&generation_dir).unwrap();
        let archive = archive_with(&[
            (&lib_name("spu"), b"not really a library"),
            ("spu_data/table.bin", b"payload data"),
        ]);
        fs::write(generation_dir.join("spu.tar.zst"), archive).unwrap();

        let store = PayloadStore::new(dir.path().join("payloads"));
        let ensured = store
            .ensure("gen-a", &generation_dir, &[installed("spu", "spu.tar.zst")])
            .expect("an extracted payload");

        assert!(!ensured.reused);
        assert_eq!(
            ensured.libraries,
            vec![store.dir_of("gen-a").join(lib_name("spu"))]
        );
        assert!(ensured.libraries[0].is_file());
        assert!(store
            .dir_of("gen-a")
            .join("spu_data")
            .join("table.bin")
            .is_file());
    }

    #[test]
    fn a_committed_tree_is_trusted_and_never_re_extracted() {
        let dir = tempfile::tempdir().unwrap();
        let store = PayloadStore::new(dir.path().join("payloads"));
        let committed = store.dir_of("gen-a");
        fs::create_dir_all(&committed).unwrap();
        fs::write(committed.join(lib_name("spu")), b"planted").unwrap();

        // The generation directory holds no archive at all: extraction would
        // fail, so returning the planted library proves it was not attempted.
        let ensured = store
            .ensure("gen-a", dir.path(), &[installed("spu", "spu.tar.zst")])
            .expect("the committed tree");
        assert!(ensured.reused);
        assert_eq!(fs::read(&ensured.libraries[0]).unwrap(), b"planted");
    }

    #[test]
    fn a_missing_library_after_extraction_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let generation_dir = dir.path().join("generation");
        fs::create_dir_all(&generation_dir).unwrap();
        let archive = archive_with(&[("README", b"no library here")]);
        fs::write(generation_dir.join("spu.tar.zst"), archive).unwrap();

        let store = PayloadStore::new(dir.path().join("payloads"));
        let refused = store.ensure("gen-a", &generation_dir, &[installed("spu", "spu.tar.zst")]);
        assert!(refused.is_err(), "{refused:?}");
        assert!(
            !store.dir_of("gen-a").exists(),
            "missing library must not commit payload dir"
        );
        assert!(
            !store.root.join(format!("{STAGING_PREFIX}gen-a")).exists(),
            "staging dir must be removed on error"
        );
    }

    #[test]
    fn a_companion_symlink_and_hardlink_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let generation_dir = dir.path().join("generation");
        fs::create_dir_all(&generation_dir).unwrap();
        let outside = dir.path().join("outside.bin");
        fs::write(&outside, b"outside").unwrap();

        for entry_type in [tar::EntryType::Symlink, tar::EntryType::Link] {
            let mut builder = tar::Builder::new(Vec::new());
            let mut lib_header = tar::Header::new_gnu();
            lib_header.set_size(4);
            lib_header.set_mode(0o755);
            lib_header.set_cksum();
            builder
                .append_data(&mut lib_header, lib_name("spu"), b"good".as_slice())
                .unwrap();

            let mut link_header = tar::Header::new_gnu();
            link_header.set_size(0);
            link_header.set_mode(0o644);
            link_header.set_entry_type(entry_type);
            link_header.set_link_name(&outside).unwrap();
            link_header.set_cksum();
            builder
                .append_data(&mut link_header, "companion/data.bin", std::io::empty())
                .unwrap();

            let archive =
                zstd::stream::encode_all(builder.into_inner().unwrap().as_slice(), 0).unwrap();
            fs::write(generation_dir.join("spu.tar.zst"), archive).unwrap();

            let store = PayloadStore::new(dir.path().join("payloads"));
            let refused =
                store.ensure("gen-a", &generation_dir, &[installed("spu", "spu.tar.zst")]);
            assert!(refused.is_err(), "{entry_type:?} must be refused");
            assert!(!store.dir_of("gen-a").exists());
            assert!(!store.root.join(format!("{STAGING_PREFIX}gen-a")).exists());
        }

        // Raw tar iteration must reject GNU long-name extension headers directly.
        let long_name = format!("{}.bin", "a".repeat(120));
        let long_archive = archive_with(&[(&lib_name("spu"), b"good"), (&long_name, b"data")]);
        fs::write(generation_dir.join("spu.tar.zst"), long_archive).unwrap();
        let store = PayloadStore::new(dir.path().join("payloads"));
        let err = store
            .ensure("gen-a", &generation_dir, &[installed("spu", "spu.tar.zst")])
            .expect_err("GNU long-name extension header must be refused");
        assert!(err.contains("unsafe entry type"), "unexpected error: {err}");
    }

    #[test]
    fn unsafe_entry_paths_are_refused() {
        for bad_path in [
            "../escape.so",
            "/abs/path.so",
            "sub/../../escape.so",
            "a\\b",
            "C:foo.so",
            "sub/C:foo.so",
            "spu:stream",
        ] {
            let sanitized = sanitize_entry_path(Path::new(bad_path), false);
            assert!(sanitized.is_err(), "{bad_path:?} must be rejected");
        }
        assert_eq!(sanitize_entry_path(Path::new("."), true).unwrap(), None);
        assert!(sanitize_entry_path(Path::new("."), false).is_err());
        assert_eq!(
            sanitize_entry_path(Path::new("./sub/file.bin"), false).unwrap(),
            Some(PathBuf::from("sub").join("file.bin"))
        );

        // Also test extraction end-to-end with raw tar entries containing `../` and `\`.
        let dir = tempfile::tempdir().unwrap();
        let generation_dir = dir.path().join("generation");
        fs::create_dir_all(&generation_dir).unwrap();
        let store = PayloadStore::new(dir.path().join("payloads"));

        for name in [b"../escape.so".as_slice(), b"a\\b".as_slice()] {
            let mut raw_tar = vec![0u8; 512 * 4];
            raw_tar[..name.len()].copy_from_slice(name);
            raw_tar[100..107].copy_from_slice(b"0000644");
            raw_tar[124..135].copy_from_slice(b"00000000004");
            raw_tar[156] = b'0';
            raw_tar[148..156].fill(b' ');
            let cksum: u32 = raw_tar[..512].iter().map(|&b| u32::from(b)).sum();
            let cksum_str = format!("{cksum:06o}\0 ");
            raw_tar[148..156].copy_from_slice(cksum_str.as_bytes());
            raw_tar[512..516].copy_from_slice(b"evil");
            let archive = zstd::stream::encode_all(raw_tar.as_slice(), 0).unwrap();
            fs::write(generation_dir.join("spu.tar.zst"), archive).unwrap();

            let err = store
                .ensure("gen-a", &generation_dir, &[installed("spu", "spu.tar.zst")])
                .expect_err("unsafe entry path must be refused");
            assert!(
                err.contains("unsafe archive entry path"),
                "unexpected error for {name:?}: {err}"
            );
            assert!(!dir.path().join("escape.so").exists());
            assert!(!store.dir_of("gen-a").exists());
            assert!(!store.root.join(format!("{STAGING_PREFIX}gen-a")).exists());
        }
    }

    #[test]
    fn zstd_bomb_exceeding_byte_cap_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let generation_dir = dir.path().join("generation");
        fs::create_dir_all(&generation_dir).unwrap();
        let payload = vec![0u8; 64 * 1024];
        let archive = archive_with(&[(&lib_name("spu"), &payload)]);
        fs::write(generation_dir.join("spu.tar.zst"), archive).unwrap();

        let store = PayloadStore::with_max_extracted_bytes(dir.path().join("payloads"), 4 * 1024);
        let refused = store.ensure("gen-a", &generation_dir, &[installed("spu", "spu.tar.zst")]);
        let err = refused.expect_err("payload over cap must fail");
        assert!(err.contains("size limit"), "unexpected error: {err}");
        assert!(!store.dir_of("gen-a").exists());
        assert!(!store.root.join(format!("{STAGING_PREFIX}gen-a")).exists());

        // Two archives each under the cap individually, but exceeding it cumulatively.
        let half = vec![0u8; 2 * 1024];
        fs::write(
            generation_dir.join("spu.tar.zst"),
            archive_with(&[(&lib_name("spu"), &half)]),
        )
        .unwrap();
        fs::write(
            generation_dir.join("uade.tar.zst"),
            archive_with(&[(&lib_name("uade"), &half)]),
        )
        .unwrap();
        let cumulative_refused = store.ensure(
            "gen-b",
            &generation_dir,
            &[
                installed("spu", "spu.tar.zst"),
                installed("uade", "uade.tar.zst"),
            ],
        );
        assert!(
            cumulative_refused.is_err(),
            "combined archives over cap must fail"
        );

        // Trailing decompressed bytes after tar EOF blocks must also count against the cap.
        let mut builder = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_size(4);
        header.set_mode(0o755);
        header.set_cksum();
        builder
            .append_data(&mut header, lib_name("spu"), b"good".as_slice())
            .unwrap();
        let mut tarred = builder.into_inner().unwrap();
        tarred.extend(std::iter::repeat_n(0u8, 16 * 1024));
        let trailing_bomb = zstd::stream::encode_all(tarred.as_slice(), 0).unwrap();
        fs::write(generation_dir.join("spu.tar.zst"), trailing_bomb).unwrap();
        let trailing_refused =
            store.ensure("gen-c", &generation_dir, &[installed("spu", "spu.tar.zst")]);
        assert!(
            trailing_refused.is_err(),
            "trailing bytes after tar EOF must be capped"
        );
    }

    #[test]
    fn a_damaged_committed_payload_is_re_extracted_once() {
        let dir = tempfile::tempdir().unwrap();
        let generation_dir = dir.path().join("generation");
        fs::create_dir_all(&generation_dir).unwrap();
        let archive = archive_with(&[(&lib_name("spu"), b"restored library")]);
        fs::write(generation_dir.join("spu.tar.zst"), archive).unwrap();

        let store = PayloadStore::new(dir.path().join("payloads"));
        // Simulate a damaged committed tree: directory exists, library missing.
        let committed = store.dir_of("gen-a");
        fs::create_dir_all(&committed).unwrap();
        fs::write(committed.join("stale.txt"), b"leftover").unwrap();

        let ensured = store
            .ensure("gen-a", &generation_dir, &[installed("spu", "spu.tar.zst")])
            .expect("damaged tree should self-heal from archives");
        assert!(!ensured.reused);
        assert_eq!(
            fs::read(&ensured.libraries[0]).unwrap(),
            b"restored library"
        );
        assert!(!committed.join("stale.txt").exists());

        // If both the committed tree and archives are damaged, refuse cleanly
        // and remove the damaged committed directory.
        fs::remove_file(&ensured.libraries[0]).unwrap();
        fs::remove_file(generation_dir.join("spu.tar.zst")).unwrap();
        let refused = store.ensure("gen-a", &generation_dir, &[installed("spu", "spu.tar.zst")]);
        assert!(refused.is_err(), "{refused:?}");
        assert!(!committed.exists());
        assert!(!store.root.join(format!("{STAGING_PREFIX}gen-a")).exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_library_in_committed_tree_is_re_extracted() {
        let dir = tempfile::tempdir().unwrap();
        let generation_dir = dir.path().join("generation");
        fs::create_dir_all(&generation_dir).unwrap();
        let outside = dir.path().join("outside.so");
        fs::write(&outside, b"outside").unwrap();
        fs::write(
            generation_dir.join("spu.tar.zst"),
            archive_with(&[(&lib_name("spu"), b"real library")]),
        )
        .unwrap();

        let store = PayloadStore::new(dir.path().join("payloads"));
        let committed = store.dir_of("gen-a");
        fs::create_dir_all(&committed).unwrap();
        std::os::unix::fs::symlink(&outside, committed.join(lib_name("spu"))).unwrap();

        let ensured = store
            .ensure("gen-a", &generation_dir, &[installed("spu", "spu.tar.zst")])
            .expect("symlinked committed library should trigger re-extraction");
        assert!(!ensured.reused);
        assert!(fs::symlink_metadata(&ensured.libraries[0])
            .unwrap()
            .is_file());
        assert_eq!(fs::read(&ensured.libraries[0]).unwrap(), b"real library");
    }

    #[test]
    fn a_library_that_is_a_symlink_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let generation_dir = dir.path().join("generation");
        fs::create_dir_all(&generation_dir).unwrap();
        let outside = dir.path().join("outside.so");
        fs::write(&outside, b"a library the archive does not own").unwrap();

        // Symlink entries are rejected during manual tar iteration before any
        // file is written to staging.
        let mut builder = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_size(0);
        header.set_mode(0o777);
        header.set_entry_type(tar::EntryType::Symlink);
        header.set_link_name(&outside).unwrap();
        header.set_cksum();
        builder
            .append_data(&mut header, lib_name("spu"), std::io::empty())
            .unwrap();
        let archive =
            zstd::stream::encode_all(builder.into_inner().unwrap().as_slice(), 0).unwrap();
        fs::write(generation_dir.join("spu.tar.zst"), archive).unwrap();

        let store = PayloadStore::new(dir.path().join("payloads"));
        let refused = store.ensure("gen-a", &generation_dir, &[installed("spu", "spu.tar.zst")]);
        assert!(
            refused.is_err(),
            "a symlinked library must not load: {refused:?}"
        );
    }

    #[test]
    fn an_artifact_name_that_is_not_a_path_segment_is_refused() {
        for name in ["../escape", "sub/dir", "", "spu\\win", "spu:alt", "."] {
            assert!(check_name(name).is_err(), "{name:?} must not reach a path");
        }
        for name in ["spu", "openmpt", "sc68-alt", "v2m_2"] {
            assert!(check_name(name).is_ok(), "{name:?} is a real plugin name");
        }
    }

    #[test]
    fn two_artifacts_claiming_the_same_file_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let generation_dir = dir.path().join("generation");
        fs::create_dir_all(&generation_dir).unwrap();
        // Each artifact ships its own library, so both are present either way.
        // uade's archive also carries spu's: without the collision check that
        // copy silently replaces the real one and the load still counts clean.
        fs::write(
            generation_dir.join("spu.tar.zst"),
            archive_with(&[(&lib_name("spu"), b"the real spu")]),
        )
        .unwrap();
        fs::write(
            generation_dir.join("uade.tar.zst"),
            archive_with(&[
                (&lib_name("uade"), b"uade"),
                (&lib_name("spu"), b"an impostor"),
            ]),
        )
        .unwrap();

        let store = PayloadStore::new(dir.path().join("payloads"));
        let refused = store.ensure(
            "gen-a",
            &generation_dir,
            &[
                installed("spu", "spu.tar.zst"),
                installed("uade", "uade.tar.zst"),
            ],
        );
        assert!(refused.is_err(), "a collision must fail: {refused:?}");
    }

    #[test]
    fn retain_keeps_the_live_trees_and_clears_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let store = PayloadStore::new(dir.path().join("payloads"));
        for id in ["gen-a", "gen-b", ".staging-gen-c"] {
            fs::create_dir_all(store.root.join(id)).unwrap();
        }

        store.retain(&["gen-a".to_string()]);

        assert!(store.dir_of("gen-a").is_dir());
        assert!(!store.dir_of("gen-b").exists());
        assert!(!store.root.join(".staging-gen-c").exists());
    }
}
