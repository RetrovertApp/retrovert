//! The one type a consumer holds, closing over everything the crate does.
//!
//! Configure it with an install root, the two directories it keeps state in, a
//! channel, and the root this binary trusts; then drive it from a frame loop.
//! Checking and applying run on a thread the updater owns, so neither
//! [`Updater::tick`] nor anything else here blocks the caller; what they are
//! doing is read back through [`Updater::poll`].
//!
//! The channel's swappable source, its clock, and the transfer queue stay
//! behind this type. A consumer configures them and never holds one.

mod config;
mod error;
mod schedule;
mod status;

#[cfg(test)]
mod driving;
#[cfg(test)]
mod round_trip;

use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use crate::Artifact;
use crate::apply::{Applier, Completions, Generation, InstallRoot};
use crate::channel::{Channel, TrustStore};
use crate::check::{CheckLog, Checker, Outcome, Plan, Record};
use crate::policy;
use crate::queue::{Config as QueueConfig, Priority, TransferQueue};
use crate::transport::{ArtifactDigest, Cache, Transport};

pub use crate::queue::WorkerHook;
pub use config::{ChannelConfig, UpdaterConfig, WorkerConfig};
pub use error::{Error, Result};
pub use status::{Phase, StatusSnapshot};

use schedule::Schedule;

/// Generations are published one level down, leaving the install root itself
/// to whatever else the consumer keeps there.
const GENERATIONS: &str = "generations";

/// Resolves a channel into installed generations, on its own threads.
#[derive(Debug)]
pub struct Updater {
    inner: Arc<Inner>,
    /// The check-or-apply thread, at most one at a time.
    job: Mutex<Option<JoinHandle<()>>>,
}

impl Updater {
    /// An updater following the channel `config` names.
    ///
    /// Both base URLs must be https, and the trust-state directory must not
    /// sit inside the cache directory: the floor it holds is only a floor for
    /// as long as no janitor is free to clear it.
    ///
    /// Nothing is fetched here: the first check runs on the first
    /// [`Updater::tick`] or [`Updater::check_now`].
    pub fn new(config: UpdaterConfig) -> Result<Self> {
        if !config.channel.artifact_base_url.starts_with("https://") {
            return Err(Error::Insecure(config.channel.artifact_base_url.clone()));
        }
        // Path-wise, not canonicalized — the directories need not exist yet.
        // This catches the configuration mistake, not a determined bypass.
        if config.trust_state_dir.starts_with(&config.cache_dir) {
            return Err(Error::TrustStateInCache {
                trust: config.trust_state_dir.clone(),
                cache: config.cache_dir.clone(),
            });
        }
        // Its own transport: the queue owns the one artifacts stream through,
        // and metadata is small, uncached, and unresumable. They share only the
        // cache directory, which is a path rather than state.
        let metadata = Arc::new(Transport::new(&config.cache_dir));
        let channel = Channel::https(
            &metadata,
            &config.channel.metadata_base_url,
            config.embedded_root.clone(),
            TrustStore::new(&config.trust_state_dir),
        )?;
        Ok(Self::over(config, channel))
    }

    fn over(config: UpdaterConfig, channel: Channel) -> Self {
        let queue = Arc::new(TransferQueue::with_config(
            Transport::new(&config.cache_dir),
            QueueConfig {
                workers: config.workers.count.get(),
                on_worker_start: config.workers.on_worker_start,
            },
        ));
        let install = InstallRoot::new(config.install_root.join(GENERATIONS));
        let applier = Applier::new(
            Arc::clone(&queue),
            install.clone(),
            &config.channel.artifact_base_url,
        );
        let checker = Checker::new(
            channel,
            config.target,
            Cache::new(&config.cache_dir),
            CheckLog::new(&config.trust_state_dir),
        )
        .with_install_root(install);

        let status = Status {
            last_check: checker.log().last().ok().flatten(),
            ..Status::default()
        };
        Self {
            inner: Arc::new(Inner {
                completions: applier.completions(),
                checker: Mutex::new(checker),
                applier,
                queue,
                cache: Cache::new(&config.cache_dir),
                auto_apply: config.auto_apply,
                cancelled: AtomicBool::new(false),
                schedule: Mutex::new(Schedule::new(config.check_interval)),
                status: Mutex::new(status),
            }),
            job: Mutex::new(None),
        }
    }

