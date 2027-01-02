//! Plugin, typed service, and message-queue API for Retrovert UI views.

#![allow(unsafe_code)]

pub mod ffi;
mod generation;
mod plugin;
mod service;
pub mod settings;

use std::marker::PhantomData;
use std::ptr;

use ffi::{RvMessage, RvMessages};
use msg::{Builder, Message};

pub use generation::{GenerationAllocator, RetireQueue};
#[doc(hidden)]
pub use msg::MessageMeta;
pub use plugin::{
    Registrar, ViewPlugin, ViewSession, create_view_instance, read_static_cstr, view_destroy,
    view_flags, view_settings_updated, view_update,
};
pub use service::{CreateService, Service, ServiceHandle, Services};
pub use settings::{
    RV_SETTING_BOOL, RV_SETTING_FLOAT, RV_SETTING_INT, RV_SETTING_INT_CHOICE,
    RV_SETTING_STR_CHOICE, RV_SETTING_STRING, RV_SETTING_VEC2, RV_SETTING_VEC3,
    RvSettingEntry, RvSettingIntChoice, RvSettingResult, RvSettingStrChoice, RvSettingsVtable,
    SETTINGS_SERVICE_NAME, SettingDesc, SettingsFacade, SettingsService,
};

/// Contiguous batch of serialized schema-defined messages.
#[derive(Default)]
pub struct Queue {
    builder: Builder,
    entries: Vec<Entry>,
}

struct Entry {
    id: u64,
    start: usize,
    end: usize,
}

impl Queue {
    /// Appends a typed message of type `M`, populated by `fill`.
    ///
    /// Uses an isolated per-message [`Builder`] so `fill` cannot overwrite previously queued
    /// messages or leave partial bytes in the queue on panic.
    pub fn push<M: Message>(&mut self, fill: impl FnOnce(&mut Builder)) {
        let mut msg_builder = Builder::new();
        fill(&mut msg_builder);
        self.push_raw(M::message().id, msg_builder.as_bytes());
    }

    /// Appends an already-serialized message payload tagged with `id`.
    pub fn push_raw(&mut self, id: u64, bytes: &[u8]) {
        let start = self.builder.append_message(bytes);
        self.entries.push(Entry {
            id,
            start,
            end: self.builder.len(),
        });
    }

    /// Iterates over `(message_id, payload_bytes)` in insertion order.
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = (u64, &[u8])> {
        let bytes = self.builder.as_bytes();
        self.entries
            .iter()
            .map(move |entry| (entry.id, &bytes[entry.start..entry.end]))
    }

    /// Populates `refs` with raw [`RvMessage`] descriptors borrowing `self`.
    pub fn refs<'a>(&'a self, refs: &'a mut Vec<RvMessage>) -> Messages<'a> {
        refs.clear();
        refs.extend(self.iter().map(|(id, bytes)| RvMessage {
            id,
            data: bytes.as_ptr(),
            len: bytes.len() as u64,
        }));
        Messages {
            items: refs.as_ptr(),
            count: refs.len(),
            _borrow: PhantomData,
        }
    }

    /// Returns the number of queued messages.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` when no messages are queued.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Removes all queued messages while retaining backing storage.
    pub fn clear(&mut self) {
        self.builder.clear();
        self.entries.clear();
    }
}

/// Borrowed slice of serialized messages crossing the session boundary.
#[derive(Clone, Copy)]
pub struct Messages<'a> {
    items: *const RvMessage,
    count: usize,
    _borrow: PhantomData<&'a [u8]>,
}

