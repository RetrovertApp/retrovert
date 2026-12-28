//! Trust state: the newest verified metadata, and the version and time floors
//! beneath which this client refuses to go back.
//!
//! Both halves live wherever the caller keeps durable state, never in a cache.
//! A cache is evictable by definition, and a floor that can be evicted is not a
//! floor: with it gone, a host serving an older — still signed, still
//! unexpired — chain is accepted. The metadata half alone does not close that,
//! because metadata that has since expired no longer seeds a floor at all.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use sigstore_tuf::{FileStore, TrustedMetadataSet};

use super::error::{Error, Result};

/// Where the version floor is recorded, relative to the trust directory.
const FLOOR_FILE: &str = "floor.json";

/// Where verified metadata is kept, relative to the trust directory.
const METADATA_DIR: &str = "metadata";

/// The lowest metadata version this client accepts for each top-level role,
/// and the earliest verification time it accepts for any of them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Floor {
    /// Floor for the `root` role.
    pub root: u64,
    /// Floor for the `timestamp` role.
    pub timestamp: u64,
    /// Floor for the `snapshot` role.
    pub snapshot: u64,
    /// Floor for the `targets` role.
    pub targets: u64,
    /// Unix seconds of the newest network time a completed check verified
    /// against. A host whose `Date` walks backwards past this is refused —
    /// the freeze it would enable is the version floor's blind spot.
    ///
    /// Only a check whose chain verified records one, and [`super::HostDate`]
    /// rejects network/local clock skew beyond its bound, so neither a fast
    /// local clock nor a lied-forward `Date` header can pin `verified_at` far
    /// into the future within the metadata's signed lifetime.
    pub verified_at: i64,
}

impl Floor {
    /// The versions a refresh completed at `verified_at` left trusted.
    pub fn of(trusted: &TrustedMetadataSet, verified_at: Timestamp) -> Result<Self> {
        Ok(Self {
            root: trusted.root().version,
            timestamp: trusted
                .timestamp()
                .ok_or(Error::IncompleteRefresh("timestamp"))?
                .version,
            snapshot: trusted
                .snapshot()
                .ok_or(Error::IncompleteRefresh("snapshot"))?
                .version,
            targets: trusted
                .targets()
                .ok_or(Error::IncompleteRefresh("targets"))?
                .version,
            verified_at: verified_at.as_second(),
        })
    }

    /// Refuse a verification time earlier than one a check has already
    /// verified against. The same instant is admitted: two checks can share
    /// a second.
    pub fn admit_time(&self, offered: Timestamp) -> Result<()> {
        if offered.as_second() < self.verified_at {
            return Err(Error::TimeRollback {
                floor: self.verified_at,
                offered: offered.as_second(),
            });
        }
        Ok(())
    }

    /// Refuse `offered` if any role in it sits below this floor.
    pub fn admit(&self, offered: &Self) -> Result<()> {
        for (role, floor, offered) in [
            ("root", self.root, offered.root),
            ("timestamp", self.timestamp, offered.timestamp),
            ("snapshot", self.snapshot, offered.snapshot),
            ("targets", self.targets, offered.targets),
        ] {
            if offered < floor {
                return Err(Error::Rollback {
                    role,
                    floor,
                    offered,
                });
            }
        }
        Ok(())
    }

    /// This floor lifted to whichever of the two is higher, role by role.
    ///
    /// Never lowers: a check that authenticates an unchanged chain leaves the
    /// floor where it was rather than pulling it down to match.
    #[must_use]
    pub fn raised_to(&self, offered: &Self) -> Self {
        Self {
            root: self.root.max(offered.root),
            timestamp: self.timestamp.max(offered.timestamp),
            snapshot: self.snapshot.max(offered.snapshot),
            targets: self.targets.max(offered.targets),
            verified_at: self.verified_at.max(offered.verified_at),
        }
    }
}

/// A directory holding one channel's trust state.
#[derive(Debug, Clone)]
pub struct TrustStore {
    dir: PathBuf,
}

