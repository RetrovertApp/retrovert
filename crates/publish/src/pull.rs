//! `pull`: make a workspace's channel match what the live channel serves.
//!
//! A machine holding only the online keys — the scheduled re-sign job — has no
//! channel state of its own, and the host is the only place the current
//! metadata exists. Taking the host's word for it would be a mistake: bytes
//! fetched from a host and then re-signed with the online keys would carry that
//! host's choices into metadata every client accepts. So nothing is written
//! until the whole chain has verified against the root the workspace already
//! pins, checked by the same client library a consumer runs.
//!
//! The root is an input here, never an output. A pull authenticates against it
//! and leaves it alone: a trust anchor learned from the thing it authenticates
//! is not one.
//!
//! Because the workspace itself is ephemeral in CI, bare [`pull`] passes no
//! version floor: seeding a floor from local workspace files would break the
//! retry case after a failed publish, where the workspace is already a version
//! ahead of the channel. Callers that run unattended (such as CI workflows)
//! pass an externally persisted [`VersionFloor`] via [`pull_with_options`], so
//! a host serving an older — still signed, still unexpired — chain is rejected
//! before anything is written or re-signed.
//!
//! One further consequence: verification includes expiry, so a channel
//! whose metadata has already lapsed cannot be pulled, and therefore cannot be
//! re-signed unattended. That is the intended edge — metadata nobody can verify
//! is not metadata to re-sign automatically — and it is what puts a floor under
//! how long the scheduled job may go unnoticed. Recovering from there needs the
//! publisher's own workspace.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use jiff::Timestamp;
use retrovert_tuf::{RoleName, published_names};
use serde::{Deserialize, Serialize};
use sigstore_tuf::transport::{FetchFuture, Repository};
use sigstore_tuf::{MetadataStore, Updater};

use crate::chain::{self, SignedRole};
use crate::error::{Error, Result};
use crate::host::ReleaseHost;
use crate::remote;
use crate::verify::HttpChannel;
use crate::workspace::Workspace;

/// Minimum metadata versions a pulled channel must meet.
///
/// Prevents a compromised or stale host from serving an older — still signed,
/// still unexpired — chain that a stateless CI job would otherwise accept and
/// re-sign with fresh expiries.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VersionFloor {
    /// Minimum `targets` metadata version.
    #[serde(default)]
    pub targets: u64,
    /// Minimum `snapshot` metadata version.
    #[serde(default)]
    pub snapshot: u64,
    /// Minimum `timestamp` metadata version.
    #[serde(default)]
    pub timestamp: u64,
}

impl VersionFloor {
    /// Build a floor from the online roles produced by `pull`, `publish`, or
    /// `resign`.
    #[must_use]
    pub fn from_roles(roles: &[SignedRole]) -> Self {
        let mut floor = Self::default();
        for role in roles {
            match role.role {
                RoleName::Targets => floor.targets = role.version,
                RoleName::Snapshot => floor.snapshot = role.version,
                RoleName::Timestamp => floor.timestamp = role.version,
                RoleName::Root => {}
            }
        }
        floor
    }

    /// Read a floor persisted as JSON.
    pub fn read(path: &Path) -> Result<Self> {
        let bytes = std::fs::read(path).map_err(|e| Error::io(path, e))?;
        serde_json::from_slice(&bytes).map_err(|source| Error::Metadata {
            path: path.to_path_buf(),
            source,
        })
    }

    /// Persist this floor as pretty-printed JSON.
    pub fn write(&self, path: &Path) -> Result<()> {
        let mut bytes = serde_json::to_vec_pretty(self).map_err(retrovert_tuf::Error::from)?;
        bytes.push(b'\n');
        std::fs::write(path, bytes).map_err(|e| Error::io(path, e))
    }

    /// Combine two floors, keeping the higher minimum for every role.
    #[must_use]
    pub fn merge_max(self, other: Self) -> Self {
        Self {
            targets: self.targets.max(other.targets),
            snapshot: self.snapshot.max(other.snapshot),
            timestamp: self.timestamp.max(other.timestamp),
        }
    }