impl<'a> Messages<'a> {
    /// Returns an empty message slice.
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            items: ptr::null(),
            count: 0,
            _borrow: PhantomData,
        }
    }

    /// Wraps a raw [`RvMessages`] descriptor.
    ///
    /// # Safety
    /// When `raw.count > 0`, `raw.items` must point to `raw.count` valid [`RvMessage`] entries
    /// whose byte slices remain live, aligned, and immutable for `'a`.
    #[must_use]
    pub unsafe fn from_ffi(raw: RvMessages) -> Self {
        Self {
            items: raw.items,
            count: usize::try_from(raw.count).unwrap_or(0),
            _borrow: PhantomData,
        }
    }

    /// Converts this slice to its raw C ABI representation.
    #[must_use]
    pub fn as_ffi(self) -> RvMessages {
        RvMessages {
            items: self.items,
            count: self.count as u64,
        }
    }

    /// Number of messages in the slice.
    #[must_use]
    pub fn len(self) -> usize {
        self.count
    }

    /// Returns `true` if the slice contains no messages.
    #[must_use]
    pub fn is_empty(self) -> bool {
        self.count == 0
    }

    /// Iterates over `(message_id, payload_bytes)`.
    ///
    /// Entries with invalid pointer/length pairs (null with non-zero length, or length exceeding
    /// `isize::MAX`) are skipped.
    pub fn iter(self) -> impl Iterator<Item = (u64, &'a [u8])> {
        (0..self.count).filter_map(move |i| {
            // SAFETY: `i < self.count`; caller guaranteed valid `RvMessage` entries.
            let item = unsafe { *self.items.add(i) };
            let bytes = plugin::message_bytes(item)?;
            Some((item.id, bytes))
        })
    }
}

/// Verifies and decodes a serialized message payload if its `id` matches `M`.
#[must_use]
pub fn cast<M: Message>(id: u64, bytes: &[u8]) -> Option<M::View<'_>> {
    (id == M::message().id)
        .then(|| msg::view::<M>(bytes).ok())
        .flatten()
}

