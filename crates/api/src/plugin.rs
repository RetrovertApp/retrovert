//! Safe Rust wrappers for registering and driving Retrovert UI view plugins.

use std::ffi::{CStr, CString, c_char, c_void};
use std::marker::PhantomData;
use std::num::NonZeroU64;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;

use msg::{Builder, Message};

use crate::ffi::{
    RV_VIEW_FLAG_NONE, RvGetService, RvMessage, RvRegisterPlugin, RvSession, RvViewPlugin, VIEW_API,
};
use crate::service::{Service, ServiceHandle, Services, next_view_owner_id};
use crate::{View, cast};

/// Capability flags for [`ViewPlugin`].
pub mod view_flags {
    pub use crate::ffi::{
        RV_VIEW_FLAG_NONE as NONE, RV_VIEW_FLAG_WORKS_WITHOUT_SESSION as WORKS_WITHOUT_SESSION,
    };
}

/// Frame-scoped session view handed to [`View::update`].
pub struct ViewSession<'a> {
    raw: &'a RvSession,
    owner_id: NonZeroU64,
    _not_send_sync: PhantomData<*mut ()>,
}

impl<'a> ViewSession<'a> {
    /// Wraps a raw [`RvSession`] reference for a single frame update.
    ///
    /// # Safety
    /// - `raw` and its callbacks must remain valid for the duration of `'a` on the UI thread.
    /// - Returned bytes from `latest`/`event_at` must remain valid and immutable for `'a`.
    #[must_use]
    pub unsafe fn from_raw(raw: &'a RvSession, owner_id: NonZeroU64) -> Self {
        Self {
            raw,
            owner_id,
            _not_send_sync: PhantomData,
        }
    }

    /// Borrows a typed host service facade for the duration of this frame update.
    ///
    /// # Panics
    /// Panics if `handle` was acquired from a different view instance.
    #[must_use]
    pub fn service<'s, S: Service>(&'s self, handle: &ServiceHandle<S>) -> S::Facade<'s> {
        if let Some(handle_owner) = handle.owner_id() {
            assert_eq!(
                handle_owner, self.owner_id,
                "ServiceHandle borrowed by a different view instance"
            );
        }
        // SAFETY: `handle` came from a valid host `Services::get` call for this view instance,
        // and `self` borrows the active UI-thread frame update scope for `'s`.
        unsafe { S::from_raw(handle.raw().as_ref()) }
    }

    /// Reads and verifies the latest retained event of type `M`.
    #[must_use]
    pub fn latest<M: Message>(&self) -> Option<M::View<'a>> {
        let latest = self.raw.latest?;
        // SAFETY: `self.raw` and its `ctx` are live for `'a`.
        let msg = unsafe { latest(self.raw.ctx, M::message().id) };
        let bytes = message_bytes(msg)?;
        cast::<M>(msg.id, bytes)
    }

    /// Reads and verifies the `index`-th retained event of type `M` in this frame.
    #[must_use]
    pub fn event_at<M: Message>(&self, index: u64) -> Option<M::View<'a>> {
        let event_at = self.raw.event_at?;
        // SAFETY: `self.raw` and its `ctx` are live for `'a`.
        let msg = unsafe { event_at(self.raw.ctx, M::message().id, index) };
        let bytes = message_bytes(msg)?;
        cast::<M>(msg.id, bytes)
    }

    /// Serializes and sends a command message of type `M` to the session.
    pub fn send<M: Message>(&self, fill: impl FnOnce(&mut Builder)) {
        let Some(send) = self.raw.send else {
            return;
        };
        let mut builder = Builder::new();
        fill(&mut builder);
        let bytes = builder.as_bytes();
        // SAFETY: `self.raw`, `self.raw.ctx`, and `bytes` are live for this call.
        unsafe {
            send(
                self.raw.ctx,
                M::message().id,
                bytes.as_ptr(),
                bytes.len() as u64,
            );
        }
    }
}

fn drop_swallowing_panic<T>(value: T) {
    if let Err(err) = catch_unwind(AssertUnwindSafe(|| drop(value))) {
        std::mem::forget(err);
    }
}