impl TrustStore {
    /// Keep trust state under `dir`, which is created when first written to.
    ///
    /// `dir` must not be inside a download cache or any other directory a
    /// janitor is free to clear, and belongs to one channel client at a time:
    /// raising the floor is a read-modify-write, and nothing here locks across
    /// processes.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// The directory the state lives in.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The floor recorded by the last successful check.
    ///
    /// Only an absent record starts at zero, and only because a client that has
    /// never checked has nothing to refuse yet. Every other failure to read one
    /// is raised: a record that exists and cannot be read is a floor, and
    /// treating it as absent would admit the rollback it was written to refuse
    /// — then persist the mirror's own versions in its place.
    pub fn floor(&self) -> Result<Floor> {
        let path = self.floor_path();
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Floor::default()),
            Err(e) => return Err(Error::trust(path, e)),
        };
        serde_json::from_slice(&bytes).map_err(|e| Error::trust(path, e))
    }

    /// Record `floor` as the new refusal boundary, durably (`fsync` file + dir).
    pub(super) fn record(&self, floor: &Floor) -> Result<()> {
        let path = self.floor_path();
        let bytes = serde_json::to_vec(floor).map_err(|e| Error::trust(&path, e))?;
        write_durable(&self.dir, &path, &bytes).map_err(|e| Error::trust(path, e))
    }

    /// The store verified metadata is written through to.
    ///
    /// Ensures the trust directory exists durably (on Unix, fsyncing any newly
    /// created parent directories) before `FileStore` writes beneath it.
    pub(super) fn metadata(&self) -> Result<FileStore> {
        create_dir_all_durable(&self.dir).map_err(|e| Error::trust(&self.dir, e))?;
        Ok(FileStore::new(self.dir.join(METADATA_DIR)))
    }

    fn floor_path(&self) -> PathBuf {
        self.dir.join(FLOOR_FILE)
    }
}

/// Write `bytes` to `path` beneath `dir` via a sibling temp file, fsyncing the
/// file before atomic rename and (on Unix) fsyncing `dir` plus any newly
/// created parent directories.
///
/// On Windows, `tmp.as_file().sync_all()` flushes the file data before
/// `tempfile::NamedTempFile::persist` replaces `path` atomically; Windows does
/// not support `File::open(dir).sync_all()` (`ERROR_ACCESS_DENIED`), and safe
/// Rust `std` does not expose `MOVEFILE_WRITE_THROUGH`.
fn write_durable(dir: &Path, path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    create_dir_all_durable(dir)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|e| e.error)?;
    sync_dir(dir)?;
    Ok(())
}

#[cfg(unix)]
fn create_dir_all_durable(dir: &Path) -> std::io::Result<()> {
    if dir.exists() {
        return Ok(());
    }
    let mut parents_to_sync = Vec::new();
    let mut cursor = dir;
    while !cursor.exists() {
        match cursor.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => {
                parents_to_sync.push(parent);
                cursor = parent;
            }
            Some(_) => {
                parents_to_sync.push(Path::new("."));
                break;
            }
            None => break,
        }
    }
    fs::create_dir_all(dir)?;
    for parent in parents_to_sync.into_iter().rev() {
        sync_dir(parent)?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn create_dir_all_durable(dir: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dir)
}

#[cfg(unix)]
fn sync_dir(dir: &Path) -> std::io::Result<()> {
    fs::File::open(dir)?.sync_all()
}