/// Implemented by every Retrovert UI view (statically registered or dynamically loaded).
pub trait View: 'static {
    /// Renders one frame and exchanges commands/events through `session`.
    fn update(&mut self, session: &ViewSession<'_>);

    /// Called by the host when one or more settings changed.
    fn settings_updated(&mut self, _session: &ViewSession<'_>) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ffi::{RvSession, RvViewPlugin};
    use std::ffi::CStr;
    use std::num::NonZeroU64;

    #[test]
    fn generation_allocator_and_retire_queue_advance_monotonically() {
        let mut alloc = GenerationAllocator::new();
        let g1 = alloc.allocate();
        let g2 = alloc.allocate();
        assert_eq!((g1, g2, alloc.current()), (1, 2, 2));
        assert!(!alloc.is_released(g1));

        let mut retired = RetireQueue::new();
        retired.push(g2, "two");
        retired.push(g1, "one");
        assert_eq!(retired.drain_released(g1), vec!["one"]);
        assert_eq!(alloc.advance_released(99), 2);
        assert!(alloc.is_released(g2));
        assert_eq!(retired.drain_released(2), vec!["two"]);
        assert!(retired.is_empty());
    }

    #[test]
    fn rv_view_plugin_and_session_smoke() {
        struct DummyView;
        impl View for DummyView {
            fn update(&mut self, _session: &ViewSession<'_>) {}
        }

        let plugin = ViewPlugin::new("retrovert.dummy", "Dummy", |_| Some(DummyView))
            .with_flags(view_flags::WORKS_WITHOUT_SESSION);
        let raw: *const RvViewPlugin = plugin.as_raw();
        // SAFETY: `plugin` is alive and on the stack.
        let desc = unsafe { &*raw };
        assert_eq!(
            // SAFETY: `desc.name` points to `plugin`'s live NUL-terminated `CString`.
            unsafe { CStr::from_ptr(desc.name) }.to_str().ok(),
            Some("retrovert.dummy")
        );
        assert_eq!(
            // SAFETY: `c"retrovert.static"` has static storage duration.
            unsafe { read_static_cstr(c"retrovert.static".as_ptr()) },
            Some("retrovert.static")
        );
        assert_eq!(desc.flags, view_flags::WORKS_WITHOUT_SESSION);
        assert_eq!(desc.reserved, 0);

        let raw_session = RvSession {
            ctx: ptr::null_mut(),
            latest: None,
            send: None,
            event_at: None,
        };
        // SAFETY: exercised with a valid empty `RvSession` on the current thread.
        unsafe {
            let inst = create_view_instance(None, ptr::null_mut(), |_| Some(DummyView));
            assert!(!inst.is_null());
            assert_eq!(view_update::<DummyView>(inst, &raw const raw_session), 0);
            view_destroy::<DummyView>(inst);
        }
    }

    #[derive(Clone, Copy)]
    struct TestMsg;
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct TestView<'a>(&'a [u8]);

    static TEST_STRUCT: msg::StructMeta = msg::StructMeta {
        name: "test.msg",
        size: 0,
        align: 1,
        fields: &[],
    };
    static TEST_META: MessageMeta = MessageMeta {
        id: 0x1234,
        name: "test.msg",
        kind: msg::Kind::Command,
        body: &TEST_STRUCT,
    };

    impl<'a> msg::View<'a> for TestView<'a> {
        fn meta() -> &'static msg::StructMeta {
            &TEST_STRUCT
        }
        unsafe fn from_verified_unchecked(buf: &'a [u8], at: usize) -> Self {
            Self(&buf[at..])
        }
    }

    impl Message for TestMsg {
        type View<'a> = TestView<'a>;
        fn message() -> &'static MessageMeta {
            &TEST_META
        }
    }

    #[test]
    fn queue_push_isolates_prior_messages() {
        let mut queue = Queue::default();
        queue.push::<TestMsg>(|b| {
            let slot = b.alloc(4, 4);
            b.put::<u32>(slot, 0xAAAA_BBBB);
        });
        queue.push::<TestMsg>(|b| {
            let slot = b.alloc(4, 4);
            // Attempt to overwrite offset 0 in the callback; must affect only this message.
            b.put::<u32>(0, 0xDEAD_BEEF);
            assert_eq!(slot, 0);
        });

        let items: Vec<(u64, Vec<u8>)> = queue
            .iter()
            .map(|(id, bytes)| (id, bytes.to_vec()))
            .collect();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].1, 0xAAAA_BBBBu32.to_le_bytes());
        assert_eq!(items[1].1, 0xDEAD_BEEFu32.to_le_bytes());

        let mut refs = Vec::new();
        let msgs = queue.refs(&mut refs);
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs.iter().count(), 2);
    }

    #[test]
    fn messages_iter_skips_null_and_oversized_entries() {
        let payload = [1u8, 2, 3];
        let empty = [0u8; 0];
        let raw_items = [
            RvMessage {
                id: 1,
                data: ptr::null(),
                len: 0,
            },
            RvMessage {
                id: 2,
                data: ptr::null(),
                len: 4,
            },
            RvMessage {
                id: 3,
                data: payload.as_ptr(),
                len: (isize::MAX as u64) + 1,
            },
            RvMessage {
                id: 4,
                data: empty.as_ptr(),
                len: 0,
            },
            RvMessage {
                id: 5,
                data: payload.as_ptr(),
                len: payload.len() as u64,
            },
        ];
        let raw = RvMessages {
            items: raw_items.as_ptr(),
            count: raw_items.len() as u64,
        };
        // SAFETY: `raw_items` lives for the duration of this test; entries 2 and 3 are rejected
        // by `message_bytes` before calling `from_raw_parts`.
        let msgs = unsafe { Messages::from_ffi(raw) };
        let valid: Vec<(u64, &[u8])> = msgs.iter().collect();
        assert_eq!(valid, vec![(4, &[][..]), (5, &payload[..])]);
    }

    #[test]
    fn cast_checks_message_id() {
        assert_eq!(
            cast::<TestMsg>(0x1234, &[9, 8]),
            Some(TestView(&[9u8, 8][..]))
        );
        assert_eq!(cast::<TestMsg>(0x9999, &[9, 8]), None);
    }

    struct DummyService;
    // SAFETY: copies an aligned `u64` value; valid during creation and update.
    unsafe impl Service for DummyService {
        type Raw = u64;
        type Facade<'a> = u64;
        const SERVICE_NAME: &'static CStr = c"test.dummy.v1";
        unsafe fn from_raw(raw: &Self::Raw) -> Self::Facade<'_> {
            *raw
        }
    }
    // SAFETY: `DummyService` does not depend on an active UI frame.
    unsafe impl CreateService for DummyService {}

    unsafe extern "C" fn dummy_get(
        host: *mut std::ffi::c_void,
        _name: *const std::ffi::c_char,
    ) -> *const std::ffi::c_void {
        host.cast_const()
    }

    #[test]
    #[should_panic(expected = "different view instance")]
    fn view_session_rejects_foreign_service_handle() {
        let dummy_vtable: u64 = 0;
        let owner_a = NonZeroU64::new(10).unwrap_or(NonZeroU64::MIN);
        let owner_b = NonZeroU64::new(20).unwrap_or(NonZeroU64::MIN);
        // SAFETY: `dummy_vtable` lives for this test and `dummy_get` returns its aligned address.
        let services = unsafe {
            Services::with_owner(
                Some(dummy_get),
                (&raw const dummy_vtable).cast_mut().cast(),
                owner_a,
            )
        };
        let Some(handle) = services.get::<DummyService>() else {
            panic!("failed to acquire DummyService handle");
        };
        let raw_session = RvSession {
            ctx: ptr::null_mut(),
            latest: None,
            send: None,
            event_at: None,
        };
        // SAFETY: empty session lives for this call.
        let session = unsafe { ViewSession::from_raw(&raw_session, owner_b) };
        let _ = session.service(&handle);
    }

    #[test]
    fn view_settings_updated_handles_null_and_panic() {
        struct PanicView;
        impl View for PanicView {
            fn update(&mut self, _: &ViewSession<'_>) {}
            fn settings_updated(&mut self, _: &ViewSession<'_>) {
                panic!("boom");
            }
        }

        let raw_session = RvSession {
            ctx: ptr::null_mut(),
            latest: None,
            send: None,
            event_at: None,
        };
        // SAFETY: exercised with null and live instance pointers on the current thread.
        unsafe {
            assert_eq!(
                view_settings_updated::<PanicView>(ptr::null_mut(), &raw const raw_session),
                -1
            );
            let inst = create_view_instance(None, ptr::null_mut(), |_| Some(PanicView));
            assert!(!inst.is_null());
            assert_eq!(view_settings_updated::<PanicView>(inst, ptr::null()), -1);
            assert_eq!(
                view_settings_updated::<PanicView>(inst, &raw const raw_session),
                -1
            );
            view_destroy::<PanicView>(inst);
        }
    }

    #[test]
    #[should_panic(expected = "different view instance")]
    fn services_borrow_rejects_foreign_owner() {
        let vtable: u64 = 7;
        let owner_a = NonZeroU64::new(11).unwrap_or(NonZeroU64::MIN);
        let owner_b = NonZeroU64::new(22).unwrap_or(NonZeroU64::MIN);
        // SAFETY: `vtable` lives for this test.
        let services_a = unsafe {
            Services::with_owner(
                Some(dummy_get),
                (&raw const vtable).cast_mut().cast(),
                owner_a,
            )
        };
        let Some(handle) = services_a.get::<DummyService>() else {
            panic!("failed to acquire DummyService handle");
        };
        // SAFETY: `vtable` lives for this test.
        let services_b = unsafe {
            Services::with_owner(
                Some(dummy_get),
                (&raw const vtable).cast_mut().cast(),
                owner_b,
            )
        };
        let _ = services_b.borrow(&handle);
    }

    #[test]
    fn settings_abi_layout_sanity() {
        use std::mem::{align_of, offset_of, size_of};
        let ptr_sz = size_of::<*const std::ffi::c_char>();
        for (actual, expected) in [
            (offset_of!(RvSettingIntChoice, name), 0),
            (offset_of!(RvSettingIntChoice, value), ptr_sz),
            (size_of::<RvSettingIntChoice>(), ptr_sz * 2),
            (offset_of!(RvSettingStrChoice, name), 0),
            (offset_of!(RvSettingStrChoice, value), ptr_sz),
            (size_of::<RvSettingStrChoice>(), ptr_sz * 2),
        ] {
            assert_eq!(actual, expected);
        }

        let tail = ptr_sz * 4 + 56;
        for (actual, expected) in [
            (offset_of!(RvSettingEntry, id), 0),
            (offset_of!(RvSettingEntry, name), ptr_sz),
            (offset_of!(RvSettingEntry, desc), ptr_sz * 2),
            (offset_of!(RvSettingEntry, group), ptr_sz * 3),
            (offset_of!(RvSettingEntry, kind), ptr_sz * 4),
            (offset_of!(RvSettingEntry, has_range), ptr_sz * 4 + 4),
            (offset_of!(RvSettingEntry, bool_default), ptr_sz * 4 + 5),
            (offset_of!(RvSettingEntry, reserved), ptr_sz * 4 + 6),
            (offset_of!(RvSettingEntry, int_default), ptr_sz * 4 + 8),
            (offset_of!(RvSettingEntry, int_min), ptr_sz * 4 + 12),
            (offset_of!(RvSettingEntry, int_max), ptr_sz * 4 + 16),
            (offset_of!(RvSettingEntry, float_default), ptr_sz * 4 + 20),
            (offset_of!(RvSettingEntry, float_min), ptr_sz * 4 + 32),
            (offset_of!(RvSettingEntry, float_max), ptr_sz * 4 + 44),
            (offset_of!(RvSettingEntry, str_default), tail),
            (offset_of!(RvSettingEntry, int_choices), tail + ptr_sz),
            (
                offset_of!(RvSettingEntry, int_choices_count),
                tail + ptr_sz * 2,
            ),
            (offset_of!(RvSettingEntry, str_choices), tail + ptr_sz * 2 + 8),
            (
                offset_of!(RvSettingEntry, str_choices_count),
                tail + ptr_sz * 3 + 8,
            ),
            (size_of::<RvSettingEntry>(), tail + ptr_sz * 3 + 16),
        ] {
            assert_eq!(actual, expected);
        }

        assert_eq!(
            align_of::<RvSettingsVtable>(),
            align_of::<*mut std::ffi::c_void>()
        );
        let vtable_offsets = [
            offset_of!(RvSettingsVtable, ctx),
            offset_of!(RvSettingsVtable, register),
            offset_of!(RvSettingsVtable, get_bool),
            offset_of!(RvSettingsVtable, get_int),
            offset_of!(RvSettingsVtable, get_float),
            offset_of!(RvSettingsVtable, get_vec2),
            offset_of!(RvSettingsVtable, get_vec3),
            offset_of!(RvSettingsVtable, get_string),
            offset_of!(RvSettingsVtable, set_bool),
            offset_of!(RvSettingsVtable, set_int),
            offset_of!(RvSettingsVtable, set_float),
            offset_of!(RvSettingsVtable, set_vec2),
            offset_of!(RvSettingsVtable, set_vec3),
            offset_of!(RvSettingsVtable, set_string),
        ];
        for (idx, offset) in vtable_offsets.into_iter().enumerate() {
            assert_eq!(offset, ptr_sz * idx);
        }
        assert_eq!(size_of::<RvSettingsVtable>(), ptr_sz * vtable_offsets.len());
    }
}
