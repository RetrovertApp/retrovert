//! Declarative settings host service (`retrovert.settings.v1`) for Retrovert UI views.
//!
//! Exposes a C-ABI vtable ([`RvSettingsVtable`]) so both C/C++ and Rust plugins can
//! register declarative settings once and read (or optionally update) typed values
//! without building their own settings UI.

use std::ffi::{CString, c_char, c_void};
use std::ptr;

use crate::service::{CreateService, Service};

/// Versioned service identifier for the host settings service.
pub const SETTINGS_SERVICE_NAME: &std::ffi::CStr = c"retrovert.settings.v1";

/// Setting entry kind tags for `retrovert.settings.v1` (`0x1000..=0x1004` match
/// `retrovert/settings.h`; `0x1005..=0x1007` are view-service-specific).
pub const RV_SETTING_FLOAT: u32 = 0x1000;
/// Signed 32-bit integer setting.
pub const RV_SETTING_INT: u32 = 0x1001;
/// Boolean toggle setting.
pub const RV_SETTING_BOOL: u32 = 0x1002;
/// Integer restricted to a labeled choice list.
pub const RV_SETTING_INT_CHOICE: u32 = 0x1003;
/// String restricted to a labeled choice list.
pub const RV_SETTING_STR_CHOICE: u32 = 0x1004;
/// Free-form UTF-8 string setting.
pub const RV_SETTING_STRING: u32 = 0x1005;
/// 2D floating-point vector setting (`[f32; 2]`).
pub const RV_SETTING_VEC2: u32 = 0x1006;
/// 3D floating-point vector setting (`[f32; 3]`).
pub const RV_SETTING_VEC3: u32 = 0x1007;

/// Result code returned by [`RvSettingsVtable`] callbacks.
#[repr(i32)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum RvSettingResult {
    /// Operation succeeded.
    Ok = 0,
    /// Setting id was not found in the module.
    NotFound = 1,
    /// A duplicate setting id was passed during registration.
    DuplicatedId = 2,
    /// Setting exists with a different value type.
    WrongType = 3,
    /// Module id has not been registered.
    ModuleNotFound = 4,
    /// Value is outside the declared range or non-finite.
    OutOfRange = 5,
    /// Invalid arguments (null pointer, invalid UTF-8, etc.).
    Invalid = 6,
}

impl RvSettingResult {
    /// Converts a raw C status code to [`RvSettingResult`].
    #[must_use]
    pub const fn from_i32(code: i32) -> Self {
        match code {
            0 => Self::Ok,
            1 => Self::NotFound,
            2 => Self::DuplicatedId,
            3 => Self::WrongType,
            4 => Self::ModuleNotFound,
            5 => Self::OutOfRange,
            _ => Self::Invalid,
        }
    }
}

/// One labeled integer choice in [`RvSettingEntry`].
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct RvSettingIntChoice {
    /// Display label (NUL-terminated UTF-8).
    pub name: *const c_char,
    /// Integer value represented by this choice.
    pub value: i32,
}

/// One labeled string choice in [`RvSettingEntry`].
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct RvSettingStrChoice {
    /// Display label (NUL-terminated UTF-8).
    pub name: *const c_char,
    /// String value represented by this choice (NUL-terminated UTF-8).
    pub value: *const c_char,
}