    /// Check the channel if the interval has passed, and report whether one
    /// started.
    ///
    /// Meant for a frame loop: calling it every frame costs a clock read and a
    /// comparison until a check is due.
    pub fn tick(&self) -> bool {
        let now = Instant::now();
        if !lock(&self.inner.schedule).due(now) {
            return false;
        }
        self.begin_check(now, Priority::Background)
    }

    /// Check the channel now, whatever the interval says, and report whether
    /// one started.
    ///
    /// For a user asking and for a consumer's first-run escalation. Returns
    /// `false` while a check or an apply is already running.
    pub fn check_now(&self, priority: Priority) -> bool {
        self.begin_check(Instant::now(), priority)
    }

    /// Acquire `plan` and publish it as a generation, and report whether the
    /// apply started.
    ///
    /// Returns `false` while a check or an apply is already running. The
    /// generation is offered through [`Updater::next_completed`] once it has
    /// been published in full.
    pub fn apply(&self, plan: &Plan, priority: Priority) -> bool {
        self.start(Job::Apply {
            plan: plan.clone(),
            priority,
        })
    }

    /// Acquire one artifact of release set `release_version` into the download
    /// cache, verified, and return its path. Blocks until it lands or fails.
    ///
    /// Unlike [`Updater::apply`] this publishes no generation, runs beside a
    /// check or an apply, and leaves the cache entry for the caller to
    /// [`Updater::evict_cached`] once it has taken the bytes. Concurrent
    /// transfers sharing a digest are serialized by the queue.
    pub fn fetch(
        &self,
        artifact: &Artifact,
        release_version: u64,
        priority: Priority,
    ) -> Result<PathBuf> {
        Ok(self
            .inner
            .applier
            .fetch(artifact, release_version, priority)?)
    }

    /// Pause every transfer in flight, keeping its partial file resumable.
    pub fn pause(&self) {
        self.inner.queue.pause_all();
    }

    /// Resume every transfer this updater paused.
    pub fn resume(&self) {
        self.inner.queue.resume_all();
    }

    /// Cancel the running job and every transfer in flight.
    ///
    /// Stops an in-flight check from auto-applying, stops an apply from
    /// queueing further transfers, and cancels queued transfers. The installed
    /// generation is not touched: a cancelled apply leaves the consumer on
    /// whatever it was already running.
    pub fn cancel(&self) {
        self.inner.cancelled.store(true, Ordering::Release);
        self.inner.queue.cancel_all();
    }

    /// Where the updater stands, as an owned snapshot.
    #[must_use]
    pub fn poll(&self) -> StatusSnapshot {
        let status = self.inner.status();
        StatusSnapshot {
            phase: status.phase,
            progress: self.inner.progress(&status),
            last_check: status.last_check.clone(),
            available: status.available.clone(),
            last_error: status.last_error.clone(),
        }
    }

    /// The next generation this updater has published and not yet reported.
    ///
    /// Once only per generation, so a consumer polling every frame acts on one
    /// exactly once. The record is this process's: a restart offers the
    /// generation it then applies again, which is what a consumer that has
    /// just started needs to hear.
    #[must_use]
    pub fn next_completed(&self) -> Option<Generation> {
        self.inner.completions.next_completed()
    }

    /// The ids of generations this updater has published and not yet offered
    /// through [`Updater::next_completed`].
    #[must_use]
    pub fn pending_completed_ids(&self) -> Vec<String> {
        self.inner.completions.pending_ids()
    }

    /// Every generation the install root holds, in no particular order.
    pub fn generations(&self) -> Result<Vec<Generation>> {
        Ok(self.inner.applier.install_root().generations()?)
    }

    /// Remove every generation but the ones `live` names, returning what was
    /// removed.
    ///
    /// Which generations are live is the consumer's: this crate publishes them
    /// and never decides when one stops being used. Generations currently
    /// being published or waiting in [`Updater::next_completed`] are always
    /// kept so retention cannot delete an unreported completion.
    pub fn retain(&self, live: &[String]) -> Result<Vec<String>> {
        Ok(self
            .inner
            .applier
            .install_root()
            .retain_where(live, |id| self.inner.completions.is_pending(id))?)
    }