    /// Refuse any role whose version regressed below this floor.
    pub fn check(&self, roles: &[SignedRole]) -> Result<()> {
        for role in roles {
            let floor = match role.role {
                RoleName::Targets => self.targets,
                RoleName::Snapshot => self.snapshot,
                RoleName::Timestamp => self.timestamp,
                RoleName::Root => 0,
            };
            if role.version < floor {
                return Err(Error::VersionRollback {
                    role: role.role,
                    version: role.version,
                    floor,
                });
            }
        }
        Ok(())
    }
}

/// Optional hardening and recovery controls for [`pull_with_options`].
#[derive(Clone, Copy, Default)]
pub struct PullOptions<'a> {
    /// Minimum versions the pulled chain must meet before anything is written
    /// or promoted.
    pub floor: Option<VersionFloor>,
    /// When `timestamp.json` is missing on the live channel, verify
    /// `timestamp.json.incoming` against the workspace's root (and `floor`)
    /// and promote it on this `(host, channel)` pair.
    pub recover: Option<(&'a dyn ReleaseHost, &'a str)>,
}

/// What `pull` wrote.
#[derive(Debug, Clone)]
pub struct PullReport {
    /// The three online roles as the channel currently serves them.
    pub roles: Vec<SignedRole>,
    /// Every file written, in publication order.
    pub written: Vec<PathBuf>,
    /// Whether a missing `timestamp.json` was recovered from its verified
    /// `.incoming` copy on the host.
    pub recovered: bool,
}

/// Replace the online metadata of `workspace`'s channel with what the channel
/// at `base_url` serves as of `now`.
///
/// Fails without writing anything if the channel does not verify against the
/// workspace's root.
pub fn pull(workspace: &Workspace, base_url: &str, now: Timestamp) -> Result<PullReport> {
    pull_with_options(workspace, base_url, now, PullOptions::default())
}

/// Replace the online metadata of `workspace`'s channel with what the channel
/// at `base_url` serves as of `now`, enforcing an optional version floor and
/// optionally recovering a missing `timestamp.json` from its verified staged
/// copy.
pub fn pull_with_options(
    workspace: &Workspace,
    base_url: &str,
    now: Timestamp,
    options: PullOptions<'_>,
) -> Result<PullReport> {
    let channel = workspace.channel();
    let root = chain::read_root(&channel)?;

    let timestamp_missing = Arc::new(AtomicBool::new(false));
    let tracked = TimestampTracker {
        inner: HttpChannel::new(base_url),
        missing: Arc::clone(&timestamp_missing),
    };
    let (roles, captured, recovered) = match refresh_chain(tracked, &root, now) {
        Ok((roles, captured)) => {
            if let Some(floor) = options.floor {
                floor.check(&roles)?;
            }
            (roles, captured, false)
        }
        Err(err) if timestamp_missing.load(Ordering::Relaxed) => {
            let Some((host, channel_name)) = options.recover else {
                return Err(err);
            };
            let tag = remote::metadata_tag(channel_name);
            let ts_name = RoleName::Timestamp.file_name();
            let Some((staged_id, staged_bytes)) = host.fetch_staged_asset(&tag, &ts_name)? else {
                return Err(err);
            };
            let staged_repo = StagedTimestampRepo {
                inner: HttpChannel::new(base_url),
                staged_timestamp: staged_bytes,
            };
            let (roles, captured) = refresh_chain(staged_repo, &root, now)?;
            if let Some(floor) = options.floor {
                floor.check(&roles)?;
            }
            if !host.promote_staged_asset(&tag, &ts_name, staged_id)? {
                return Err(Error::StagedPromotionFailed { tag, name: ts_name });
            }
            (roles, captured, true)
        }
        Err(err) => return Err(err),
    };

    // Written in the chain's own order, so an interrupted pull cannot leave a
    // timestamp naming a snapshot the workspace does not have.
    let mut written = Vec::new();
    for role in &roles {
        let name = role.role.file_name();
        let bytes = captured
            .get(&name)
            .ok_or_else(|| Error::IncompleteRefresh(name.clone()))?;
        for published in published_names(role.role, role.version) {
            channel.write_metadata(&published, bytes)?;
            written.push(channel.metadata_dir().join(published));
        }
    }

    Ok(PullReport {
        roles,
        written,
        recovered,
    })
}