/// C-ABI declarative descriptor for a single plugin setting row.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct RvSettingEntry {
    /// Stable setting identifier unique within the module (NUL-terminated UTF-8).
    pub id: *const c_char,
    /// Human-readable label (NUL-terminated UTF-8).
    pub name: *const c_char,
    /// Optional description (NUL-terminated UTF-8, or null).
    pub desc: *const c_char,
    /// Optional UI group heading (NUL-terminated UTF-8, or null).
    pub group: *const c_char,
    /// One of `RV_SETTING_*`.
    pub kind: u32,
    /// Non-zero when min/max range fields are active.
    pub has_range: u8,
    /// Default boolean value (non-zero = true) for `RV_SETTING_BOOL`.
    pub bool_default: u8,
    /// Reserved alignment padding; must be zero.
    pub reserved: [u8; 2],
    /// Default integer value for `RV_SETTING_INT` and `RV_SETTING_INT_CHOICE`.
    pub int_default: i32,
    /// Inclusive minimum for `RV_SETTING_INT`.
    pub int_min: i32,
    /// Inclusive maximum for `RV_SETTING_INT`.
    pub int_max: i32,
    /// Default float/vec value (`[0]` for float, `[0..2]` for vec2, `[0..3]` for vec3).
    pub float_default: [f32; 3],
    /// Inclusive minimum for float/vec2/vec3.
    pub float_min: [f32; 3],
    /// Inclusive maximum for float/vec2/vec3.
    pub float_max: [f32; 3],
    /// Default string for `RV_SETTING_STRING` and `RV_SETTING_STR_CHOICE`.
    pub str_default: *const c_char,
    /// Choice array for `RV_SETTING_INT_CHOICE`.
    pub int_choices: *const RvSettingIntChoice,
    /// Number of entries in `int_choices`.
    pub int_choices_count: u64,
    /// Choice array for `RV_SETTING_STR_CHOICE`.
    pub str_choices: *const RvSettingStrChoice,
    /// Number of entries in `str_choices`.
    pub str_choices_count: u64,
}

impl Default for RvSettingEntry {
    fn default() -> Self {
        Self {
            id: ptr::null(),
            name: ptr::null(),
            desc: ptr::null(),
            group: ptr::null(),
            kind: 0,
            has_range: 0,
            bool_default: 0,
            reserved: [0; 2],
            int_default: 0,
            int_min: 0,
            int_max: 0,
            float_default: [0.0; 3],
            float_min: [0.0; 3],
            float_max: [0.0; 3],
            str_default: ptr::null(),
            int_choices: ptr::null(),
            int_choices_count: 0,
            str_choices: ptr::null(),
            str_choices_count: 0,
        }
    }
}

/// Raw `#[repr(C)]` vtable served by the host for `retrovert.settings.v1`.
///
/// # C ABI Contract
/// - All callbacks must be invoked serially on the UI thread with `ctx` from this table.
/// - All non-null string pointers must be valid NUL-terminated UTF-8 for the duration of the call.
/// - Typed output/input buffers (`out`, `value`, `entries`, choice arrays) must be non-null,
///   properly aligned, and live for the duration of the call — except `entries` / choice arrays
///   when their count is `0`, and `get_string`'s `buf` when probing length with `buf_len == 0`.
/// - Booleans cross the ABI as `u8` (`0` = false, non-zero = true) to avoid invalid-byte UB.
/// - Note: [`RvSettingResult`] codes are specific to `retrovert.settings.v1` and differ from
///   playback `RVSettingsResult` in `retrovert/settings.h`.
#[repr(C)]
pub struct RvSettingsVtable {
    /// Opaque host context pointer passed to every callback.
    pub ctx: *mut c_void,
    /// Registers a module's declarative settings table.
    pub register: Option<
        unsafe extern "C" fn(
            ctx: *mut c_void,
            module_id: *const c_char,
            display_name: *const c_char,
            category: *const c_char,
            entries: *const RvSettingEntry,
            count: u64,
        ) -> i32,
    >,
    /// Reads a boolean setting (`0` = false, `1` = true).
    pub get_bool: Option<
        unsafe extern "C" fn(
            ctx: *mut c_void,
            module_id: *const c_char,
            id: *const c_char,
            out: *mut u8,
        ) -> i32,
    >,
    /// Reads an integer or integer-choice setting.
    pub get_int: Option<
        unsafe extern "C" fn(
            ctx: *mut c_void,
            module_id: *const c_char,
            id: *const c_char,
            out: *mut i32,
        ) -> i32,
    >,
    /// Reads a float setting.
    pub get_float: Option<
        unsafe extern "C" fn(
            ctx: *mut c_void,
            module_id: *const c_char,
            id: *const c_char,
            out: *mut f32,
        ) -> i32,
    >,
    /// Reads a `Vec2` (`[f32; 2]`) setting into a 2-float output buffer.
    pub get_vec2: Option<
        unsafe extern "C" fn(
            ctx: *mut c_void,
            module_id: *const c_char,
            id: *const c_char,
            out: *mut f32,
        ) -> i32,
    >,
    /// Reads a `Vec3` (`[f32; 3]`) setting into a 3-float output buffer.
    pub get_vec3: Option<
        unsafe extern "C" fn(
            ctx: *mut c_void,
            module_id: *const c_char,
            id: *const c_char,
            out: *mut f32,
        ) -> i32,
    >,
    /// Reads a UTF-8 string setting into `buf`, writing the full byte length to `out_len`.
    pub get_string: Option<
        unsafe extern "C" fn(
            ctx: *mut c_void,
            module_id: *const c_char,
            id: *const c_char,
            buf: *mut u8,
            buf_len: u64,
            out_len: *mut u64,
        ) -> i32,
    >,
    /// Updates a boolean setting in the global store (`0` = false, non-zero = true).
    pub set_bool: Option<
        unsafe extern "C" fn(
            ctx: *mut c_void,
            module_id: *const c_char,
            id: *const c_char,
            value: u8,
        ) -> i32,
    >,
    /// Updates an integer or integer-choice setting in the global store.
    pub set_int: Option<
        unsafe extern "C" fn(
            ctx: *mut c_void,
            module_id: *const c_char,
            id: *const c_char,
            value: i32,
        ) -> i32,
    >,
    /// Updates a float setting in the global store.
    pub set_float: Option<
        unsafe extern "C" fn(
            ctx: *mut c_void,
            module_id: *const c_char,
            id: *const c_char,
            value: f32,
        ) -> i32,
    >,
    /// Updates a `Vec2` setting in the global store from a 2-float input buffer.
    pub set_vec2: Option<
        unsafe extern "C" fn(
            ctx: *mut c_void,
            module_id: *const c_char,
            id: *const c_char,
            value: *const f32,
        ) -> i32,
    >,
    /// Updates a `Vec3` setting in the global store from a 3-float input buffer.
    pub set_vec3: Option<
        unsafe extern "C" fn(
            ctx: *mut c_void,
            module_id: *const c_char,
            id: *const c_char,
            value: *const f32,
        ) -> i32,
    >,
    /// Updates a string setting in the global store.
    pub set_string: Option<
        unsafe extern "C" fn(
            ctx: *mut c_void,
            module_id: *const c_char,
            id: *const c_char,
            value: *const c_char,
        ) -> i32,
    >,
}

