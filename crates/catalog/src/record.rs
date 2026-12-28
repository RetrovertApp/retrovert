//! The catalog's persisted activation record.
//!
//! One JSON file naming the active generation, the one before it, and what
//! recently happened — activated, fell back, probe failed — so a boot can
//! re-probe what was running and diagnostics can read history without an
//! event channel. Writing it is best-effort: a record that cannot persist
//! costs the next boot its memory, never this session its playback.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// The record schema this build reads and writes.
const SCHEMA: u32 = 1;

/// How much history the record keeps, newest last.
const HISTORY_CAP: usize = 64;

/// What one activation attempt came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EventKind {
    /// The generation went live.
    Activated,
    /// The generation was refused and the previous one was reloaded.
    FellBack,
    /// The generation was refused and nothing could be reloaded over it.
    ProbeFailed,
    /// The generation's archives would not extract into a loadable tree.
    ExtractFailed,
}

/// One entry in the activation history.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Event {
    /// What happened.
    pub what: EventKind,
    /// The generation it happened to.
    pub generation: String,
    /// Why, when there is more to say than the kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// When, as Unix milliseconds.
    pub at_unix_ms: i64,
}

#[derive(Debug, Serialize, Deserialize)]
struct RecordFile {
    schema: u32,
    #[serde(default)]
    active: Option<String>,
    #[serde(default)]
    previous: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    attempting: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    refused: Vec<String>,
    #[serde(default)]
    history: Vec<Event>,
}

impl Default for RecordFile {
    fn default() -> Self {
        Self {
            schema: SCHEMA,
            active: None,
            previous: None,
            attempting: None,
            refused: Vec::new(),
            history: Vec::new(),
        }
    }
}

/// The record, loaded once and rewritten on every event.
pub(crate) struct ActivationLog {
    path: PathBuf,
    record: RecordFile,
}

impl ActivationLog {
    /// Load the record at `path`, starting fresh when it is missing or
    /// unreadable — a corrupt record must not brick the catalog.
    ///
    /// If a previous run crashed mid-swap (`attempting` is still set), that
    /// generation is promoted to `refused` so this boot will not crash-loop.
    pub(crate) fn load(path: PathBuf) -> Self {
        let record = Self::read_file(&path).unwrap_or_default();
        let mut log = Self { path, record };
        if let Some(crashed) = log.record.attempting.take() {
            log::warn!("catalog: previous run crashed while activating {crashed}; marking refused");
            log.mark_refused(&crashed);
            log.push(
                EventKind::ProbeFailed,
                &crashed,
                Some("process crashed during previous activation attempt".to_string()),
            );
        }
        log
    }

    /// Read the active generation id from `path` without mutating disk state.
    pub(crate) fn read_active(path: &Path) -> Option<String> {
        let record = Self::read_file(path)?;
        let active = record.active?;
        if record.refused.iter().any(|id| id == &active)
            || record.attempting.as_deref() == Some(active.as_str())
        {
            return None;
        }
        Some(active)
    }