pub(crate) fn message_bytes<'a>(msg: RvMessage) -> Option<&'a [u8]> {
    if msg.len == 0 {
        return (!msg.data.is_null()).then_some(&[]);
    }
    if msg.data.is_null() {
        return None;
    }
    let len = usize::try_from(msg.len).ok()?;
    if len > isize::MAX as usize {
        return None;
    }
    // SAFETY: host callback guarantees `msg.data` points to `len <= isize::MAX` initialized bytes for `'a`.
    Some(unsafe { std::slice::from_raw_parts(msg.data, len) })
}

struct ViewInstance<V> {
    owner_id: NonZeroU64,
    view: V,
}

/// Static descriptor helper for exporting a Rust [`View`] as an [`RvViewPlugin`].
pub struct ViewPlugin<V: View> {
    name: CString,
    title: CString,
    flags: u32,
    create: fn(&Services<'_>) -> Option<V>,
    raw: RvViewPlugin,
}

impl<V: View> ViewPlugin<V> {
    /// Creates a new view plugin descriptor.
    ///
    /// # Panics
    /// Panics if `name` or `title` contains an interior NUL byte.
    #[must_use]
    pub fn new(name: &str, title: &str, create: fn(&Services<'_>) -> Option<V>) -> Self {
        let name = CString::new(name).unwrap_or_else(|_| panic!("view name contains NUL byte"));
        let title = CString::new(title).unwrap_or_else(|_| panic!("view title contains NUL byte"));
        let raw = RvViewPlugin {
            name: name.as_ptr(),
            title: title.as_ptr(),
            create: Some(view_create_stub),
            destroy: Some(view_destroy::<V>),
            update: Some(view_update::<V>),
            settings_updated: Some(view_settings_updated::<V>),
            flags: RV_VIEW_FLAG_NONE,
            reserved: 0,
        };
        Self {
            name,
            title,
            flags: RV_VIEW_FLAG_NONE,
            create,
            raw,
        }
    }

    /// Sets capability flags (`view_flags::*`).
    #[must_use]
    pub fn with_flags(mut self, flags: u32) -> Self {
        self.flags = flags;
        self.raw.flags = flags;
        self
    }

    /// Returns the raw C descriptor bound to `self`.
    ///
    /// The returned pointer is only valid while `self` stays pinned in memory and alive.
    #[must_use]
    pub fn as_raw(&self) -> *const RvViewPlugin {
        // Keep `name`/`title` fields read and alive alongside `raw`.
        let _ = (self.name.as_c_str(), self.title.as_c_str(), self.create);
        &raw const self.raw
    }
}

/// Registrar passed to a plugin's registration entry point.
pub struct Registrar {
    register: Option<RvRegisterPlugin>,
    host: *mut c_void,
}

impl Registrar {
    /// Wraps the host's raw registration callback and context pointer.
    ///
    /// # Safety
    /// `register` and `host` must remain valid for the duration of the registration call.
    #[must_use]
    pub unsafe fn new(register: Option<RvRegisterPlugin>, host: *mut c_void) -> Self {
        Self { register, host }
    }