/// Marker type for acquiring [`SettingsFacade`] via [`crate::Services::get`].
pub struct SettingsService;

// SAFETY: `RvSettingsVtable` matches the `retrovert.settings.v1` host vtable layout and
// `SettingsFacade` only invokes its callbacks on the UI thread for the lifetime of `&'a RvSettingsVtable`.
unsafe impl Service for SettingsService {
    type Raw = RvSettingsVtable;
    type Facade<'a> = SettingsFacade<'a>;
    const SERVICE_NAME: &'static std::ffi::CStr = SETTINGS_SERVICE_NAME;

    unsafe fn from_raw(raw: &Self::Raw) -> Self::Facade<'_> {
        SettingsFacade { raw }
    }
}

// SAFETY: `SettingsService` does not depend on an active UI frame and is explicitly designed
// to be registered and read during view creation on the UI thread.
unsafe impl CreateService for SettingsService {}

/// Safe Rust builder describing a single declarative setting to register.
#[derive(Clone, Debug)]
pub struct SettingDesc {
    id: String,
    name: String,
    desc: String,
    group: String,
    kind: SettingDescKind,
}

#[derive(Clone, Debug)]
enum SettingDescKind {
    Bool(bool),
    Int {
        default: i32,
        range: Option<(i32, i32)>,
    },
    Float {
        default: f32,
        range: Option<(f32, f32)>,
    },
    Vec2 {
        default: [f32; 2],
        range: Option<([f32; 2], [f32; 2])>,
    },
    Vec3 {
        default: [f32; 3],
        range: Option<([f32; 3], [f32; 3])>,
    },
    IntChoice {
        default: i32,
        choices: Vec<(String, i32)>,
    },
    StrChoice {
        default: String,
        choices: Vec<(String, String)>,
    },
    Text(String),
}

impl SettingDesc {
    /// Creates a boolean setting descriptor.
    #[must_use]
    pub fn bool(id: &str, name: &str, default: bool) -> Self {
        Self::new(id, name, SettingDescKind::Bool(default))
    }

