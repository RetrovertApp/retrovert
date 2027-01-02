//! Host-side `flowi` adapters implementing `retrovert-ui-service` vtables.

mod canvas;
mod core;
mod lists;
mod settings;
mod widgets;

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{CStr, c_char, c_void};
use std::fmt::Write as _;
use std::ptr::NonNull;
use std::rc::Rc;

use flowi::{Color, FontId, Layout, LayoutCheckpoint};
use retrovert_ui_service::host::{
    UiCanvasAdapter, UiCanvasPolicy, UiCoreAdapter, UiCorePolicy, UiListsAdapter, UiListsPolicy,
    UiWidgetsAdapter, UiWidgetsPolicy,
};
use retrovert_ui_service::sys::{UiCanvas, UiCore, UiLists, UiPalette, UiWidgets};
use retrovert_ui_service::{DARK_PALETTE, ServiceVtable};
use retrovert_view_api::ffi::RvGetService;
use retrovert_view_api::{RvSettingsVtable, SETTINGS_SERVICE_NAME};
use settings_store::SettingsStore;

use self::canvas::CanvasHost;
use self::core::CoreHost;
use self::lists::ListsHost;
use self::settings::SettingsHost;
use self::widgets::WidgetsHost;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScopeKind {
    Row,
    Column,
    Panel,
    ScrollArea,
    OverlayDrawer,
    Id,
    Popover,
    ContextMenu,
    Submenu,
    CollapsibleHeader,
    List,
    ListItem,
    ColumnCell,
    PinnedGutter,
    ScrollableColumnCell,
    Canvas,
}

#[derive(Default)]
pub(crate) struct HostState {
    pub(crate) ui_font: Option<FontId>,
    pub(crate) display_font: Option<FontId>,
    pub(crate) mono_font: Option<FontId>,
    pub(crate) palette: UiPalette,
    pub(crate) content_width: f32,
    pub(crate) scopes: Vec<ScopeKind>,
    pub(crate) id_stack: Vec<String>,
    pub(crate) id_counts: HashMap<String, u32>,
    pub(crate) list_row_height_stack: Vec<f32>,
    view_checkpoint: Option<LayoutCheckpoint>,
}

impl HostState {
    pub(crate) fn new() -> Self {
        Self {
            palette: DARK_PALETTE,
            ..Self::default()
        }
    }

    pub(crate) fn begin_frame(&mut self) {
        self.scopes.clear();
        self.id_stack.clear();
        self.id_counts.clear();
        self.list_row_height_stack.clear();
        self.view_checkpoint = None;
    }

    fn encode_id_base(&self, prefix: &str, label: &str) -> String {
        let mut out = String::from("rv");
        for seg in &self.id_stack {
            let _ = write!(out, ":{}:{seg}", seg.len());
        }
        let _ = write!(out, ":{}:{prefix}:{}:{label}", prefix.len(), label.len());
        out
    }

    /// Deterministic scoped ID without advancing occurrence counters (for paired open/begin calls).
    pub(crate) fn scoped_id(&self, prefix: &str, label: &str) -> String {
        self.encode_id_base(prefix, label)
    }

    /// Unambiguous scoped ID with per-key occurrence suffix (`<base>#<n>`).
    pub(crate) fn next_id(&mut self, prefix: &str, label: &str) -> String {
        let base = self.encode_id_base(prefix, label);
        let count = self.id_counts.entry(base.clone()).or_insert(0);
        let idx = *count;
        *count = count.wrapping_add(1);
        format!("{base}#{idx}")
    }

    pub(crate) fn pop_matching(&mut self, expected: ScopeKind) -> bool {
        if self.scopes.last() == Some(&expected) {
            self.scopes.pop();
            true
        } else {
            false
        }
    }
}

#[derive(Clone)]
pub(crate) struct HostHandle(pub(crate) Rc<RefCell<HostState>>);

impl HostHandle {
    pub(crate) fn new() -> Self {
        Self(Rc::new(RefCell::new(HostState::new())))
    }
}

struct DefaultPolicy;