#[cfg(not(unix))]
fn sync_dir(_dir: &Path) -> std::io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn versions(root: u64, timestamp: u64, snapshot: u64, targets: u64) -> Floor {
        Floor {
            root,
            timestamp,
            snapshot,
            targets,
            ..Floor::default()
        }
    }

    #[test]
    fn a_chain_at_or_above_the_floor_is_admitted() {
        let floor = versions(1, 4, 4, 4);
        assert!(floor.admit(&floor).is_ok());
        assert!(floor.admit(&versions(2, 5, 5, 5)).is_ok());
    }

    #[test]
    fn any_role_below_the_floor_is_refused_by_name() {
        let floor = versions(2, 4, 4, 4);
        for (role, offered) in [
            ("root", versions(1, 4, 4, 4)),
            ("timestamp", versions(2, 3, 4, 4)),
            ("snapshot", versions(2, 4, 3, 4)),
            ("targets", versions(2, 4, 4, 3)),
        ] {
            let err = floor.admit(&offered).unwrap_err();
            assert!(
                matches!(err, Error::Rollback { role: named, .. } if named == role),
                "{role} regression reported as {err}"
            );
        }
    }

    #[test]
    fn a_floor_only_ever_rises() {
        let floor = versions(2, 9, 4, 4);
        assert_eq!(floor.raised_to(&versions(1, 4, 5, 4)), versions(2, 9, 5, 4));
        assert_eq!(floor.raised_to(&Floor::default()), floor);

        // The verification time rises with the rest and never falls.
        let timed = Floor {
            verified_at: 100,
            ..floor
        };
        assert_eq!(
            timed
                .raised_to(&Floor {
                    verified_at: 50,
                    ..floor
                })
                .verified_at,
            100
        );
        assert_eq!(
            timed
                .raised_to(&Floor {
                    verified_at: 150,
                    ..floor
                })
                .verified_at,
            150
        );
    }

    #[test]
    fn a_verification_time_below_the_floor_is_refused_and_the_same_second_is_not() {
        let at = |s: &str| s.parse::<Timestamp>().unwrap();
        let floor = Floor {
            verified_at: at("2026-08-15T12:00:00Z").as_second(),
            ..Floor::default()
        };

        assert!(floor.admit_time(at("2026-08-15T12:00:00Z")).is_ok());
        assert!(floor.admit_time(at("2026-08-15T12:00:01Z")).is_ok());
        let err = floor.admit_time(at("2026-08-15T11:59:59Z")).unwrap_err();
        assert!(matches!(err, Error::TimeRollback { .. }), "{err}");

        // A client that has never verified refuses nothing.
        assert!(
            Floor::default()
                .admit_time(at("1971-01-01T00:00:00Z"))
                .is_ok()
        );
    }

    #[test]
    fn a_floor_round_trips_through_the_store_and_starts_at_zero() {
        let dir = tempfile::tempdir().unwrap();
        let store = TrustStore::new(dir.path().join("trust"));
        assert_eq!(store.floor().unwrap(), Floor::default());

        let recorded = versions(2, 9, 5, 4);
        store.record(&recorded).unwrap();
        assert_eq!(store.floor().unwrap(), recorded);
        assert_eq!(TrustStore::new(store.dir()).floor().unwrap(), recorded);
    }

    #[test]
    fn a_malformed_floor_is_refused_rather_than_read_as_absent() {
        let dir = tempfile::tempdir().unwrap();
        let store = TrustStore::new(dir.path());
        std::fs::write(dir.path().join(FLOOR_FILE), b"{ not json").unwrap();

        let err = store.floor().unwrap_err();
        assert!(matches!(err, Error::Trust { .. }), "{err}");
    }

    #[test]
    fn a_floor_that_cannot_be_read_at_all_is_refused_too() {
        let dir = tempfile::tempdir().unwrap();
        let store = TrustStore::new(dir.path());
        // A directory where the record belongs: present, and unreadable as
        // bytes. Any other read failure — a permission or a device error —
        // arrives here the same way, and none of them may read as "no floor".
        std::fs::create_dir(dir.path().join(FLOOR_FILE)).unwrap();

        let err = store.floor().unwrap_err();
        assert!(matches!(err, Error::Trust { .. }), "{err}");
    }

    #[test]
    fn a_partial_record_keeps_the_roles_it_names() {
        let dir = tempfile::tempdir().unwrap();
        let store = TrustStore::new(dir.path());
        std::fs::write(dir.path().join(FLOOR_FILE), br#"{"timestamp":7}"#).unwrap();

        assert_eq!(store.floor().unwrap(), versions(0, 7, 0, 0));
    }

    #[test]
    fn record_overwrites_durably_and_leaves_no_temp_files() {
        let dir = tempfile::tempdir().unwrap();
        let store = TrustStore::new(dir.path().join("trust"));

        let first = Floor {
            verified_at: 1_700_000_000,
            ..versions(1, 2, 2, 2)
        };
        let second = Floor {
            verified_at: 1_700_000_500,
            ..versions(2, 5, 4, 3)
        };

        store.record(&first).unwrap();
        assert_eq!(store.floor().unwrap(), first);
        store.record(&second).unwrap();
        assert_eq!(store.floor().unwrap(), second);

        let entries: Vec<String> = fs::read_dir(store.dir())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec![FLOOR_FILE.to_string()]);
    }
}