    /// Creates an integer setting descriptor with an optional inclusive `[min, max]` range.
    #[must_use]
    pub fn int(id: &str, name: &str, default: i32, range: Option<(i32, i32)>) -> Self {
        Self::new(id, name, SettingDescKind::Int { default, range })
    }

    /// Creates a float setting descriptor with an optional inclusive `[min, max]` range.
    #[must_use]
    pub fn float(id: &str, name: &str, default: f32, range: Option<(f32, f32)>) -> Self {
        Self::new(id, name, SettingDescKind::Float { default, range })
    }

    /// Creates a `Vec2` setting descriptor with optional per-axis inclusive `[min, max]` bounds.
    #[must_use]
    pub fn vec2(
        id: &str,
        name: &str,
        default: [f32; 2],
        range: Option<([f32; 2], [f32; 2])>,
    ) -> Self {
        Self::new(id, name, SettingDescKind::Vec2 { default, range })
    }

    /// Creates a `Vec3` setting descriptor with optional per-axis inclusive `[min, max]` bounds.
    #[must_use]
    pub fn vec3(
        id: &str,
        name: &str,
        default: [f32; 3],
        range: Option<([f32; 3], [f32; 3])>,
    ) -> Self {
        Self::new(id, name, SettingDescKind::Vec3 { default, range })
    }

    /// Creates a labeled integer-choice setting descriptor.
    #[must_use]
    pub fn int_choice(id: &str, name: &str, default: i32, choices: &[(&str, i32)]) -> Self {
        Self::new(
            id,
            name,
            SettingDescKind::IntChoice {
                default,
                choices: choices.iter().map(|(l, v)| ((*l).to_owned(), *v)).collect(),
            },
        )
    }

    /// Creates a labeled string-choice setting descriptor.
    #[must_use]
    pub fn str_choice(id: &str, name: &str, default: &str, choices: &[(&str, &str)]) -> Self {
        Self::new(
            id,
            name,
            SettingDescKind::StrChoice {
                default: default.to_owned(),
                choices: choices
                    .iter()
                    .map(|(l, v)| ((*l).to_owned(), (*v).to_owned()))
                    .collect(),
            },
        )
    }

    /// Creates a free-form string setting descriptor.
    #[must_use]
    pub fn string(id: &str, name: &str, default: &str) -> Self {
        Self::new(id, name, SettingDescKind::Text(default.to_owned()))
    }

    fn new(id: &str, name: &str, kind: SettingDescKind) -> Self {
        Self {
            id: id.to_owned(),
            name: name.to_owned(),
            desc: String::new(),
            group: String::new(),
            kind,
        }
    }

    /// Attaches a user-facing description shown in the settings UI.
    #[must_use]
    pub fn desc(mut self, desc: &str) -> Self {
        desc.clone_into(&mut self.desc);
        self
    }

    /// Attaches a UI group heading within the module.
    #[must_use]
    pub fn group(mut self, group: &str) -> Self {
        group.clone_into(&mut self.group);
        self
    }
}

/// Safe frame-scoped Rust facade over [`RvSettingsVtable`].
#[derive(Copy, Clone)]
pub struct SettingsFacade<'a> {
    raw: &'a RvSettingsVtable,
}