impl UiCorePolicy for DefaultPolicy {
    fn allow_call(&mut self, _slot: &'static str) -> bool {
        true
    }
    fn on_panic(&mut self, slot: &'static str) {
        log::error!("ui service UiCore::{slot} panicked");
    }
}

impl UiWidgetsPolicy for DefaultPolicy {
    fn allow_call(&mut self, _slot: &'static str) -> bool {
        true
    }
    fn on_panic(&mut self, slot: &'static str) {
        log::error!("ui service UiWidgets::{slot} panicked");
    }
}

impl UiListsPolicy for DefaultPolicy {
    fn allow_call(&mut self, _slot: &'static str) -> bool {
        true
    }
    fn on_panic(&mut self, slot: &'static str) {
        log::error!("ui service UiLists::{slot} panicked");
    }
}

impl UiCanvasPolicy for DefaultPolicy {
    fn allow_call(&mut self, _slot: &'static str) -> bool {
        true
    }
    fn on_panic(&mut self, slot: &'static str) {
        log::error!("ui service UiCanvas::{slot} panicked");
    }
}

struct ServiceAdapters {
    core: UiCoreAdapter<CoreHost, DefaultPolicy>,
    widgets: UiWidgetsAdapter<WidgetsHost, DefaultPolicy>,
    lists: UiListsAdapter<ListsHost, DefaultPolicy>,
    canvas: UiCanvasAdapter<CanvasHost, DefaultPolicy>,
    settings: SettingsHost,
}

struct ServiceVtables {
    core: UiCore,
    widgets: UiWidgets,
    lists: UiLists,
    canvas: UiCanvas,
    settings: RvSettingsVtable,
}

struct PinnedServices {
    vtables: ServiceVtables,
    adapters: NonNull<ServiceAdapters>,
}

impl Drop for PinnedServices {
    fn drop(&mut self) {
        // SAFETY: `self.adapters` was allocated via `Box::leak(Box::new(...))` in
        // `HostServices::new` and is freed only after all views borrowing `self.vtables`
        // have been destroyed.
        unsafe {
            drop(Box::from_raw(self.adapters.as_ptr()));
        }
    }
}

/// Host bundle serving `retrovert.ui.{core,widgets,lists,canvas}.v1` backed by `flowi`.
///
/// Ownership: all views holding service handles acquired from this `HostServices` must be
/// destroyed before `HostServices` is dropped.
pub struct HostServices {
    state: HostHandle,
    settings_store: Rc<RefCell<SettingsStore>>,
    pinned: NonNull<PinnedServices>,
}

impl HostServices {
    /// Creates a new set of heap-pinned `flowi`-backed UI service adapters and vtables.
    #[must_use]
    pub fn new() -> Self {
        Self::with_settings_store(Rc::new(RefCell::new(SettingsStore::with_scopes(&["ext"]))))
    }

    /// Creates a new host service bundle sharing `settings_store`.
    #[must_use]
    pub fn with_settings_store(settings_store: Rc<RefCell<SettingsStore>>) -> Self {
        let state = HostHandle::new();
        let adapters = NonNull::from(Box::leak(Box::new(ServiceAdapters {
            core: UiCoreAdapter::new(CoreHost::new(state.clone()), DefaultPolicy),
            widgets: UiWidgetsAdapter::new(WidgetsHost::new(state.clone()), DefaultPolicy),
            lists: UiListsAdapter::new(ListsHost::new(state.clone()), DefaultPolicy),
            canvas: UiCanvasAdapter::new(CanvasHost::new(state.clone()), DefaultPolicy),
            settings: SettingsHost::new(Rc::clone(&settings_store)),
        })));
        let ap = adapters.as_ptr();
        // SAFETY: `adapters` is heap-allocated and stays pinned at the same address until
        // `HostServices::drop`; each field has a disjoint address and is invoked serially on
        // the UI thread per the host service ABI.
        let vtables = unsafe {
            ServiceVtables {
                core: UiCoreAdapter::vtable_from_ptr(&raw mut (*ap).core),
                widgets: UiWidgetsAdapter::vtable_from_ptr(&raw mut (*ap).widgets),
                lists: UiListsAdapter::vtable_from_ptr(&raw mut (*ap).lists),
                canvas: UiCanvasAdapter::vtable_from_ptr(&raw mut (*ap).canvas),
                settings: SettingsHost::vtable_from_ptr(&raw mut (*ap).settings),
            }
        };
        let pinned = NonNull::from(Box::leak(Box::new(PinnedServices { vtables, adapters })));
        Self {
            state,
            settings_store,
            pinned,
        }
    }