    /// Registers a static [`RvViewPlugin`] descriptor with the host.
    ///
    /// # Safety
    /// `raw` must remain valid for the lifetime of the host process.
    pub unsafe fn register_view_raw(&self, raw: *const RvViewPlugin) {
        let Some(register) = self.register else {
            return;
        };
        // SAFETY: `register`, `VIEW_API`, `raw`, and `self.host` uphold the plugin ABI contract.
        unsafe { register(VIEW_API.as_ptr(), raw.cast(), self.host) };
    }
}

unsafe extern "C" fn view_create_stub(
    _get_service: Option<RvGetService>,
    _host: *mut c_void,
) -> *mut c_void {
    ptr::null_mut()
}

/// Creates a boxed [`ViewInstance`] directly from a safe Rust factory closure.
///
/// # Safety
/// - `get_service` and `host` must uphold the [`Services::new`] ABI contract.
/// - Returned pointer must be destroyed via [`view_destroy::<V>`] on the same UI thread.
pub unsafe fn create_view_instance<V: View>(
    get_service: Option<RvGetService>,
    host: *mut c_void,
    create: impl FnOnce(&Services<'_>) -> Option<V>,
) -> *mut c_void {
    let owner_id = next_view_owner_id();
    // SAFETY: caller upholds `RvGetService` ABI contract.
    let services = unsafe { Services::with_owner(get_service, host, owner_id) };
    let view = match catch_unwind(AssertUnwindSafe(|| create(&services))) {
        Ok(Some(view)) => view,
        Ok(None) => return ptr::null_mut(),
        Err(payload) => {
            drop_swallowing_panic(payload);
            return ptr::null_mut();
        }
    };
    Box::into_raw(Box::new(ViewInstance { owner_id, view })).cast()
}

/// # Safety
/// - `instance` must be null or a live, exclusively owned pointer returned by
///   [`create_view_instance::<V>`] on the same UI thread.
/// - Calls must be serialized and non-reentrant, and each non-null instance must be destroyed
///   at most once.
pub unsafe extern "C" fn view_destroy<V: View>(instance: *mut c_void) {
    if instance.is_null() {
        return;
    }
    // SAFETY: `instance` was allocated via `Box::into_raw` for `ViewInstance<V>`, is live,
    // exclusively owned, and destroyed at most once on the UI thread.
    if let Err(payload) = catch_unwind(AssertUnwindSafe(|| unsafe {
        drop(Box::from_raw(instance.cast::<ViewInstance<V>>()));
    })) {
        drop_swallowing_panic(payload);
    }
}

unsafe fn invoke_view_session<V: View>(
    instance: *mut c_void,
    raw_session: *const RvSession,
    op: fn(&mut V, &ViewSession<'_>),
) -> i32 {
    if instance.is_null() || raw_session.is_null() {
        return -1;
    }
    // SAFETY: caller guarantees `instance` and `raw_session` are valid, aligned, and non-reentrant
    // for the duration of this call.
    let (inst, raw) = unsafe { (&mut *instance.cast::<ViewInstance<V>>(), &*raw_session) };
    let res = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `raw` and its callback payloads remain live and immutable for `op`.
        let session = unsafe { ViewSession::from_raw(raw, inst.owner_id) };
        op(&mut inst.view, &session);
    }));
    match res {
        Ok(()) => 0,
        Err(payload) => {
            drop_swallowing_panic(payload);
            -1
        }
    }
}

/// # Safety
/// - `instance` must point to a live `ViewInstance<V>` and `raw_session` must point to a valid,
///   aligned [`RvSession`] for the duration of the call on the UI thread.
/// - Calls to `view_update`, `view_settings_updated`, and `view_destroy` on the same `instance`
///   must be serialized and non-reentrant (session callbacks must not re-enter this instance).
/// - Bytes returned by `raw_session.latest` / `raw_session.event_at` must remain valid, aligned,
///   and immutable for the duration of the call.
pub unsafe extern "C" fn view_update<V: View>(
    instance: *mut c_void,
    raw_session: *const RvSession,
) -> i32 {
    // SAFETY: caller upholds `view_update` ABI contract.
    unsafe { invoke_view_session::<V>(instance, raw_session, V::update) }
}

/// # Safety
/// Same safety preconditions as [`view_update`].
pub unsafe extern "C" fn view_settings_updated<V: View>(
    instance: *mut c_void,
    raw_session: *const RvSession,
) -> i32 {
    // SAFETY: caller upholds `view_update` ABI contract.
    unsafe { invoke_view_session::<V>(instance, raw_session, V::settings_updated) }
}

/// Helper to read a non-empty static C string name when validating plugin descriptors.
///
/// # Safety
/// If non-null, `ptr` must point to a valid NUL-terminated C string for `'static`.
#[must_use]
pub unsafe fn read_static_cstr<'a>(ptr: *const c_char) -> Option<&'a str> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: caller guarantees `ptr` is a valid NUL-terminated C string.
    let text = unsafe { CStr::from_ptr(ptr) }.to_str().ok()?;
    (!text.is_empty()).then_some(text)
}