impl SettingsFacade<'_> {
    /// Registers a module's declarative settings table with the host.
    pub fn register(
        &self,
        module_id: &str,
        display_name: &str,
        category: Option<&str>,
        entries: &[SettingDesc],
    ) -> Result<(), RvSettingResult> {
        let Some(register_fn) = self.raw.register else {
            return Err(RvSettingResult::Invalid);
        };
        let c_module = CString::new(module_id).map_err(|_| RvSettingResult::Invalid)?;
        let c_display = CString::new(display_name).map_err(|_| RvSettingResult::Invalid)?;
        let c_category = match category {
            Some(cat) => Some(CString::new(cat).map_err(|_| RvSettingResult::Invalid)?),
            None => None,
        };

        let mut arena = RegisterArena::default();
        let mut raw_entries: Vec<RvSettingEntry> = Vec::with_capacity(entries.len());
        for entry in entries {
            raw_entries.push(arena.encode_entry(entry)?);
        }

        let cat_ptr = c_category.as_ref().map_or(ptr::null(), |c| c.as_ptr());
        // SAFETY: all CStrings and choice buffers in `arena` remain pinned and alive
        // until after `register_fn` returns.
        let status = unsafe {
            register_fn(
                self.raw.ctx,
                c_module.as_ptr(),
                c_display.as_ptr(),
                cat_ptr,
                raw_entries.as_ptr(),
                raw_entries.len() as u64,
            )
        };
        drop(arena);
        result_from_code(status)
    }

    fn with_keys<F, R>(
        &self,
        f: Option<F>,
        module_id: &str,
        id: &str,
        call: impl FnOnce(F, *mut c_void, *const c_char, *const c_char) -> R,
    ) -> Result<R, RvSettingResult> {
        let f = f.ok_or(RvSettingResult::Invalid)?;
        let c_mod = CString::new(module_id).map_err(|_| RvSettingResult::Invalid)?;
        let c_id = CString::new(id).map_err(|_| RvSettingResult::Invalid)?;
        Ok(call(f, self.raw.ctx, c_mod.as_ptr(), c_id.as_ptr()))
    }

    fn call_set<F>(
        self,
        f: Option<F>,
        module_id: &str,
        id: &str,
        call: impl FnOnce(F, *mut c_void, *const c_char, *const c_char) -> i32,
    ) -> Result<(), RvSettingResult> {
        result_from_code(self.with_keys(f, module_id, id, call)?)
    }

    fn get_scalar<T: Default>(
        &self,
        f: Option<unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char, *mut T) -> i32>,
        module_id: &str,
        id: &str,
    ) -> Option<T> {
        self.with_keys(f, module_id, id, |f, ctx, m, k| {
            let mut out = T::default();
            // SAFETY: valid vtable, NUL-terminated strings, and aligned `out` pointer.
            let status = unsafe { f(ctx, m, k, &raw mut out) };
            (status == RvSettingResult::Ok as i32).then_some(out)
        })
        .ok()
        .flatten()
    }

    fn get_vec<const N: usize>(
        &self,
        f: Option<unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char, *mut f32) -> i32>,
        module_id: &str,
        id: &str,
    ) -> Option<[f32; N]> {
        self.with_keys(f, module_id, id, |f, ctx, m, k| {
            let mut out = [0.0f32; N];
            // SAFETY: valid vtable, NUL-terminated strings, and `N`-float writable buffer.
            let status = unsafe { f(ctx, m, k, out.as_mut_ptr()) };
            (status == RvSettingResult::Ok as i32).then_some(out)
        })
        .ok()
        .flatten()
    }

    /// Reads a boolean setting value.
    #[must_use]
    pub fn get_bool(&self, module_id: &str, id: &str) -> Option<bool> {
        self.get_scalar(self.raw.get_bool, module_id, id)
            .map(|v| v != 0)
    }

    /// Reads an integer or integer-choice setting value.
    #[must_use]
    pub fn get_int(&self, module_id: &str, id: &str) -> Option<i32> {
        self.get_scalar(self.raw.get_int, module_id, id)
    }

    /// Reads a float setting value.
    #[must_use]
    pub fn get_float(&self, module_id: &str, id: &str) -> Option<f32> {
        self.get_scalar(self.raw.get_float, module_id, id)
    }

    /// Reads a `Vec2` setting value.
    #[must_use]
    pub fn get_vec2(&self, module_id: &str, id: &str) -> Option<[f32; 2]> {
        self.get_vec(self.raw.get_vec2, module_id, id)
    }

    /// Reads a `Vec3` setting value.
    #[must_use]
    pub fn get_vec3(&self, module_id: &str, id: &str) -> Option<[f32; 3]> {
        self.get_vec(self.raw.get_vec3, module_id, id)
    }

    /// Reads a UTF-8 string setting value.
    #[must_use]
    pub fn get_string(&self, module_id: &str, id: &str) -> Option<String> {
        self.with_keys(self.raw.get_string, module_id, id, |f, ctx, m, k| {
            let mut needed = 0u64;
            // SAFETY: probe required byte length with null buffer and zero capacity.
            let status = unsafe { f(ctx, m, k, ptr::null_mut(), 0, &raw mut needed) };
            if status != RvSettingResult::Ok as i32 {
                return None;
            }
            let len = usize::try_from(needed).ok()?;
            if len == 0 {
                return Some(String::new());
            }
            let mut buf = Vec::new();
            buf.try_reserve_exact(len).ok()?;
            buf.resize(len, 0);
            let mut written = 0u64;
            // SAFETY: `buf` has `len` writable bytes and `written` is a valid aligned pointer.
            let status = unsafe { f(ctx, m, k, buf.as_mut_ptr(), len as u64, &raw mut written) };
            if status != RvSettingResult::Ok as i32 {
                return None;
            }
            let actual = usize::try_from(written).ok()?;
            if actual > buf.len() {
                return None;
            }
            buf.truncate(actual);
            String::from_utf8(buf).ok()
        })
        .ok()
        .flatten()
    }

    /// Updates a boolean setting in the global host store.
    pub fn set_bool(&self, module_id: &str, id: &str, value: bool) -> Result<(), RvSettingResult> {
        self.call_set(self.raw.set_bool, module_id, id, |f, ctx, m, k| {
            // SAFETY: valid vtable and NUL-terminated strings.
            unsafe { f(ctx, m, k, u8::from(value)) }
        })
    }

    /// Updates an integer setting in the global host store.
    pub fn set_int(&self, module_id: &str, id: &str, value: i32) -> Result<(), RvSettingResult> {
        self.call_set(self.raw.set_int, module_id, id, |f, ctx, m, k| {
            // SAFETY: valid vtable and NUL-terminated strings.
            unsafe { f(ctx, m, k, value) }
        })
    }

    /// Updates a float setting in the global host store.
    pub fn set_float(&self, module_id: &str, id: &str, value: f32) -> Result<(), RvSettingResult> {
        self.call_set(self.raw.set_float, module_id, id, |f, ctx, m, k| {
            // SAFETY: valid vtable and NUL-terminated strings.
            unsafe { f(ctx, m, k, value) }
        })
    }

    /// Updates a `Vec2` setting in the global host store.
    pub fn set_vec2(
        &self,
        module_id: &str,
        id: &str,
        value: [f32; 2],
    ) -> Result<(), RvSettingResult> {
        self.call_set(self.raw.set_vec2, module_id, id, |f, ctx, m, k| {
            // SAFETY: valid vtable, NUL-terminated strings, and 2-float readable buffer.
            unsafe { f(ctx, m, k, value.as_ptr()) }
        })
    }

    /// Updates a `Vec3` setting in the global host store.
    pub fn set_vec3(
        &self,
        module_id: &str,
        id: &str,
        value: [f32; 3],
    ) -> Result<(), RvSettingResult> {
        self.call_set(self.raw.set_vec3, module_id, id, |f, ctx, m, k| {
            // SAFETY: valid vtable, NUL-terminated strings, and 3-float readable buffer.
            unsafe { f(ctx, m, k, value.as_ptr()) }
        })
    }

    /// Updates a string setting in the global host store.
    pub fn set_string(&self, module_id: &str, id: &str, value: &str) -> Result<(), RvSettingResult> {
        self.with_keys(self.raw.set_string, module_id, id, |f, ctx, m, k| {
            let c_val = CString::new(value).map_err(|_| RvSettingResult::Invalid)?;
            // SAFETY: valid vtable and NUL-terminated strings.
            result_from_code(unsafe { f(ctx, m, k, c_val.as_ptr()) })
        })?
    }
}

