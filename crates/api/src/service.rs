//! Typed LightWave-style host service lookup for Retrovert view plugins.

use std::ffi::{CStr, c_void};
use std::fmt;
use std::marker::PhantomData;
use std::num::NonZeroU64;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

use crate::ffi::RvGetService;

static NEXT_VIEW_OWNER_ID: AtomicU64 = AtomicU64::new(1);

pub(crate) fn next_view_owner_id() -> NonZeroU64 {
    let prev = NEXT_VIEW_OWNER_ID.try_update(
        AtomicOrdering::Relaxed,
        AtomicOrdering::Relaxed,
        |current| current.checked_add(1),
    );
    match prev.ok().and_then(NonZeroU64::new) {
        Some(owner_id) => owner_id,
        None => panic!("view owner id counter exhausted"),
    }
}

/// Binds a safe Rust service facade to its raw `#[repr(C)]` vtable and versioned identifier.
///
/// # Safety
/// - `Self::Raw` must match the exact `#[repr(C)]` vtable layout served by the host for
///   `Self::SERVICE_NAME`.
/// - `Self::from_raw` must return a `Self::Facade<'a>` sound for arbitrary safe Rust use
///   throughout `'a` whenever constructed on the UI thread from a valid, initialized,
///   host-populated `Self::Raw` vtable whose non-`UnsafeCell` bytes remain immutable and whose
///   host-side context and function pointers remain live for `'a`.
pub unsafe trait Service: Sized {
    /// Raw `#[repr(C)]` function-pointer table served by the host.
    type Raw: 'static;
    /// Safe frame-scoped Rust wrapper borrowed from [`ViewSession::service`](crate::ViewSession::service).
    type Facade<'a>;

    /// Versioned service identifier (for example `c"retrovert.ui.core.v1"`).
    const SERVICE_NAME: &'static CStr;

    /// Wraps a validated raw vtable reference in the safe facade for `'a`.
    ///
    /// # Safety
    /// - Must be called on the UI thread during an active view update/session scope
    ///   (or during view creation when `Self` also implements [`CreateService`]).
    /// - `raw` must point to a valid, initialized, host-populated `Self::Raw` vtable valid for `'a`.
    unsafe fn from_raw(raw: &Self::Raw) -> Self::Facade<'_>;
}

/// Marker trait for host services whose facade is sound to borrow during view creation
/// (outside an active frame/session update).
///
/// # Safety
/// Calling `Self::from_raw` and using the returned facade during `RvViewCreateFn` on the UI
/// thread (before any frame is open) must be sound.
pub unsafe trait CreateService: Service {}

/// Typed handle to a host service acquired during view creation.
pub struct ServiceHandle<S: Service> {
    raw: NonNull<S::Raw>,
    owner_id: Option<NonZeroU64>,
    _marker: PhantomData<*mut S>,
}

impl<S: Service> ServiceHandle<S> {
    pub(crate) const fn raw(&self) -> NonNull<S::Raw> {
        self.raw
    }

    pub(crate) const fn owner_id(&self) -> Option<NonZeroU64> {
        self.owner_id
    }
}

impl<S: Service> Clone for ServiceHandle<S> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S: Service> Copy for ServiceHandle<S> {}

impl<S: Service> fmt::Debug for ServiceHandle<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServiceHandle")
            .field("service", &S::SERVICE_NAME)
            .finish_non_exhaustive()
    }
}

/// Host service registry passed into a view's `create` callback.
pub struct Services<'a> {
    get_service: Option<RvGetService>,
    host: *mut c_void,
    owner_id: Option<NonZeroU64>,
    _marker: PhantomData<&'a ()>,
}

impl Services<'_> {
    /// Wraps a raw host service lookup callback and context pointer.
    ///
    /// # Safety
    /// - If `get_service` is `Some`, calling it with any valid NUL-terminated name must be safe
    ///   for the lifetime of this `Services` value and uphold the [`RvGetService`] ABI contract.
    /// - Any non-null pointer returned for `S` must point to an initialized, aligned `S::Raw`
    ///   vtable valid for every subsequent frame-scoped borrow on the UI thread.
    #[must_use]
    pub unsafe fn new(get_service: Option<RvGetService>, host: *mut c_void) -> Self {
        Self {
            get_service,
            host,
            owner_id: None,
            _marker: PhantomData,
        }
    }

    /// # Safety
    /// Same requirements as [`Services::new`], bound to the view instance identified by `owner_id`.
    #[must_use]
    pub unsafe fn with_owner(
        get_service: Option<RvGetService>,
        host: *mut c_void,
        owner_id: NonZeroU64,
    ) -> Self {
        Self {
            get_service,
            host,
            owner_id: Some(owner_id),
            _marker: PhantomData,
        }
    }

    /// Resolves a typed host service handle by `<S as Service>::SERVICE_NAME`.
    #[must_use]
    pub fn get<S: Service>(&self) -> Option<ServiceHandle<S>> {
        let raw = self.get_ptr::<S::Raw>(S::SERVICE_NAME)?;
        Some(ServiceHandle {
            raw,
            owner_id: self.owner_id,
            _marker: PhantomData,
        })
    }

    /// Borrows a creation-safe host service facade during view creation (for example
    /// [`crate::SettingsService`] to register declarative settings and read initial values).
    ///
    /// Re-resolves the live service pointer from `self` and verifies it matches `handle`
    /// so a stale handle from a different or destroyed host can never be dereferenced.
    ///
    /// # Panics
    /// Panics if `handle` does not match the live service in `self` or belongs to a
    /// different view instance.
    #[must_use]
    pub fn borrow<'s, S: CreateService>(&'s self, handle: &ServiceHandle<S>) -> S::Facade<'s> {
        assert_eq!(
            handle.owner_id(),
            self.owner_id,
            "ServiceHandle borrowed by a different view instance"
        );
        let Some(live_ptr) = self
            .get_ptr::<S::Raw>(S::SERVICE_NAME)
            .filter(|ptr| *ptr == handle.raw())
        else {
            panic!("ServiceHandle does not match the active host service registry");
        };
        // SAFETY: `S: CreateService` guarantees creation-time use is sound, and `live_ptr`
        // was just resolved from `self` on the UI thread.
        unsafe { S::from_raw(live_ptr.as_ref()) }
    }

    /// Looks up a raw opaque service pointer by name.
    #[must_use]
    pub fn get_raw(&self, name: &CStr) -> Option<*const c_void> {
        let get_service = self.get_service?;
        // SAFETY: host callback invoked with its own context and a NUL-terminated service name
        // during view creation.
        let ptr = unsafe { get_service(self.host, name.as_ptr()) };
        (!ptr.is_null()).then_some(ptr)
    }

    /// Looks up a typed aligned raw service pointer by name.
    #[must_use]
    pub fn get_ptr<T>(&self, name: &CStr) -> Option<NonNull<T>> {
        let ptr = self.get_raw(name)?.cast::<T>();
        if !ptr.is_aligned() {
            return None;
        }
        NonNull::new(ptr.cast_mut())
    }
}