    /// Returns a shared handle to the global [`SettingsStore`] served to plugins.
    #[must_use]
    pub fn settings_store(&self) -> Rc<RefCell<SettingsStore>> {
        Rc::clone(&self.settings_store)
    }

    /// Updates active fonts, palette, and content width before running views for a frame.
    pub fn prepare_frame(
        &mut self,
        ui_font: Option<FontId>,
        mono_font: Option<FontId>,
        palette: UiPalette,
        content_width: f32,
    ) {
        let mut st = self.state.0.borrow_mut();
        st.begin_frame();
        st.ui_font = ui_font;
        st.display_font = ui_font;
        st.mono_font = mono_font;
        st.palette = palette;
        st.content_width = content_width;
    }

    /// Records a `flowi` layout checkpoint before running a view inside an active frame.
    pub fn begin_view(&self) {
        let mut st = self.state.0.borrow_mut();
        st.scopes.clear();
        st.id_stack.clear();
        st.id_counts.clear();
        st.list_row_height_stack.clear();
        st.view_checkpoint = Some(Layout::checkpoint());
    }

    /// Unwinds any layout containers left open by the view and clears scope tracking.
    pub fn end_view(&self) {
        let (checkpoint, unbalanced) = {
            let mut st = self.state.0.borrow_mut();
            let unbalanced = !st.scopes.is_empty();
            st.scopes.clear();
            st.id_stack.clear();
            (st.view_checkpoint.take(), unbalanced)
        };
        if let Some(cp) = checkpoint {
            if unbalanced {
                log::warn!("ui view left unbalanced layout scopes; unwinding to view checkpoint");
                Layout::unwind_to(cp);
            }
        }
    }

    /// Exposes a [`RvGetService`] lookup callback whose returned vtable pointers stay valid
    /// until this `HostServices` is dropped.
    pub fn with_get_service<R>(&self, body: impl FnOnce(RvGetService, *mut c_void) -> R) -> R {
        body(lookup_service, self.pinned.as_ptr().cast())
    }
}

impl Drop for HostServices {
    fn drop(&mut self) {
        // SAFETY: `self.pinned` was allocated via `Box::leak(Box::new(...))` in `Self::new`.
        unsafe {
            drop(Box::from_raw(self.pinned.as_ptr()));
        }
    }
}

impl Default for HostServices {
    fn default() -> Self {
        Self::new()
    }
}

unsafe extern "C" fn lookup_service(host: *mut c_void, name: *const c_char) -> *const c_void {
    let ptr = host.cast::<PinnedServices>();
    if ptr.is_null() || !ptr.is_aligned() || name.is_null() {
        return std::ptr::null();
    }
    // SAFETY: `host` points to the heap-pinned `PinnedServices` allocation and `name` is a
    // NUL-terminated C string.
    let (pinned, requested) = unsafe { (&*ptr, CStr::from_ptr(name)) };
    if requested == <UiCore as ServiceVtable>::SERVICE_NAME {
        std::ptr::from_ref(&pinned.vtables.core).cast()
    } else if requested == <UiWidgets as ServiceVtable>::SERVICE_NAME {
        std::ptr::from_ref(&pinned.vtables.widgets).cast()
    } else if requested == <UiLists as ServiceVtable>::SERVICE_NAME {
        std::ptr::from_ref(&pinned.vtables.lists).cast()
    } else if requested == <UiCanvas as ServiceVtable>::SERVICE_NAME {
        std::ptr::from_ref(&pinned.vtables.canvas).cast()
    } else if requested == SETTINGS_SERVICE_NAME {
        std::ptr::from_ref(&pinned.vtables.settings).cast()
    } else {
        std::ptr::null()
    }
}