/// Owns raw heap-allocated C strings (via `CString::into_raw`) and choice arrays
/// for the duration of a single `register` FFI call, avoiding Stacked Borrows
/// pointer invalidation from moving `CString` values after deriving pointers.
#[derive(Default)]
struct RegisterArena {
    strings: Vec<*mut c_char>,
    int_choices: Vec<Vec<RvSettingIntChoice>>,
    str_choices: Vec<Vec<RvSettingStrChoice>>,
}

impl Drop for RegisterArena {
    fn drop(&mut self) {
        for ptr in self.strings.drain(..) {
            // SAFETY: every pointer in `self.strings` was produced by `CString::into_raw`
            // and is reclaimed exactly once here after the FFI call completes.
            unsafe {
                drop(CString::from_raw(ptr));
            }
        }
    }
}

impl RegisterArena {
    fn push_str(&mut self, value: &str) -> Result<*const c_char, RvSettingResult> {
        let raw = CString::new(value)
            .map_err(|_| RvSettingResult::Invalid)?
            .into_raw();
        self.strings.push(raw);
        Ok(raw.cast_const())
    }

    fn push_opt_str(&mut self, value: &str) -> Result<*const c_char, RvSettingResult> {
        if value.is_empty() {
            Ok(ptr::null())
        } else {
            self.push_str(value)
        }
    }

