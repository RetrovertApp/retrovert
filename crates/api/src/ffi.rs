//! Raw C ABI types for Retrovert UI view plugins and host sessions.

use std::ffi::{CStr, c_char, c_void};

/// Versioned plugin API identifier for Retrovert UI views.
pub const VIEW_API: &CStr = c"retrovert view 1";
/// Entry-point symbol exported by dynamically loaded view plugin libraries.
pub const INIT_SYMBOL: &CStr = c"rv_init_plugin";

/// Default view flags.
pub const RV_VIEW_FLAG_NONE: u32 = 0;
/// Indicates a view can render meaningful UI before any track or session is active.
pub const RV_VIEW_FLAG_WORKS_WITHOUT_SESSION: u32 = 1 << 0;

/// Single schema-defined message slice crossing the C ABI.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct RvMessage {
    /// Stable 64-bit message identifier derived from schema namespace and name.
    pub id: u64,
    /// Pointer to serialized message bytes.
    ///
    /// For host-returned messages from [`RvSessionLatestFn`] / [`RvSessionEventAtFn`],
    /// `{ data: null, len: 0 }` denotes an absent message while `{ data: non-null, len: 0 }`
    /// denotes a present 0-byte payload.
    pub data: *const u8,
    /// Byte length of the serialized message payload.
    pub len: u64,
}

/// Contiguous array of [`RvMessage`] entries.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct RvMessages {
    /// Pointer to the first entry (may be null when `count == 0`).
    pub items: *const RvMessage,
    /// Number of entries in `items`.
    pub count: u64,
}

/// Destroys a view instance previously returned by [`RvViewCreateFn`].
pub type RvDestroyFn = unsafe extern "C" fn(instance: *mut c_void);
/// Returns the latest event payload for `id`, or `{ id, null, 0 }` if absent.
///
/// A present 0-byte payload uses a non-null `data` pointer with `len == 0`.
pub type RvSessionLatestFn = unsafe extern "C" fn(ctx: *mut c_void, id: u64) -> RvMessage;
/// Returns the `index`-th retained event payload for `id` in the current frame, or `{ id, null, 0 }` if absent.
///
/// A present 0-byte payload uses a non-null `data` pointer with `len == 0`.
pub type RvSessionEventAtFn =
    unsafe extern "C" fn(ctx: *mut c_void, id: u64, index: u64) -> RvMessage;
/// Enqueues a serialized command message for dispatch to the session.
pub type RvSessionSendFn =
    unsafe extern "C" fn(ctx: *mut c_void, id: u64, data: *const u8, len: u64);
/// Resolves a host-provided service vtable pointer by versioned service identifier.
pub type RvGetService =
    unsafe extern "C" fn(host: *mut c_void, name: *const c_char) -> *const c_void;
/// Creates a view instance using the host service lookup callback.
pub type RvViewCreateFn =
    unsafe extern "C" fn(get_service: Option<RvGetService>, host: *mut c_void) -> *mut c_void;
/// Updates and renders a view instance for one frame against `session`.
pub type RvViewUpdateFn =
    unsafe extern "C" fn(instance: *mut c_void, session: *const RvSession) -> i32;
/// Notifies a view instance that one or more settings changed.
pub type RvViewSettingsUpdatedFn =
    unsafe extern "C" fn(instance: *mut c_void, session: *const RvSession) -> i32;

/// Host session callback table supplied to a view during `update`.
#[repr(C)]
pub struct RvSession {
    /// Opaque host context pointer passed to every callback in this table.
    pub ctx: *mut c_void,
    /// Reads the latest retained event for a message id.
    pub latest: Option<RvSessionLatestFn>,
    /// Sends a serialized command message to the session.
    pub send: Option<RvSessionSendFn>,
    /// Reads a specific retained event occurrence for a message id.
    pub event_at: Option<RvSessionEventAtFn>,
}

/// Static descriptor registered by a Retrovert view plugin.
#[repr(C)]
pub struct RvViewPlugin {
    /// Stable unique plugin view identifier (e.g. `"retrovert.sleeve"`).
    pub name: *const c_char,
    /// Human-readable display title shown in tabs and menus.
    pub title: *const c_char,
    /// Constructs a new view instance.
    pub create: Option<RvViewCreateFn>,
    /// Destroys a view instance.
    pub destroy: Option<RvDestroyFn>,
    /// Draws one frame and exchanges commands/events with the session.
    pub update: Option<RvViewUpdateFn>,
    /// Optional callback invoked when host/plugin settings change.
    pub settings_updated: Option<RvViewSettingsUpdatedFn>,
    /// Bitmask of `RV_VIEW_FLAG_*` capability flags.
    pub flags: u32,
    /// Reserved for future ABI alignment; must be zero.
    pub reserved: u32,
}

/// Callback invoked by `rv_init_plugin` to register a static plugin descriptor.
pub type RvRegisterPlugin =
    unsafe extern "C" fn(api: *const c_char, plugin: *const c_void, host: *mut c_void);
/// Entry-point function signature for dynamically loaded Retrovert plugin libraries.
pub type RvInitPlugin = unsafe extern "C" fn(register: Option<RvRegisterPlugin>, host: *mut c_void);