    /// The directory generations are published into.
    #[must_use]
    pub fn generations_dir(&self) -> &Path {
        self.inner.applier.install_root().root()
    }

    /// Drop the cached download for `sha256`, reporting whether one went.
    ///
    /// For a consumer's janitor once a generation has published: the
    /// generation holds its own verified copy, so the cache entry only pays
    /// for a re-apply of the same set. Only complete entries are dropped — a
    /// partial one is a transfer's resume state, not a leftover.
    pub fn evict_cached(&self, sha256: &str) -> bool {
        let Ok(digest) = ArtifactDigest::from_hex(sha256) else {
            return false;
        };
        if !self.inner.cache.is_complete(&digest) {
            return false;
        }
        self.inner.cache.evict(&digest);
        true
    }

    #[cfg(test)]
    fn run_panicking_job(&self) -> bool {
        self.start(Job::Panic)
    }

    fn begin_check(&self, now: Instant, priority: Priority) -> bool {
        if !self.start(Job::Check { priority }) {
            return false;
        }
        lock(&self.inner.schedule).attempted(now);
        true
    }

    /// Put `job` on the updater's thread, unless one is already running.
    fn start(&self, job: Job) -> bool {
        let mut handle = lock(&self.job);
        {
            let mut status = self.inner.status();
            if status.phase != Phase::Idle {
                return false;
            }
            self.inner.cancelled.store(false, Ordering::Release);
            status.phase = job.phase();
        }
        // The previous job set Idle as its last act, so this joins a thread
        // that is already on its way out.
        if let Some(finished) = handle.take() {
            let _ = finished.join();
        }

        let inner = Arc::clone(&self.inner);
        match thread::Builder::new()
            .name("retrovert-updater".to_string())
            .spawn(move || inner.run(job))
        {
            Ok(spawned) => {
                *handle = Some(spawned);
                true
            }
            Err(e) => {
                let mut status = self.inner.status();
                status.phase = Phase::Idle;
                status.last_error = Some(e.to_string());
                false
            }
        }
    }
}

impl Drop for Updater {
    /// Cancel what is in flight and wait the updater's thread out.
    ///
    /// A check already talking to the host is not interruptible; it is bounded
    /// by the transport's own timeout.
    fn drop(&mut self) {
        self.cancel();
        if let Some(handle) = lock(&self.job).take() {
            let _ = handle.join();
        }
    }
}

/// What the updater's thread was asked to do.
enum Job {
    Check {
        priority: Priority,
    },
    Apply {
        plan: Plan,
        priority: Priority,
    },
    /// Stands in for a job that unwinds, so the suite can prove the thread's
    /// panic guard.
    #[cfg(test)]
    Panic,
}

impl Job {
    fn phase(&self) -> Phase {
        match self {
            Self::Check { .. } => Phase::Checking,
            Self::Apply { .. } => Phase::Applying,
            #[cfg(test)]
            Self::Panic => Phase::Checking,
        }
    }
}

/// Everything the caller and the updater's thread share.
struct Inner {
    checker: Mutex<Checker>,
    applier: Applier,
    completions: Completions,
    queue: Arc<TransferQueue>,
    cache: Cache,
    auto_apply: bool,
    cancelled: AtomicBool,
    schedule: Mutex<Schedule>,
    status: Mutex<Status>,
}

impl std::fmt::Debug for Inner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Updater")
            .field("applier", &self.applier)
            .field("auto_apply", &self.auto_apply)
            .finish_non_exhaustive()
    }
}

/// What a poll reads and the updater's thread writes.
#[derive(Debug, Default)]
struct Status {
    phase: Phase,
    /// The plan being acquired, and so what progress is measured against.
    applying: Option<Plan>,
    available: Option<Plan>,
    last_check: Option<Record>,
    last_error: Option<String>,
    /// The generation this updater has published in this process, which is
    /// what a check is answered against. Absent after a restart, so the first
    /// check offers a plan the apply then resolves without fetching anything.
    installed: Option<String>,
}

