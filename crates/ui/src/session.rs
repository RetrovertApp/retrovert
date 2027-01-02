//! Message-passing session bridge connecting `retrovert-messages` views to [`AudioSession`].

use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::num::NonZeroU64;
use std::path::PathBuf;
use std::ptr;

use msg::{Builder, Message};
use retrovert_messages::{
    CatalogPhase as MsgCatalogPhase, CatalogUpdated, CheckCatalogUpdates, OpenTrack, PlaybackState,
    PlaybackStatus, RequestStatus, RequestViz, Seek, SetVolume, Stop, TogglePause, VizFrame,
};
use retrovert_present::ScopeTrace;
use retrovert_view_api::ffi::{RvMessage, RvSession};
use retrovert_view_api::{Queue, View, ViewSession, cast};

use crate::model::VoiceState;
use crate::player_session::{
    AudioSession, CatalogPhase, CatalogStatus, SharedAudioFrame, WorkerStatus,
};

const MAX_VIEW_COMMANDS_PER_FRAME: usize = 256;
const MAX_VIEW_COMMAND_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
struct PlaybackSnapshot {
    status: WorkerStatus,
    position_ms: i64,
    duration_ms: i64,
    subsong: u16,
    subsong_count: u16,
    order: u8,
    pattern: u8,
    row: u32,
    error: Option<String>,
}