pub(crate) const fn unpack_rgba(packed: u32) -> Color {
    let [r, g, b, a] = packed.to_be_bytes();
    Color::rgba(r, g, b, a)
}

pub(crate) fn clamp_u16(px: f32) -> u16 {
    if !px.is_finite() || px <= 0.0 {
        return 0;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    {
        px.round().clamp(0.0, f32::from(u16::MAX)) as u16
    }
}

pub(crate) fn clamp_px(px: f32) -> f32 {
    if px.is_finite() && px > 0.0 { px } else { 0.0 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use retrovert_ui_service::UiBundle;
    use retrovert_ui_service::host::UiWidgetsHost;
    use retrovert_ui_service::sys::UiSliderFloatConfig;
    use retrovert_view_api::ffi::RvSession;
    use retrovert_view_api::{Services, ViewSession};
    use std::num::NonZeroU64;

    #[test]
    fn host_services_resolves_and_survives_closure_and_move() {
        let host = HostServices::new();
        let bundle = host.with_get_service(|get_service, ptr| {
            // SAFETY: `get_service` and `ptr` stay valid until `host` is dropped.
            let services = unsafe { Services::new(Some(get_service), ptr) };
            UiBundle::from_services(&services)
        });
        let Some(bundle) = bundle else {
            panic!("UiBundle::from_services returned None");
        };

        // Move `HostServices` to verify the heap-pinned vtable addresses remain valid.
        let _moved_host = host;
        let raw_session = RvSession {
            ctx: std::ptr::null_mut(),
            latest: None,
            send: None,
            event_at: None,
        };
        let owner = NonZeroU64::new(1).unwrap_or(NonZeroU64::MIN);
        // SAFETY: `raw_session` and `moved_host` are live for this call.
        let session = unsafe { ViewSession::from_raw(&raw_session, owner) };
        let ctx = bundle.borrow(&session);
        // Calling a non-layout service slot confirms the persisted vtable and adapter are live.
        assert_eq!(ctx.core.palette().accent, DARK_PALETTE.accent);
        assert!(ctx.core.content_width().abs() < f32::EPSILON);
    }

    #[test]
    fn host_state_next_id_is_stable_across_conditional_siblings() {
        let mut st = HostState::new();
        st.begin_frame();
        let _extra = st.next_id("btn", "conditional");
        let named_with_extra = st.next_id("btn", "transport_stop");
        let dup_with_extra = st.next_id("btn", "transport_stop");

        st.begin_frame();
        let named_without_extra = st.next_id("btn", "transport_stop");
        let dup_without_extra = st.next_id("btn", "transport_stop");

        assert_eq!(named_with_extra, named_without_extra);
        assert_eq!(dup_with_extra, dup_without_extra);
        assert_ne!(named_without_extra, dup_without_extra);

        // Ensure `stop` occurrence #1 never collides with a widget literally named `stop_1`.
        let stop_1 = st.next_id("btn", "stop_1");
        let stop_a = st.next_id("btn", "stop");
        let stop_b = st.next_id("btn", "stop");
        assert_ne!(stop_a, stop_b);
        assert_ne!(stop_b, stop_1);
        assert_ne!(stop_a, stop_1);

        // Paired open/begin context menu IDs must match regardless of call order or repetition.
        let open_id = st.scoped_id("menu", "ctx");
        let begin_id = st.scoped_id("menu", "ctx");
        assert_eq!(open_id, begin_id);
    }

    #[test]
    fn begin_submenu_does_not_leak_scope_and_slider_rejects_nan() {
        let state = HostHandle::new();
        let mut widgets = WidgetsHost::new(state.clone());
        assert!(!widgets.begin_submenu("Sub", false));
        assert_eq!(state.0.borrow().scopes, [] as [ScopeKind; 0]);

        let res = widgets.slider_float(
            "Gain",
            0.5,
            UiSliderFloatConfig {
                min: f32::NAN,
                max: 1.0,
                ..UiSliderFloatConfig::default()
            },
        );
        assert!(!res.changed);
        assert!((res.value - 0.5).abs() < f32::EPSILON);
    }
}