    fn read_file(path: &Path) -> Option<RecordFile> {
        fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<RecordFile>(&bytes).ok())
            .filter(|record| record.schema == SCHEMA)
    }

    /// The generation recorded as active, which is what a boot re-probes.
    pub(crate) fn active(&self) -> Option<&str> {
        self.record.active.as_deref()
    }

    /// The generation active before the current one: the fallback pin.
    pub(crate) fn previous(&self) -> Option<&str> {
        self.record.previous.as_deref()
    }

    /// Whether `id` was previously refused (probe/extract failure or crash).
    pub(crate) fn is_refused(&self, id: &str) -> bool {
        self.record.refused.iter().any(|entry| entry == id)
    }

    /// The recorded history, oldest first.
    pub(crate) fn history(&self) -> &[Event] {
        &self.record.history
    }

    /// Persist a pre-swap marker before loading `id`, so a crash inside
    /// `dlopen` is detected and skipped on the next boot.
    pub(crate) fn begin_attempt(&mut self, id: &str) {
        self.record.attempting = Some(id.to_string());
        self.persist();
    }

    /// Record that `id` went live.
    pub(crate) fn activated(&mut self, id: &str) {
        self.record.attempting = None;
        self.record.refused.retain(|entry| entry != id);
        if self.record.active.as_deref() != Some(id) {
            let old = self.record.active.take();
            if old.as_deref().is_some_and(|prev| !self.is_refused(prev)) {
                self.record.previous = old;
            }
        }
        self.record.active = Some(id.to_string());
        self.push(EventKind::Activated, id, None);
    }

    /// Record that `refused` did not activate and `to` was reloaded.
    pub(crate) fn fell_back(&mut self, refused: &str, to: &str, detail: String) {
        self.record.attempting = None;
        self.push(
            EventKind::FellBack,
            refused,
            Some(format!("{detail}; reloaded {to}")),
        );
    }

    /// Record that `id` was refused with nothing reloaded over it.
    pub(crate) fn probe_failed(&mut self, id: &str, detail: String) {
        self.record.attempting = None;
        self.mark_refused(id);
        self.push(EventKind::ProbeFailed, id, Some(detail));
    }

    /// Record that `id` would not extract.
    pub(crate) fn extract_failed(&mut self, id: &str, detail: String) {
        self.record.attempting = None;
        self.mark_refused(id);
        self.push(EventKind::ExtractFailed, id, Some(detail));
    }

    fn mark_refused(&mut self, id: &str) {
        if !self.is_refused(id) {
            self.record.refused.push(id.to_string());
            if self.record.refused.len() > HISTORY_CAP {
                let excess = self.record.refused.len() - HISTORY_CAP;
                self.record.refused.drain(..excess);
            }
        }
    }

    fn push(&mut self, what: EventKind, generation: &str, detail: Option<String>) {
        self.record.history.push(Event {
            what,
            generation: generation.to_string(),
            detail,
            at_unix_ms: now_ms(),
        });
        if self.record.history.len() > HISTORY_CAP {
            let excess = self.record.history.len() - HISTORY_CAP;
            self.record.history.drain(..excess);
        }
        self.persist();
    }

    /// Write the record through a sibling and a rename, so a crash leaves the
    /// previous record rather than half of this one.
    fn persist(&self) {
        let staging = self.path.with_extension("json.next");
        let written = serde_json::to_vec_pretty(&self.record)
            .map_err(std::io::Error::other)
            .and_then(|bytes| fs::write(&staging, bytes))
            .and_then(|()| fs::rename(&staging, &self.path));
        if let Err(e) = written {
            log::warn!(
                "catalog: could not persist the activation record {}: {e}",
                self.path.display()
            );
        }
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
        })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn activation_moves_the_pins_and_survives_a_reload() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("activation.json");

        let mut log = ActivationLog::load(path.clone());
        log.activated("gen-a");
        log.activated("gen-b");
        log.fell_back("gen-c", "gen-b", "one library refused".to_string());

        let reloaded = ActivationLog::load(path);
        assert_eq!(reloaded.active(), Some("gen-b"));
        assert_eq!(reloaded.previous(), Some("gen-a"));
        let kinds: Vec<EventKind> = reloaded.history().iter().map(|event| event.what).collect();
        assert_eq!(
            kinds,
            vec![
                EventKind::Activated,
                EventKind::Activated,
                EventKind::FellBack
            ]
        );
    }

    #[test]
    fn re_activating_the_active_generation_keeps_the_previous_pin() {
        let dir = tempfile::tempdir().unwrap();
        let mut log = ActivationLog::load(dir.path().join("activation.json"));
        log.activated("gen-a");
        log.activated("gen-b");
        log.activated("gen-b");
        assert_eq!(log.previous(), Some("gen-a"));
    }

    #[test]
    fn a_corrupt_record_starts_fresh() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("activation.json");
        fs::write(&path, b"not json at all").unwrap();
        let log = ActivationLog::load(path);
        assert_eq!(log.active(), None);
        assert!(log.history().is_empty());
    }

    #[test]
    fn attempting_marker_on_load_marks_generation_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("activation.json");
        fs::write(
            &path,
            serde_json::json!({
                "schema": 1,
                "active": "gen-good",
                "attempting": "gen-crash"
            })
            .to_string(),
        )
        .unwrap();

        let log = ActivationLog::load(path.clone());
        assert!(log.is_refused("gen-crash"));
        assert!(!log.is_refused("gen-good"));
        assert_eq!(
            log.history()
                .last()
                .map(|e| (e.what, e.generation.as_str())),
            Some((EventKind::ProbeFailed, "gen-crash"))
        );

        let reloaded = ActivationLog::load(path);
        assert!(reloaded.is_refused("gen-crash"));
        assert_eq!(reloaded.history().len(), 1);
    }

    #[test]
    fn begin_attempt_persists_marker_and_outcomes_clear_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("activation.json");

        let mut log = ActivationLog::load(path.clone());
        log.begin_attempt("gen-crash");
        // Simulating a crash before any outcome: reloading marks it refused.
        let crashed = ActivationLog::load(path.clone());
        assert!(crashed.is_refused("gen-crash"));

        // Completing normally clears the attempting marker on disk.
        let mut log = ActivationLog::load(path.clone());
        log.begin_attempt("gen-ok");
        log.activated("gen-ok");
        let clean = ActivationLog::load(path);
        assert!(!clean.is_refused("gen-ok"));
        assert_eq!(clean.active(), Some("gen-ok"));
    }

    #[test]
    fn read_active_is_read_only_and_skips_refused_or_attempting() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("activation.json");

        let normal = serde_json::json!({ "schema": 1, "active": "gen-a" }).to_string();
        fs::write(&path, &normal).unwrap();
        assert_eq!(ActivationLog::read_active(&path).as_deref(), Some("gen-a"));
        assert_eq!(fs::read_to_string(&path).unwrap(), normal);

        let crashed = serde_json::json!({
            "schema": 1,
            "active": "gen-a",
            "attempting": "gen-a"
        })
        .to_string();
        fs::write(&path, &crashed).unwrap();
        assert_eq!(ActivationLog::read_active(&path), None);
        assert_eq!(fs::read_to_string(&path).unwrap(), crashed);

        let refused = serde_json::json!({
            "schema": 1,
            "active": "gen-a",
            "refused": ["gen-a"]
        })
        .to_string();
        fs::write(&path, &refused).unwrap();
        assert_eq!(ActivationLog::read_active(&path), None);
    }
}