    fn encode_entry(&mut self, entry: &SettingDesc) -> Result<RvSettingEntry, RvSettingResult> {
        let mut raw = RvSettingEntry {
            id: self.push_str(&entry.id)?,
            name: self.push_str(&entry.name)?,
            desc: self.push_opt_str(&entry.desc)?,
            group: self.push_opt_str(&entry.group)?,
            ..RvSettingEntry::default()
        };

        match &entry.kind {
            SettingDescKind::Bool(v) => {
                raw.kind = RV_SETTING_BOOL;
                raw.bool_default = u8::from(*v);
            }
            SettingDescKind::Int { default, range } => {
                raw.kind = RV_SETTING_INT;
                raw.int_default = *default;
                if let Some((lo, hi)) = range {
                    raw.has_range = 1;
                    raw.int_min = *lo;
                    raw.int_max = *hi;
                }
            }
            SettingDescKind::Float { default, range } => {
                raw.kind = RV_SETTING_FLOAT;
                raw.float_default[0] = *default;
                if let Some((lo, hi)) = range {
                    raw.has_range = 1;
                    raw.float_min[0] = *lo;
                    raw.float_max[0] = *hi;
                }
            }
            SettingDescKind::Vec2 { default, range } => {
                raw.kind = RV_SETTING_VEC2;
                raw.float_default[0] = default[0];
                raw.float_default[1] = default[1];
                if let Some((lo, hi)) = range {
                    raw.has_range = 1;
                    raw.float_min[0] = lo[0];
                    raw.float_min[1] = lo[1];
                    raw.float_max[0] = hi[0];
                    raw.float_max[1] = hi[1];
                }
            }
            SettingDescKind::Vec3 { default, range } => {
                raw.kind = RV_SETTING_VEC3;
                raw.float_default = *default;
                if let Some((lo, hi)) = range {
                    raw.has_range = 1;
                    raw.float_min = *lo;
                    raw.float_max = *hi;
                }
            }
            SettingDescKind::IntChoice { default, choices } => {
                raw.kind = RV_SETTING_INT_CHOICE;
                raw.int_default = *default;
                let mut raw_choices = Vec::with_capacity(choices.len());
                for (label, val) in choices {
                    raw_choices.push(RvSettingIntChoice {
                        name: self.push_str(label)?,
                        value: *val,
                    });
                }
                raw.int_choices = raw_choices.as_ptr();
                raw.int_choices_count = raw_choices.len() as u64;
                self.int_choices.push(raw_choices);
            }
            SettingDescKind::StrChoice { default, choices } => {
                raw.kind = RV_SETTING_STR_CHOICE;
                raw.str_default = self.push_str(default)?;
                let mut raw_choices = Vec::with_capacity(choices.len());
                for (label, val) in choices {
                    raw_choices.push(RvSettingStrChoice {
                        name: self.push_str(label)?,
                        value: self.push_str(val)?,
                    });
                }
                raw.str_choices = raw_choices.as_ptr();
                raw.str_choices_count = raw_choices.len() as u64;
                self.str_choices.push(raw_choices);
            }
            SettingDescKind::Text(default) => {
                raw.kind = RV_SETTING_STRING;
                raw.str_default = self.push_str(default)?;
            }
        }
        Ok(raw)
    }
}

const fn result_from_code(code: i32) -> Result<(), RvSettingResult> {
    match RvSettingResult::from_i32(code) {
        RvSettingResult::Ok => Ok(()),
        err => Err(err),
    }
}