type Refreshed = (Vec<SignedRole>, BTreeMap<String, Vec<u8>>);

fn refresh_chain<R: Repository + 'static>(
    repo: R,
    root: &[u8],
    now: Timestamp,
) -> Result<Refreshed> {
    let verified = Verified::default();
    let captured = verified.share();
    let mut updater = Updater::new(repo, root)?.with_store(verified);
    pollster::block_on(updater.refresh(now))?;

    let trusted = updater.trusted();
    let roles = [RoleName::Targets, RoleName::Snapshot, RoleName::Timestamp]
        .into_iter()
        .map(|role| {
            let (version, expires) = match role {
                RoleName::Targets => trusted.targets().map(|r| (r.version, r.expires.clone())),
                RoleName::Snapshot => trusted.snapshot().map(|r| (r.version, r.expires.clone())),
                RoleName::Timestamp => trusted.timestamp().map(|r| (r.version, r.expires.clone())),
                RoleName::Root => None,
            }
            .ok_or_else(|| Error::IncompleteRefresh(role.file_name()))?;
            Ok(SignedRole {
                role,
                version,
                expires,
            })
        })
        .collect::<Result<Vec<_>>>()?;

    let captured = std::mem::take(&mut *captured.lock().unwrap_or_else(PoisonError::into_inner));
    Ok((roles, captured))
}

/// Wraps [`HttpChannel`] to observe whether `timestamp.json` returned 404,
/// avoiding brittle string matching on client transport errors.
struct TimestampTracker {
    inner: HttpChannel,
    missing: Arc<AtomicBool>,
}

impl Repository for TimestampTracker {
    fn fetch_metadata<'a>(&'a self, name: &'a str, max_length: u64) -> FetchFuture<'a> {
        let missing = Arc::clone(&self.missing);
        let is_timestamp = name == "timestamp.json";
        let fut = self.inner.fetch_metadata(name, max_length);
        Box::pin(async move {
            let result = fut.await;
            if is_timestamp && matches!(result, Ok(None)) {
                missing.store(true, Ordering::Relaxed);
            }
            result
        })
    }

    fn fetch_target<'a>(&'a self, path: &'a str, max_length: u64) -> FetchFuture<'a> {
        self.inner.fetch_target(path, max_length)
    }
}

/// Repository wrapper used during recovery: serves the exact staged bytes
/// fetched by asset ID when the client asks for `timestamp.json`, and
/// delegates every other role to [`HttpChannel`].
struct StagedTimestampRepo {
    inner: HttpChannel,
    staged_timestamp: Vec<u8>,
}

impl Repository for StagedTimestampRepo {
    fn fetch_metadata<'a>(&'a self, name: &'a str, max_length: u64) -> FetchFuture<'a> {
        if name == "timestamp.json" {
            let result = if self.staged_timestamp.len() as u64 > max_length {
                Err(sigstore_tuf::Error::Transport(format!(
                    "staged timestamp.json exceeds {max_length} bytes"
                )))
            } else {
                Ok(Some(self.staged_timestamp.clone()))
            };
            return Box::pin(async move { result });
        }
        self.inner.fetch_metadata(name, max_length)
    }

    fn fetch_target<'a>(&'a self, path: &'a str, max_length: u64) -> FetchFuture<'a> {
        self.inner.fetch_target(path, max_length)
    }
}

/// Metadata captured as the client accepts it.
///
/// `sigstore-tuf` writes each metadata file through its store only after
/// verifying it, so what lands here is the byte-exact set the pinned root
/// authenticates. It is a capture, not a cache: `load` never answers, so the
/// updater cannot seed its trusted set from anything but the network, and every
/// pull sees the channel as it is right now.
#[derive(Default)]
struct Verified(Captured);

type Captured = Arc<Mutex<BTreeMap<String, Vec<u8>>>>;

impl Verified {
    fn share(&self) -> Captured {
        Arc::clone(&self.0)
    }
}

impl MetadataStore for Verified {
    fn load(&self, _name: &str) -> Option<Vec<u8>> {
        None
    }

    fn store(&self, name: &str, bytes: &[u8]) -> sigstore_tuf::Result<()> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(name.to_string(), bytes.to_vec());
        Ok(())
    }
}