impl Inner {
    /// Run one job and settle the phase, whether or not the job unwinds.
    ///
    /// A panic that escaped here would leave the phase reading Checking or
    /// Applying with no thread behind it, and every later tick would refuse to
    /// start against a job that is never coming back.
    fn run(&self, job: Job) {
        let ran = panic::catch_unwind(AssertUnwindSafe(|| match job {
            Job::Check { priority } => self.run_check(priority),
            Job::Apply { plan, priority } => self.run_apply(&plan, priority),
            #[cfg(test)]
            Job::Panic => panic!("a job that panics"),
        }));

        let mut status = self.status();
        if ran.is_err() {
            status.applying = None;
            status.last_error = Some("the check or apply panicked".to_string());
        }
        status.phase = Phase::Idle;
    }

    fn run_check(&self, priority: Priority) {
        if self.cancelled.load(Ordering::Acquire) {
            return;
        }
        let installed = self.status().installed.clone();
        let outcome = lock(&self.checker).check(installed.as_deref());
        let last_check = lock(&self.checker).log().last().ok().flatten();

        {
            let mut status = self.status();
            status.last_check = last_check;
            match &outcome {
                Ok(Outcome::UpdateAvailable(plan)) => {
                    status.available = Some(plan.clone());
                    status.last_error = None;
                }
                Ok(Outcome::UpToDate { generation_id }) => {
                    status.available = None;
                    status.last_error = None;
                    status.installed = Some(generation_id.clone());
                }
                // A skip is not an error: the record carries it, and whatever
                // last went wrong is still the last thing that did.
                Ok(Outcome::Skipped(_)) => {}
                Err(e) => status.last_error = Some(e.to_string()),
            }
        }

        // A skipped check counts against the schedule as a failure: it means
        // the network could not be asked the time, and backing off is the whole
        // point of a backoff while offline.
        let mut schedule = lock(&self.schedule);
        if matches!(
            outcome,
            Ok(Outcome::UpToDate { .. } | Outcome::UpdateAvailable(_))
        ) {
            schedule.succeeded();
        } else {
            schedule.failed();
        }
        drop(schedule);

        if self.auto_apply && !self.cancelled.load(Ordering::Acquire) {
            if let Ok(Outcome::UpdateAvailable(plan)) = &outcome {
                self.run_apply(plan, priority);
            }
        }
    }

    fn run_apply(&self, plan: &Plan, priority: Priority) {
        {
            let mut status = self.status();
            status.phase = Phase::Applying;
            status.applying = Some(plan.clone());
        }
        let applied = self
            .applier
            .apply_cancellable(plan, priority, &self.cancelled);

        let mut status = self.status();
        status.applying = None;
        match applied {
            Ok(generation) => {
                if status
                    .available
                    .as_ref()
                    .is_some_and(|offered| offered.generation_id == plan.generation_id)
                {
                    status.available = None;
                }
                status.installed = Some(generation.id().to_string());
                status.last_error = None;
            }
            Err(e) => status.last_error = Some(e.to_string()),
        }
    }

    /// How much of the plan in flight is already on disk, as a fraction of
    /// what it weighs.
    ///
    /// Accounts for verified artifacts already placed into the target
    /// generation (including locally reused artifacts copied from an installed
    /// generation) and complete or partial entries in the download cache.
    fn progress(&self, status: &Status) -> f32 {
        let Some(plan) = status.applying.as_ref() else {
            return 0.0;
        };
        let generation_dir = self.applier.install_root().dir_of(&plan.generation_id);
        let mut acquired = 0u64;
        for artifact in &plan.artifacts {
            acquired = acquired.saturating_add(self.acquired_bytes(&generation_dir, artifact));
        }
        policy::progress(as_i64(acquired), as_i64(plan.total_bytes))
    }

    fn acquired_bytes(&self, generation_dir: &Path, artifact: &Artifact) -> u64 {
        if std::fs::metadata(generation_dir.join(&artifact.path))
            .is_ok_and(|meta| meta.is_file() && meta.len() == artifact.size)
        {
            return artifact.size;
        }
        let Ok(digest) = ArtifactDigest::from_hex(&artifact.sha256) else {
            return 0;
        };
        // A partial entry can hold more than the manifest named — the transfer
        // is refused for it later — so clamp to `artifact.size`. A complete
        // cache entry has length `artifact.size` and hits the same check.
        std::fs::metadata(self.cache.path_for(&digest))
            .map_or(0, |entry| entry.len().min(artifact.size))
    }

    fn status(&self) -> MutexGuard<'_, Status> {
        lock(&self.status)
    }
}

/// A prior panic left this state usable, so recover rather than propagate.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn as_i64(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}