impl PlaybackSnapshot {
    fn from_frame(frame: &SharedAudioFrame) -> Self {
        Self {
            status: frame.status,
            position_ms: frame.position_ms,
            duration_ms: frame.duration_ms,
            subsong: frame.subsong,
            subsong_count: frame.subsong_count,
            order: frame.order,
            pattern: frame.pattern,
            row: frame.row,
            error: frame.error.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CatalogSnapshot {
    store_enabled: bool,
    active_generation: Option<String>,
    pending_generation: Option<String>,
    phase: CatalogPhase,
    progress_bits: u32,
    loaded_plugins: usize,
    last_error: Option<String>,
}

impl CatalogSnapshot {
    fn from_status(status: &CatalogStatus) -> Self {
        Self {
            store_enabled: status.store_enabled,
            active_generation: status.active_generation.clone(),
            pending_generation: status.pending_generation.clone(),
            phase: status.phase,
            progress_bits: status.progress.to_bits(),
            loaded_plugins: status.loaded_plugins,
            last_error: status.last_error.clone(),
        }
    }
}

/// Retained `latest` and per-frame event store for Retrovert UI view plugins.
#[derive(Default)]
pub struct SessionBridge {
    latest: HashMap<u64, Builder>,
    frame_events: HashSet<u64>,
    outbound: Queue,
    pending_commands: Vec<SessionCommand>,
    viz_requested: bool,
    viz_samples: Vec<f32>,
    last_playback: Option<PlaybackSnapshot>,
    last_catalog: Option<CatalogSnapshot>,
}

/// Decoded outbound command emitted by a UI view during [`SessionBridge::run_view`].
#[derive(Debug, Clone, PartialEq)]
pub enum SessionCommand {
    /// Requests opening and mounting a track path at zero-based `subsong`.
    OpenTrack {
        /// Caller correlation id.
        req_id: u64,
        /// Track filesystem path.
        path: PathBuf,
        /// Zero-based subsong index.
        subsong: u16,
    },
    /// Toggles playback pause/resume (or starts the selected track when stopped).
    TogglePause,
    /// Stops playback and resets the playhead.
    Stop,
    /// Seeks to `position_ms`.
    Seek(i64),
    /// Sets master gain in `0.0..=1.0`.
    SetVolume(f32),
    /// Triggers a plugin catalog update check.
    CheckCatalogUpdates,
}

impl SessionBridge {
    /// Creates an empty session bridge.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Stores a serialized event payload as the latest occurrence of `M` for this frame.
    pub fn publish<M: Message>(&mut self, fill: impl FnOnce(&mut Builder)) {
        let id = M::message().id;
        let entry = self.latest.entry(id).or_default();
        entry.clear();
        fill(entry);
        self.frame_events.insert(id);
    }

    /// Returns the raw serialized bytes of the latest event matching `id`.
    #[must_use]
    pub fn latest_raw(&self, id: u64) -> Option<&[u8]> {
        self.latest.get(&id).map(Builder::as_bytes)
    }

    /// Returns `true` if any view sent [`RequestViz`] during the current frame.
    #[must_use]
    pub fn viz_demanded(&self) -> bool {
        self.viz_requested
    }

    /// Returns and clears the coalesced [`RequestViz`] lease accumulated from views.
    fn take_viz_demand(&mut self) -> bool {
        std::mem::take(&mut self.viz_requested)
    }

    /// Removes any retained [`VizFrame`] event from `latest` and `frame_events`.
    fn clear_viz(&mut self) {
        let viz_id = VizFrame::message().id;
        self.latest.remove(&viz_id);
        self.frame_events.remove(&viz_id);
    }

    /// Clears retained [`VizFrame`] data, per-frame events, and pending [`RequestViz`] demand
    /// while an asynchronous track mount is still in flight so stale state cannot leak.
    pub fn reset_viz_for_mount(&mut self) {
        let _ = self.take_viz_demand();
        self.clear_viz();
        self.frame_events.clear();
    }

    /// Syncs playback and catalog status, and encodes `VizFrame` once (reusing a scratch buffer)
    /// only if at least one view sent [`RequestViz`] during the previous frame.
    ///
    /// Returns `true` when `RequestViz` demand was active for this frame.
    #[must_use]
    pub fn sync_for_demand(&mut self, frame: &SharedAudioFrame) -> bool {
        let demanded = self.take_viz_demand();
        self.sync_status_from_audio(frame);
        if demanded {
            self.sync_viz_from_audio(frame);
        } else {
            self.clear_viz();
        }
        demanded
    }

    /// Syncs demo-mode status and publishes `voices` into `VizFrame` (even when paused or idle)
    /// only if at least one view sent [`RequestViz`] during the previous frame.
    #[must_use]
    pub fn sync_demo_for_demand(
        &mut self,
        frame: &SharedAudioFrame,
        voices: &[VoiceState],
    ) -> bool {
        let demanded = self.take_viz_demand();
        self.sync_status_from_audio(frame);
        if demanded && !voices.is_empty() {
            self.encode_viz_channels(
                frame.position_ms,
                frame.order,
                frame.pattern,
                frame.row,
                voices.len(),
                |idx| {
                    let voice = &voices[idx];
                    (voice.label.as_str(), voice.peak, Some(&voice.trace))
                },
            );
        } else {
            self.clear_viz();
        }
        demanded
    }

    /// Translates only playback and catalog status from `frame`, skipping `VizFrame` encoding.
    pub fn sync_status_from_audio(&mut self, frame: &SharedAudioFrame) {
        self.frame_events.clear();
        self.sync_status_fields(frame);
    }

    /// Translates the current [`SharedAudioFrame`] into retained `rv.pdm` events.
    pub fn sync_from_audio(&mut self, frame: &SharedAudioFrame) {
        self.frame_events.clear();
        self.sync_status_fields(frame);
        self.sync_viz_from_audio(frame);
    }

    fn encode_viz_channels<'a>(
        &mut self,
        position_ms: i64,
        order: u8,
        pattern: u8,
        row: u32,
        count: usize,
        mut channel_at: impl FnMut(usize) -> (&'a str, f32, Option<&'a ScopeTrace>),
    ) {
        let viz_id = VizFrame::message().id;
        let entry = self.latest.entry(viz_id).or_default();
        entry.clear();
        let samples = &mut self.viz_samples;
        let mut vf = VizFrame::write(entry);
        vf.position_ms(position_ms)
            .order(order)
            .pattern(pattern)
            .row(row);
        vf.channels(count, |idx, mut ch| {
            let (name, peak, trace) = channel_at(idx);
            samples.clear();
            if let Some(trace) = trace {
                samples.extend(trace.points().iter().map(|p| p.y));
            }
            ch.name(name).peak(peak).samples(samples);
        });
        self.frame_events.insert(viz_id);
    }

    fn sync_viz_from_audio(&mut self, frame: &SharedAudioFrame) {
        if frame.has_viz_snapshot
            && !frame.traces.is_empty()
            && matches!(frame.status, WorkerStatus::Playing | WorkerStatus::Paused)
        {
            self.encode_viz_channels(
                frame.position_ms,
                frame.order,
                frame.pattern,
                frame.row,
                frame.traces.len(),
                |idx| {
                    let name = frame.channel_names.get(idx).map_or("", String::as_str);
                    let peak = frame.peaks.get(idx).copied().unwrap_or(0.0);
                    (name, peak, frame.traces.get(idx))
                },
            );
        } else {
            self.clear_viz();
        }
    }

    fn sync_status_fields(&mut self, frame: &SharedAudioFrame) {
        let playback = PlaybackSnapshot::from_frame(frame);
        if self.last_playback.as_ref() != Some(&playback) {
            self.last_playback = Some(playback);
            let state = match frame.status {
                WorkerStatus::Idle => PlaybackState::Idle,
                WorkerStatus::Playing => PlaybackState::Playing,
                WorkerStatus::Paused => PlaybackState::Paused,
                WorkerStatus::Finished => PlaybackState::Finished,
                WorkerStatus::Error => PlaybackState::Error,
            };
            let err = frame.error.as_deref().unwrap_or("");
            self.publish::<PlaybackStatus>(|b| {
                PlaybackStatus::write(b)
                    .state(state)
                    .position_ms(frame.position_ms)
                    .duration_ms(frame.duration_ms)
                    .subsong(frame.subsong)
                    .subsong_count(frame.subsong_count)
                    .order(frame.order)
                    .pattern(frame.pattern)
                    .row(frame.row)
                    .error(err);
            });
        }

        let catalog = CatalogSnapshot::from_status(&frame.catalog);
        if self.last_catalog.as_ref() != Some(&catalog) {
            self.last_catalog = Some(catalog);
            let phase = match frame.catalog.phase {
                CatalogPhase::Idle => MsgCatalogPhase::Idle,
                CatalogPhase::Checking => MsgCatalogPhase::Checking,
                CatalogPhase::Applying => MsgCatalogPhase::Applying,
            };
            let active = frame.catalog.active_generation.as_deref().unwrap_or("");
            let pending = frame.catalog.pending_generation.as_deref().unwrap_or("");
            let err = frame.catalog.last_error.as_deref().unwrap_or("");
            let loaded = u32::try_from(frame.catalog.loaded_plugins).unwrap_or(u32::MAX);
            self.publish::<CatalogUpdated>(|b| {
                CatalogUpdated::write(b)
                    .store_enabled(frame.catalog.store_enabled)
                    .active_generation(active)
                    .pending_generation(pending)
                    .phase(phase)
                    .progress(frame.catalog.progress)
                    .loaded_plugins(loaded)
                    .last_error(err);
            });
        }
    }

    /// Runs a single frame of `view` against the retained events and collects outbound commands.
    ///
    /// # Safety
    /// - Every [`retrovert_view_api::ServiceHandle`] held by `view` must have been acquired from
    ///   a live host service registry bound to `owner_id`, whose vtables remain valid for the
    ///   duration of this call on the UI thread.
    /// - Must not be called re-entrantly for the same `view`.
    pub unsafe fn run_view<V: View>(&mut self, view: &mut V, owner_id: NonZeroU64) {
        // SAFETY: caller upholds the view/service-handle lifetime and ownership invariants.
        unsafe { self.run_with_bridge(owner_id, |session| view.update(session)) };
    }

    /// Notifies `view` that one or more settings changed.
    ///
    /// # Safety
    /// Same safety preconditions as [`Self::run_view`].
    pub unsafe fn notify_settings_updated<V: View>(&mut self, view: &mut V, owner_id: NonZeroU64) {
        // SAFETY: caller upholds the view/service-handle lifetime and ownership invariants.
        unsafe { self.run_with_bridge(owner_id, |session| view.settings_updated(session)) };
    }

    /// # Safety
    /// Caller guarantees any service handles borrowed from the yielded [`ViewSession`] belong to
    /// a live host service registry bound to `owner_id` on the UI thread.
    unsafe fn run_with_bridge(&mut self, owner_id: NonZeroU64, body: impl FnOnce(&ViewSession<'_>)) {
        self.outbound.clear();
        let mut bridge = ViewBridge {
            latest: &self.latest,
            frame_events: &self.frame_events,
            outbound: &mut self.outbound,
            outbound_bytes: 0,
            overflow: false,
        };
        let raw_session = RvSession {
            ctx: (&raw mut bridge).cast(),
            latest: Some(bridge_latest),
            send: Some(bridge_send),
            event_at: Some(bridge_event_at),
        };
        // SAFETY: `raw_session` and `bridge` stay live and exclusively accessed on the UI thread
        // for the duration of `body`.
        let session = unsafe { ViewSession::from_raw(&raw_session, owner_id) };
        body(&session);

        if bridge.overflow {
            log::warn!(
                "view outbound command queue exceeded per-frame limit; dropping extra commands"
            );
        }
        self.decode_outbound();
    }

    /// Drains decoded outbound view commands so the host can route them through UI/audio state.
    pub fn drain_commands(&mut self) -> Vec<SessionCommand> {
        std::mem::take(&mut self.pending_commands)
    }

    /// Drains decoded outbound view commands into `audio`.
    pub fn flush_to_audio(&mut self, audio: &AudioSession) {
        for cmd in self.drain_commands() {
            match cmd {
                SessionCommand::OpenTrack {
                    req_id,
                    path,
                    subsong,
                } => audio.open(req_id, path, subsong),
                SessionCommand::TogglePause => audio.toggle_pause(),
                SessionCommand::Stop => audio.stop(),
                SessionCommand::Seek(ms) => audio.seek_ms(ms),
                SessionCommand::SetVolume(gain) => audio.set_volume(gain),
                SessionCommand::CheckCatalogUpdates => audio.check_plugin_updates(),
            }
        }
    }

    fn decode_outbound(&mut self) {
        let mut rejected_count = 0usize;
        let mut first_rejected_id = 0u64;
        for (id, bytes) in self.outbound.iter() {
            if let Some(cmd) = cast::<OpenTrack>(id, bytes) {
                self.pending_commands.push(SessionCommand::OpenTrack {
                    req_id: cmd.req_id(),
                    path: PathBuf::from(cmd.path()),
                    subsong: cmd.subsong(),
                });
            } else if cast::<TogglePause>(id, bytes).is_some() {
                self.pending_commands.push(SessionCommand::TogglePause);
            } else if cast::<Stop>(id, bytes).is_some() {
                self.pending_commands.push(SessionCommand::Stop);
            } else if let Some(cmd) = cast::<Seek>(id, bytes) {
                self.pending_commands
                    .push(SessionCommand::Seek(cmd.position_ms()));
            } else if let Some(cmd) = cast::<SetVolume>(id, bytes) {
                self.pending_commands
                    .push(SessionCommand::SetVolume(cmd.gain()));
            } else if cast::<CheckCatalogUpdates>(id, bytes).is_some() {
                self.pending_commands
                    .push(SessionCommand::CheckCatalogUpdates);
            } else if cast::<RequestStatus>(id, bytes).is_some() {
                self.last_playback = None;
                self.last_catalog = None;
            } else if cast::<RequestViz>(id, bytes).is_some() {
                self.viz_requested = true;
            } else {
                if rejected_count == 0 {
                    first_rejected_id = id;
                }
                rejected_count += 1;
            }
        }
        if rejected_count > 0 {
            log::warn!(
                "dropping {rejected_count} unknown or malformed outbound view command(s) (first id={first_rejected_id:#x})"
            );
        }
        self.outbound.clear();
    }
}

struct ViewBridge<'a> {
    latest: &'a HashMap<u64, Builder>,
    frame_events: &'a HashSet<u64>,
    outbound: &'a mut Queue,
    outbound_bytes: usize,
    overflow: bool,
}

fn empty_message(id: u64) -> RvMessage {
    RvMessage {
        id,
        data: ptr::null(),
        len: 0,
    }
}

unsafe extern "C" fn bridge_latest(ctx: *mut c_void, id: u64) -> RvMessage {
    let ptr = ctx.cast::<ViewBridge<'_>>();
    if ptr.is_null() || !ptr.is_aligned() {
        return empty_message(id);
    }
    // SAFETY: `ctx` points to the live `ViewBridge` for the duration of `run_view`.
    let bridge = unsafe { &*ptr };
    match bridge.latest.get(&id) {
        Some(builder) => {
            let bytes = builder.as_bytes();
            RvMessage {
                id,
                data: bytes.as_ptr(),
                len: bytes.len() as u64,
            }
        }
        None => empty_message(id),
    }
}

unsafe extern "C" fn bridge_event_at(ctx: *mut c_void, id: u64, index: u64) -> RvMessage {
    if index != 0 {
        return empty_message(id);
    }
    let ptr = ctx.cast::<ViewBridge<'_>>();
    if ptr.is_null() || !ptr.is_aligned() {
        return empty_message(id);
    }
    // SAFETY: `ctx` points to the live `ViewBridge` for the duration of `run_view`.
    let bridge = unsafe { &*ptr };
    if !bridge.frame_events.contains(&id) {
        return empty_message(id);
    }
    // SAFETY: forwards to `bridge_latest` with identical preconditions.
    unsafe { bridge_latest(ctx, id) }
}

unsafe extern "C" fn bridge_send(ctx: *mut c_void, id: u64, data: *const u8, len: u64) {
    let ptr = ctx.cast::<ViewBridge<'_>>();
    if ptr.is_null() || !ptr.is_aligned() {
        return;
    }
    // SAFETY: `ctx` points to the live `ViewBridge` for the duration of `run_view`.
    let bridge = unsafe { &mut *ptr };
    if bridge.overflow || bridge.outbound.len() >= MAX_VIEW_COMMANDS_PER_FRAME {
        bridge.overflow = true;
        return;
    }
    let Ok(byte_len) = usize::try_from(len) else {
        bridge.overflow = true;
        return;
    };
    let Some(new_total) = bridge.outbound_bytes.checked_add(byte_len) else {
        bridge.overflow = true;
        return;
    };
    if new_total > MAX_VIEW_COMMAND_BYTES || (byte_len > 0 && data.is_null()) {
        bridge.overflow = true;
        return;
    }
    let bytes = if byte_len == 0 {
        &[]
    } else {
        // SAFETY: caller guarantees `data` points to `byte_len` readable bytes for this call.
        unsafe { std::slice::from_raw_parts(data, byte_len) }
    };
    bridge.outbound.push_raw(id, bytes);
    bridge.outbound_bytes = new_total;
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestView {
        saw_playing: bool,
    }

    impl View for TestView {
        fn update(&mut self, session: &ViewSession<'_>) {
            if let Some(status) = session.latest::<PlaybackStatus>() {
                self.saw_playing = status.state() == PlaybackState::Playing;
                if self.saw_playing {
                    session.send::<TogglePause>(|b| {
                        TogglePause::write(b);
                    });
                    session.send::<Seek>(|b| {
                        Seek::write(b).position_ms(4_000);
                    });
                }
            }
        }
    }

    #[test]
    fn session_bridge_roundtrips_events_and_commands() {
        let mut session = SessionBridge::new();
        let frame = SharedAudioFrame {
            status: WorkerStatus::Playing,
            position_ms: 1_200,
            duration_ms: 90_000,
            ..SharedAudioFrame::default()
        };
        session.sync_from_audio(&frame);

        let mut view = TestView { saw_playing: false };
        let Some(owner) = NonZeroU64::new(1) else {
            panic!("NonZeroU64::new(1) failed");
        };
        // SAFETY: test view holds no host service handles.
        unsafe { session.run_view(&mut view, owner) };
        assert!(view.saw_playing);
        assert_eq!(
            session.pending_commands,
            vec![SessionCommand::TogglePause, SessionCommand::Seek(4_000)]
        );
    }

    #[test]
    fn sync_from_audio_republishes_changed_error_position_and_catalog_fields() {
        let mut session = SessionBridge::new();
        let mut frame = SharedAudioFrame {
            status: WorkerStatus::Error,
            error: Some("first error".to_owned()),
            catalog: CatalogStatus {
                phase: CatalogPhase::Applying,
                progress: 0.25,
                loaded_plugins: 2,
                ..CatalogStatus::default()
            },
            ..SharedAudioFrame::default()
        };
        session.sync_from_audio(&frame);

        let err1 = cast::<PlaybackStatus>(
            PlaybackStatus::message().id,
            session
                .latest_raw(PlaybackStatus::message().id)
                .unwrap_or(&[]),
        )
        .map(|s| s.error().to_owned());
        assert_eq!(err1.as_deref(), Some("first error"));

        frame.error = Some("second error".to_owned());
        frame.row = 42;
        frame.catalog.progress = 0.75;
        frame.catalog.loaded_plugins = 5;
        session.sync_from_audio(&frame);

        let status = cast::<PlaybackStatus>(
            PlaybackStatus::message().id,
            session
                .latest_raw(PlaybackStatus::message().id)
                .unwrap_or(&[]),
        );
        assert_eq!(
            status
                .as_ref()
                .map(retrovert_messages::PlaybackStatusView::error),
            Some("second error")
        );
        assert_eq!(
            status
                .as_ref()
                .map(retrovert_messages::PlaybackStatusView::row),
            Some(42)
        );

        let catalog = cast::<CatalogUpdated>(
            CatalogUpdated::message().id,
            session
                .latest_raw(CatalogUpdated::message().id)
                .unwrap_or(&[]),
        );
        assert_eq!(
            catalog
                .as_ref()
                .map(retrovert_messages::CatalogUpdatedView::loaded_plugins),
            Some(5)
        );
        assert!(
            catalog
                .as_ref()
                .is_some_and(|c| (c.progress() - 0.75).abs() < f32::EPSILON)
        );
    }

    #[test]
    fn sync_from_audio_retains_viz_when_paused_and_clears_otherwise() {
        let mut session = SessionBridge::new();
        let mut trace = ScopeTrace::new(4);
        trace.fill(&[0.5, -0.5]);
        let mut frame = SharedAudioFrame {
            status: WorkerStatus::Playing,
            has_viz_snapshot: true,
            traces: vec![trace],
            channel_names: vec!["CH1".to_owned()],
            peaks: vec![0.5],
            ..SharedAudioFrame::default()
        };
        session.sync_from_audio(&frame);
        assert!(session.latest_raw(VizFrame::message().id).is_some());

        frame.status = WorkerStatus::Paused;
        session.sync_from_audio(&frame);
        assert!(session.latest_raw(VizFrame::message().id).is_some());

        frame.has_viz_snapshot = false;
        session.sync_from_audio(&frame);
        assert!(session.latest_raw(VizFrame::message().id).is_none());

        frame.has_viz_snapshot = true;
        for status in [
            WorkerStatus::Idle,
            WorkerStatus::Finished,
            WorkerStatus::Error,
        ] {
            frame.status = status;
            session.sync_from_audio(&frame);
            assert!(session.latest_raw(VizFrame::message().id).is_none());
        }
    }

    #[test]
    fn sync_demo_for_demand_publishes_when_paused_or_idle_and_resets_on_mount() {
        struct RequestOnly;
        impl View for RequestOnly {
            fn update(&mut self, session: &ViewSession<'_>) {
                session.send::<RequestViz>(|b| {
                    RequestViz::write(b);
                });
            }
        }
        struct EventProbe {
            saw_status_event: bool,
            saw_catalog_event: bool,
        }
        impl View for EventProbe {
            fn update(&mut self, session: &ViewSession<'_>) {
                self.saw_status_event = session.event_at::<PlaybackStatus>(0).is_some();
                self.saw_catalog_event = session.event_at::<CatalogUpdated>(0).is_some();
            }
        }

        let mut trace = ScopeTrace::new(4);
        trace.fill(&[0.25, -0.75]);
        let voices = vec![VoiceState {
            index: 0,
            label: "Pulse".to_owned(),
            peak: 0.72,
            trace,
        }];
        let frame = SharedAudioFrame {
            status: WorkerStatus::Idle,
            ..SharedAudioFrame::default()
        };
        let owner = NonZeroU64::new(1).unwrap_or(NonZeroU64::MIN);
        let mut session = SessionBridge::new();

        // Without demand, demo VizFrame is not published.
        assert!(!session.sync_demo_for_demand(&frame, &voices));
        assert!(session.latest_raw(VizFrame::message().id).is_none());

        // With demand, idle/paused demo frame publishes voice traces and peaks.
        // SAFETY: test view holds no host service handles.
        unsafe { session.run_view(&mut RequestOnly, owner) };
        assert!(session.viz_demanded());
        assert!(session.sync_demo_for_demand(&frame, &voices));
        let raw = session
            .latest_raw(VizFrame::message().id)
            .unwrap_or_default();
        let vf = cast::<VizFrame>(VizFrame::message().id, raw);
        assert_eq!(
            vf.as_ref().map(|v| v.channels().len()),
            Some(1),
            "demo VizFrame should carry 1 voice channel"
        );
        let ch = vf.as_ref().and_then(|v| v.channels().get(0));
        assert_eq!(
            ch.as_ref().map(retrovert_messages::ScopeChannelView::name),
            Some("Pulse")
        );
        assert_eq!(
            ch.as_ref().map(retrovert_messages::ScopeChannelView::peak),
            Some(0.72)
        );
        assert_eq!(ch.as_ref().map(|c| c.samples().get(1)), Some(Some(-0.75)));

        // Pending demand + stale VizFrame/frame_events are cleared during mount mismatch,
        // while status sync continues to clear old events and publish catalog updates.
        // SAFETY: test view holds no host service handles.
        unsafe { session.run_view(&mut RequestOnly, owner) };
        assert!(session.viz_demanded());
        session.reset_viz_for_mount();
        let catalog_frame = SharedAudioFrame {
            status: WorkerStatus::Idle,
            catalog: CatalogStatus {
                loaded_plugins: 7,
                ..CatalogStatus::default()
            },
            ..SharedAudioFrame::default()
        };
        session.sync_status_from_audio(&catalog_frame);
        let mut probe = EventProbe {
            saw_status_event: false,
            saw_catalog_event: false,
        };
        // SAFETY: test view holds no host service handles.
        unsafe { session.run_view(&mut probe, owner) };
        assert!(!probe.saw_status_event);
        assert!(probe.saw_catalog_event);
        assert!(!session.viz_demanded());
        assert!(session.latest_raw(VizFrame::message().id).is_none());

        // Once demand lapses, demo VizFrame stays cleared.
        assert!(!session.sync_demo_for_demand(&frame, &voices));
        assert!(session.latest_raw(VizFrame::message().id).is_none());
    }

    #[test]
    fn event_at_only_returns_current_frame_events() {
        struct ProbeView {
            saw_latest: bool,
            saw_event_at: bool,
        }
        impl View for ProbeView {
            fn update(&mut self, session: &ViewSession<'_>) {
                self.saw_latest = session.latest::<PlaybackStatus>().is_some();
                self.saw_event_at = session.event_at::<PlaybackStatus>(0).is_some();
            }
        }

        let mut session = SessionBridge::new();
        let frame = SharedAudioFrame {
            status: WorkerStatus::Playing,
            position_ms: 100,
            ..SharedAudioFrame::default()
        };
        let owner = NonZeroU64::new(1).unwrap_or(NonZeroU64::MIN);

        session.sync_from_audio(&frame);
        let mut v1 = ProbeView {
            saw_latest: false,
            saw_event_at: false,
        };
        // SAFETY: test view holds no host service handles.
        unsafe { session.run_view(&mut v1, owner) };
        assert!(v1.saw_latest);
        assert!(v1.saw_event_at);

        // Unchanged frame: `latest` remains retained, but `event_at(0)` must be empty.
        session.sync_from_audio(&frame);
        let mut v2 = ProbeView {
            saw_latest: false,
            saw_event_at: false,
        };
        // SAFETY: test view holds no host service handles.
        unsafe { session.run_view(&mut v2, owner) };
        assert!(v2.saw_latest);
        assert!(!v2.saw_event_at);
    }

    #[test]
    fn bridge_send_enforces_command_limit_and_handles_request_status() {
        struct SpamView;
        impl View for SpamView {
            fn update(&mut self, session: &ViewSession<'_>) {
                for _ in 0..(MAX_VIEW_COMMANDS_PER_FRAME + 10) {
                    session.send::<TogglePause>(|b| {
                        TogglePause::write(b);
                    });
                }
            }
        }
        struct RequestView;
        impl View for RequestView {
            fn update(&mut self, session: &ViewSession<'_>) {
                session.send::<RequestStatus>(|b| {
                    RequestStatus::write(b);
                });
            }
        }

        let mut session = SessionBridge::new();
        let owner = NonZeroU64::new(1).unwrap_or(NonZeroU64::MIN);
        // SAFETY: test view holds no host service handles.
        unsafe { session.run_view(&mut SpamView, owner) };
        assert_eq!(session.pending_commands.len(), MAX_VIEW_COMMANDS_PER_FRAME);

        session.pending_commands.clear();
        let frame = SharedAudioFrame::default();
        session.sync_from_audio(&frame);
        assert!(session.last_playback.is_some());
        assert!(session.last_catalog.is_some());

        // SAFETY: test view holds no host service handles.
        unsafe { session.run_view(&mut RequestView, owner) };
        assert!(session.last_playback.is_none());
        assert!(session.last_catalog.is_none());
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn request_viz_coalesces_demand_reuses_single_payload_and_releases() {
        use retrovert_present::ScopeTrace;

        struct ScopeView {
            want_viz: bool,
            saw_len: usize,
            saw_peak: Option<f32>,
            saw_samples: Vec<f32>,
        }
        impl View for ScopeView {
            fn update(&mut self, session: &ViewSession<'_>) {
                if self.want_viz {
                    session.send::<RequestViz>(|b| {
                        RequestViz::write(b);
                    });
                }
                if let Some(vf) = session.latest::<VizFrame>() {
                    self.saw_len = vf.channels().len();
                    if let Some(ch) = vf.channels().get(0) {
                        self.saw_peak = Some(ch.peak());
                        self.saw_samples = (0..ch.samples().len())
                            .filter_map(|i| ch.samples().get(i))
                            .collect();
                    } else {
                        self.saw_peak = None;
                        self.saw_samples.clear();
                    }
                } else {
                    self.saw_peak = None;
                    self.saw_len = 0;
                    self.saw_samples.clear();
                }
            }
        }

        let mut trace = ScopeTrace::new(4);
        trace.fill(&[0.25, -0.25]);
        let expected_samples: Vec<f32> = trace.points().iter().map(|p| p.y).collect();
        let mut frame = SharedAudioFrame {
            status: WorkerStatus::Playing,
            position_ms: 500,
            has_viz_snapshot: true,
            traces: vec![trace],
            channel_names: vec!["CH1".to_owned()],
            peaks: vec![0.75],
            ..SharedAudioFrame::default()
        };
        let owner_a = NonZeroU64::new(1).unwrap_or(NonZeroU64::MIN);
        let owner_b = NonZeroU64::new(2).unwrap_or(NonZeroU64::MIN);
        let mut session = SessionBridge::new();

        // Frame 1: no prior demand -> VizFrame is not encoded.
        assert!(!session.sync_for_demand(&frame));
        assert!(session.latest_raw(VizFrame::message().id).is_none());

        // Two scope views request viz in the same frame -> coalesced to one lease.
        let mut v1 = ScopeView {
            want_viz: true,
            saw_len: 0,
            saw_peak: None,
            saw_samples: Vec::new(),
        };
        let mut v2 = ScopeView {
            want_viz: true,
            saw_len: 0,
            saw_peak: None,
            saw_samples: Vec::new(),
        };
        // SAFETY: test views hold no host service handles.
        unsafe {
            session.run_view(&mut v1, owner_a);
            session.run_view(&mut v2, owner_b);
        }
        assert!(session.viz_demanded());
        assert_eq!(session.pending_commands, []);
        assert_eq!(v1.saw_peak, None);
        assert_eq!(v2.saw_peak, None);

        // Frame 2: single serialized VizFrame shared by both views (identical buffer slice).
        assert!(session.sync_for_demand(&frame));
        let shared_buf = session
            .latest_raw(VizFrame::message().id)
            .map(|b| (b.as_ptr(), b.len()));
        assert!(shared_buf.is_some());
        // SAFETY: test views hold no host service handles.
        unsafe {
            session.run_view(&mut v1, owner_a);
            session.run_view(&mut v2, owner_b);
        }
        assert_eq!(v1.saw_peak, Some(0.75));
        assert_eq!(v2.saw_peak, Some(0.75));
        assert_eq!(v1.saw_len, 1);
        assert_eq!(v2.saw_len, 1);
        assert_eq!(v1.saw_samples, expected_samples);
        assert_eq!(v2.saw_samples, expected_samples);
        assert_eq!(
            session
                .latest_raw(VizFrame::message().id)
                .map(|b| (b.as_ptr(), b.len())),
            shared_buf
        );

        // Frame 3: invalid capture snapshot clears VizFrame even while demanded.
        frame.has_viz_snapshot = false;
        assert!(session.sync_for_demand(&frame));
        assert!(session.latest_raw(VizFrame::message().id).is_none());

        // Frame 4: restore snapshot, views stop requesting viz -> demand clears on next frame.
        frame.has_viz_snapshot = true;
        v1.want_viz = false;
        v2.want_viz = false;
        // SAFETY: test views hold no host service handles.
        unsafe {
            session.run_view(&mut v1, owner_a);
            session.run_view(&mut v2, owner_b);
        }
        assert!(!session.viz_demanded());
        assert!(!session.sync_for_demand(&frame));
        assert!(session.latest_raw(VizFrame::message().id).is_none());
    }
}
