//! Host-side `retrovert.settings.v1` vtable backed by [`settings_store::SettingsStore`].

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::ffi::{CStr, c_char, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;

use retrovert_view_api::{
    RV_SETTING_BOOL, RV_SETTING_FLOAT, RV_SETTING_INT, RV_SETTING_INT_CHOICE,
    RV_SETTING_STR_CHOICE, RV_SETTING_STRING, RV_SETTING_VEC2, RV_SETTING_VEC3, RvSettingEntry,
    RvSettingResult, RvSettingsVtable,
};
use settings_store::{
    Layer, Lookup, ModuleSpec, Setting, SettingKey, SettingValue, SettingsError, SettingsStore,
};

const MAX_REGISTER_ENTRIES: usize = 1024;
const MAX_CHOICES: usize = 1024;

/// Host adapter serving [`RvSettingsVtable`] over a shared [`SettingsStore`].
pub(crate) struct SettingsHost {
    store: Rc<RefCell<SettingsStore>>,
}

impl SettingsHost {
    pub(crate) const fn new(store: Rc<RefCell<SettingsStore>>) -> Self {
        Self { store }
    }

    /// Builds a raw C vtable whose `ctx` points to the heap-pinned `host`.
    ///
    /// # Safety
    /// `host` must remain valid and pinned at the same address for the lifetime of any
    /// view borrowing the returned vtable, and all calls must occur serially on the UI thread.
    pub(crate) unsafe fn vtable_from_ptr(host: *mut Self) -> RvSettingsVtable {
        RvSettingsVtable {
            ctx: host.cast(),
            register: Some(trampoline_register),
            get_bool: Some(trampoline_get_bool),
            get_int: Some(trampoline_get_int),
            get_float: Some(trampoline_get_float),
            get_vec2: Some(trampoline_get_vec2),
            get_vec3: Some(trampoline_get_vec3),
            get_string: Some(trampoline_get_string),
            set_bool: Some(trampoline_set_bool),
            set_int: Some(trampoline_set_int),
            set_float: Some(trampoline_set_float),
            set_vec2: Some(trampoline_set_vec2),
            set_vec3: Some(trampoline_set_vec3),
            set_string: Some(trampoline_set_string),
        }
    }
}

const fn map_error(err: SettingsError) -> RvSettingResult {
    match err {
        SettingsError::NotFound => RvSettingResult::NotFound,
        SettingsError::DuplicatedId => RvSettingResult::DuplicatedId,
        SettingsError::WrongType => RvSettingResult::WrongType,
        SettingsError::ModuleNotFound => RvSettingResult::ModuleNotFound,
        SettingsError::OutOfRange => RvSettingResult::OutOfRange,
        SettingsError::ScopeAboveCeiling
        | SettingsError::UnknownScope
        | SettingsError::InvalidId => RvSettingResult::Invalid,
    }
}

/// Reads an optional NUL-terminated UTF-8 C string.
///
/// Returns `Ok(None)` when `ptr` is null, `Err(RvSettingResult::Invalid)` when non-null
/// bytes are not valid UTF-8.
///
/// # Safety
/// If non-null, `ptr` must point to a valid NUL-terminated C string live for `'a`.
unsafe fn read_opt_cstr<'a>(ptr: *const c_char) -> Result<Option<&'a str>, RvSettingResult> {
    if ptr.is_null() {
        return Ok(None);
    }
    // SAFETY: caller guarantees `ptr` is a valid NUL-terminated C string for `'a`.
    unsafe { CStr::from_ptr(ptr) }
        .to_str()
        .map(Some)
        .map_err(|_| RvSettingResult::Invalid)
}

/// Reads a required non-null NUL-terminated UTF-8 C string.
///
/// # Safety
/// If non-null, `ptr` must point to a valid NUL-terminated C string live for `'a`.
unsafe fn read_req_cstr<'a>(ptr: *const c_char) -> Result<&'a str, RvSettingResult> {
    // SAFETY: caller upholds `read_opt_cstr` precondition.
    unsafe { read_opt_cstr(ptr) }?.ok_or(RvSettingResult::Invalid)
}

/// Validates a raw C array `(ptr, count)` and borrows it as a slice.
///
/// # Safety
/// If `count > 0`, `ptr` must point to `count` initialized `T` elements live for `'a`.
unsafe fn read_slice<'a, T>(
    ptr: *const T,
    count: u64,
    max: usize,
) -> Result<&'a [T], RvSettingResult> {
    let count = usize::try_from(count)
        .ok()
        .filter(|&n| n <= max)
        .ok_or(RvSettingResult::Invalid)?;
    if count == 0 {
        return Ok(&[]);
    }
    if ptr.is_null() || !ptr.is_aligned() {
        return Err(RvSettingResult::Invalid);
    }
    // SAFETY: `count <= max`, `ptr` is non-null and aligned, and caller guarantees `count`
    // initialized `T` elements live for `'a`.
    Ok(unsafe { std::slice::from_raw_parts(ptr, count) })
}

/// Decodes a single C-ABI [`RvSettingEntry`] into a domain [`Setting`].
///
/// # Safety
/// All non-null string pointers in `raw` must point to valid NUL-terminated strings, and any
/// non-zero choice array pointer must point to `count` initialized choice elements live for
/// this call.
unsafe fn decode_entry(raw: &RvSettingEntry) -> Result<Setting, RvSettingResult> {
    if raw.reserved != [0, 0] {
        return Err(RvSettingResult::Invalid);
    }
    // SAFETY: caller guarantees all non-null C string pointers in `raw` are valid.
    let id = unsafe { read_req_cstr(raw.id) }?;
    // SAFETY: same as above.
    let name = unsafe { read_req_cstr(raw.name) }?;
    // SAFETY: same as above.
    let desc = unsafe { read_opt_cstr(raw.desc) }?.unwrap_or("");
    // SAFETY: same as above.
    let group = unsafe { read_opt_cstr(raw.group) }?.unwrap_or("");
    let has_range = raw.has_range != 0;

    let value = match raw.kind {
        RV_SETTING_BOOL => SettingValue::Bool(raw.bool_default != 0),
        RV_SETTING_INT => SettingValue::Int {
            value: raw.int_default,
            range: has_range.then_some((raw.int_min, raw.int_max)),
        },
        RV_SETTING_FLOAT => SettingValue::Float {
            value: raw.float_default[0],
            range: has_range.then_some((raw.float_min[0], raw.float_max[0])),
        },
        RV_SETTING_VEC2 => SettingValue::Vec2 {
            value: [raw.float_default[0], raw.float_default[1]],
            range: has_range.then_some((
                [raw.float_min[0], raw.float_min[1]],
                [raw.float_max[0], raw.float_max[1]],
            )),
        },
        RV_SETTING_VEC3 => SettingValue::Vec3 {
            value: raw.float_default,
            range: has_range.then_some((raw.float_min, raw.float_max)),
        },
        RV_SETTING_INT_CHOICE => {
            // SAFETY: caller guarantees `int_choices_count` initialized choice elements.
            let slice = unsafe { read_slice(raw.int_choices, raw.int_choices_count, MAX_CHOICES) }?;
            let mut choices = Vec::with_capacity(slice.len());
            for item in slice {
                // SAFETY: caller guarantees valid NUL-terminated choice label.
                let label = unsafe { read_req_cstr(item.name) }?;
                choices.push((label.to_owned(), item.value));
            }
            SettingValue::IntChoice {
                value: raw.int_default,
                choices,
            }
        }
        RV_SETTING_STR_CHOICE => {
            // SAFETY: caller guarantees valid NUL-terminated default string.
            let default = unsafe { read_req_cstr(raw.str_default) }?;
            // SAFETY: caller guarantees `str_choices_count` initialized choice elements.
            let slice = unsafe { read_slice(raw.str_choices, raw.str_choices_count, MAX_CHOICES) }?;
            let mut choices = Vec::with_capacity(slice.len());
            for item in slice {
                // SAFETY: caller guarantees valid NUL-terminated choice strings.
                let label = unsafe { read_req_cstr(item.name) }?;
                // SAFETY: same as above.
                let val = unsafe { read_req_cstr(item.value) }?;
                choices.push((label.to_owned(), val.to_owned()));
            }
            SettingValue::StringChoice {
                value: default.to_owned(),
                choices,
            }
        }
        RV_SETTING_STRING => {
            // SAFETY: caller guarantees valid NUL-terminated default string (or null -> empty).
            let default = unsafe { read_opt_cstr(raw.str_default) }?.unwrap_or("");
            SettingValue::Text(default.to_owned())
        }
        _ => return Err(RvSettingResult::Invalid),
    };

    Ok(Setting::new(id, name, value).desc(desc).group(group))
}

/// Validates `ctx` and runs `body` inside `catch_unwind` so panics never cross FFI.
///
/// # Safety
/// If non-null and aligned, `ctx` must point to a live, heap-pinned [`SettingsHost`] on
/// the UI thread.
unsafe fn run_guarded(
    ctx: *mut c_void,
    body: impl FnOnce(&SettingsHost) -> Result<(), RvSettingResult>,
) -> i32 {
    let ptr = ctx.cast::<SettingsHost>();
    if ptr.is_null() || !ptr.is_aligned() {
        return RvSettingResult::Invalid as i32;
    }
    match catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: caller guarantees `ctx` points to a live pinned `SettingsHost` on the UI thread.
        let host = unsafe { &*ptr };
        body(host)
    })) {
        Ok(Ok(())) => RvSettingResult::Ok as i32,
        Ok(Err(code)) => code as i32,
        Err(_) => {
            log::error!("settings host callback panicked");
            RvSettingResult::Invalid as i32
        }
    }
}

fn lookup_setting<'a>(
    store: &'a SettingsStore,
    module_id: &str,
    id: &str,
) -> Result<&'a SettingValue, RvSettingResult> {
    if store.module_revision(module_id).is_none() {
        return Err(RvSettingResult::ModuleNotFound);
    }
    store
        .resolve(SettingKey::new(module_id, id), Lookup::GLOBAL)
        .ok_or(RvSettingResult::NotFound)
}

unsafe extern "C" fn trampoline_register(
    ctx: *mut c_void,
    module_id: *const c_char,
    display_name: *const c_char,
    category: *const c_char,
    entries: *const RvSettingEntry,
    count: u64,
) -> i32 {
    // SAFETY: `ctx` is supplied by the host vtable on the UI thread.
    unsafe {
        run_guarded(ctx, |host| {
            // SAFETY: caller guarantees valid NUL-terminated C strings.
            let module_id = read_req_cstr(module_id)?;
            // SAFETY: caller guarantees valid NUL-terminated C string.
            let display_name = read_req_cstr(display_name)?;
            // SAFETY: optional category C string.
            let category = read_opt_cstr(category)?;
            // SAFETY: caller guarantees `count` initialized `RvSettingEntry` items.
            let raw_slice = read_slice(entries, count, MAX_REGISTER_ENTRIES)?;
            let mut rows = Vec::with_capacity(raw_slice.len());
            for raw in raw_slice {
                // SAFETY: caller guarantees all strings and choice arrays in `raw` are valid.
                rows.push(decode_entry(raw)?);
            }
            host.store
                .borrow_mut()
                .register_module(ModuleSpec {
                    id: module_id,
                    category,
                    display_name,
                    rows: &rows,
                })
                .map_err(map_error)
        })
    }
}

/// Guards `ctx`, decodes `(module_id, id)`, resolves the setting, and runs `read`.
///
/// # Safety
/// Same preconditions as [`run_guarded`], and if non-null `module_id`/`id` must be valid
/// NUL-terminated C strings.
unsafe fn with_setting(
    ctx: *mut c_void,
    module_id: *const c_char,
    id: *const c_char,
    read: impl FnOnce(&SettingValue) -> Result<(), RvSettingResult>,
) -> i32 {
    // SAFETY: caller upholds `run_guarded` and C-string preconditions.
    unsafe {
        run_guarded(ctx, |host| {
            // SAFETY: caller guarantees valid NUL-terminated strings.
            let (module_id, id) = (read_req_cstr(module_id)?, read_req_cstr(id)?);
            let store = host.store.borrow();
            lookup_setting(&store, module_id, id).and_then(read)
        })
    }
}

/// Reads a typed value from `(module_id, id)` into an aligned non-null out pointer.
///
/// # Safety
/// Same preconditions as [`with_setting`]; when non-null and aligned, `out` must be writable
/// for one `T`.
unsafe fn get_typed<T>(
    ctx: *mut c_void,
    module_id: *const c_char,
    id: *const c_char,
    out: *mut T,
    read: impl FnOnce(&SettingValue) -> Option<T>,
) -> i32 {
    if out.is_null() || !out.is_aligned() {
        return RvSettingResult::Invalid as i32;
    }
    // SAFETY: caller upholds `with_setting` contract; `out` is non-null, aligned, and writable.
    unsafe {
        with_setting(ctx, module_id, id, |val| {
            *out = read(val).ok_or(RvSettingResult::WrongType)?;
            Ok(())
        })
    }
}

unsafe extern "C" fn trampoline_get_bool(
    ctx: *mut c_void,
    module_id: *const c_char,
    id: *const c_char,
    out: *mut u8,
) -> i32 {
    // SAFETY: `ctx`, `module_id`, `id`, and `out` uphold ABI contract.
    unsafe { get_typed(ctx, module_id, id, out, |v| v.as_bool().map(u8::from)) }
}

unsafe extern "C" fn trampoline_get_int(
    ctx: *mut c_void,
    module_id: *const c_char,
    id: *const c_char,
    out: *mut i32,
) -> i32 {
    // SAFETY: `ctx`, `module_id`, `id`, and `out` uphold ABI contract.
    unsafe { get_typed(ctx, module_id, id, out, SettingValue::as_i32) }
}

unsafe extern "C" fn trampoline_get_float(
    ctx: *mut c_void,
    module_id: *const c_char,
    id: *const c_char,
    out: *mut f32,
) -> i32 {
    // SAFETY: `ctx`, `module_id`, `id`, and `out` uphold ABI contract.
    unsafe { get_typed(ctx, module_id, id, out, SettingValue::as_f32) }
}

unsafe extern "C" fn trampoline_get_vec2(
    ctx: *mut c_void,
    module_id: *const c_char,
    id: *const c_char,
    out: *mut f32,
) -> i32 {
    // SAFETY: `[f32; 2]` has the same alignment as `f32`; caller guarantees 2 writable floats.
    unsafe { get_typed(ctx, module_id, id, out.cast::<[f32; 2]>(), SettingValue::as_vec2) }
}

unsafe extern "C" fn trampoline_get_vec3(
    ctx: *mut c_void,
    module_id: *const c_char,
    id: *const c_char,
    out: *mut f32,
) -> i32 {
    // SAFETY: `[f32; 3]` has the same alignment as `f32`; caller guarantees 3 writable floats.
    unsafe { get_typed(ctx, module_id, id, out.cast::<[f32; 3]>(), SettingValue::as_vec3) }
}

unsafe extern "C" fn trampoline_get_string(
    ctx: *mut c_void,
    module_id: *const c_char,
    id: *const c_char,
    buf: *mut u8,
    buf_len: u64,
    out_len: *mut u64,
) -> i32 {
    if out_len.is_null() || !out_len.is_aligned() {
        return RvSettingResult::Invalid as i32;
    }
    // SAFETY: `ctx`, `module_id`, `id` uphold ABI contract; `out_len` is non-null, aligned, writable,
    // and `buf` has `buf_len` writable bytes when non-null.
    unsafe {
        with_setting(ctx, module_id, id, |val| {
            let text = val.as_str().ok_or(RvSettingResult::WrongType)?;
            let bytes = text.as_bytes();
            *out_len = bytes.len() as u64;
            if !buf.is_null() && buf_len > 0 {
                let cap = usize::try_from(buf_len).unwrap_or(usize::MAX);
                let copy_len = bytes.len().min(cap);
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), buf, copy_len);
            }
            Ok(())
        })
    }
}

/// Validates and copies `N` floats from a raw C pointer using [`read_slice`].
///
/// # Safety
/// If non-null and aligned, `ptr` must point to `N` initialized `f32` elements.
unsafe fn read_fixed_vec<const N: usize>(ptr: *const f32) -> Result<[f32; N], RvSettingResult> {
    // SAFETY: caller guarantees `N` initialized floats when non-null and aligned.
    let slice = unsafe { read_slice(ptr, N as u64, N)? };
    slice.try_into().map_err(|_| RvSettingResult::Invalid)
}

/// Guards `ctx`, constructs a [`SettingValue`], and writes it under `(module_id, id)`.
///
/// # Safety
/// Same preconditions as [`run_guarded`], and if non-null `module_id`/`id` must be valid
/// NUL-terminated C strings.
unsafe fn set_guarded(
    ctx: *mut c_void,
    module_id: *const c_char,
    id: *const c_char,
    build: impl FnOnce() -> Result<SettingValue, RvSettingResult>,
) -> i32 {
    // SAFETY: caller upholds `run_guarded` and C-string preconditions.
    unsafe {
        run_guarded(ctx, |host| {
            let value = build()?;
            let (module_id, id) = (read_req_cstr(module_id)?, read_req_cstr(id)?);
            host.store
                .borrow_mut()
                .set_at(SettingKey::new(module_id, id), Layer::Global, &value)
                .map_err(map_error)
        })
    }
}

unsafe extern "C" fn trampoline_set_bool(
    ctx: *mut c_void,
    module_id: *const c_char,
    id: *const c_char,
    value: u8,
) -> i32 {
    // SAFETY: `ctx`, `module_id`, and `id` uphold ABI contract.
    unsafe { set_guarded(ctx, module_id, id, || Ok(SettingValue::Bool(value != 0))) }
}

unsafe extern "C" fn trampoline_set_int(
    ctx: *mut c_void,
    module_id: *const c_char,
    id: *const c_char,
    value: i32,
) -> i32 {
    // SAFETY: `ctx`, `module_id`, and `id` uphold ABI contract.
    unsafe {
        set_guarded(ctx, module_id, id, || {
            Ok(SettingValue::Int { value, range: None })
        })
    }
}

unsafe extern "C" fn trampoline_set_float(
    ctx: *mut c_void,
    module_id: *const c_char,
    id: *const c_char,
    value: f32,
) -> i32 {
    // SAFETY: `ctx`, `module_id`, and `id` uphold ABI contract.
    unsafe {
        set_guarded(ctx, module_id, id, || {
            Ok(SettingValue::Float { value, range: None })
        })
    }
}

unsafe extern "C" fn trampoline_set_vec2(
    ctx: *mut c_void,
    module_id: *const c_char,
    id: *const c_char,
    value: *const f32,
) -> i32 {
    // SAFETY: `ctx`, `module_id`, `id`, and 2-float `value` uphold ABI contract.
    unsafe {
        set_guarded(ctx, module_id, id, || {
            Ok(SettingValue::Vec2 {
                value: read_fixed_vec::<2>(value)?,
                range: None,
            })
        })
    }
}

unsafe extern "C" fn trampoline_set_vec3(
    ctx: *mut c_void,
    module_id: *const c_char,
    id: *const c_char,
    value: *const f32,
) -> i32 {
    // SAFETY: `ctx`, `module_id`, `id`, and 3-float `value` uphold ABI contract.
    unsafe {
        set_guarded(ctx, module_id, id, || {
            Ok(SettingValue::Vec3 {
                value: read_fixed_vec::<3>(value)?,
                range: None,
            })
        })
    }
}

unsafe extern "C" fn trampoline_set_string(
    ctx: *mut c_void,
    module_id: *const c_char,
    id: *const c_char,
    value: *const c_char,
) -> i32 {
    // SAFETY: `ctx`, `module_id`, `id`, and `value` uphold ABI contract.
    unsafe {
        set_guarded(ctx, module_id, id, || {
            Ok(SettingValue::Text(read_req_cstr(value)?.to_owned()))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::HostServices;
    use retrovert_view_api::{Services, SettingDesc, SettingsService};
    use std::num::NonZeroU64;

    #[test]
    fn settings_facade_roundtrips_all_types_and_setters() {
        let host = HostServices::new();
        let owner = NonZeroU64::new(7).unwrap_or(NonZeroU64::MIN);
        host.with_get_service(|get_service, ptr| {
            // SAFETY: `host` stays live for this closure.
            let services = unsafe { Services::with_owner(Some(get_service), ptr, owner) };
            let Some(handle) = services.get::<SettingsService>() else {
                panic!("SettingsService unavailable");
            };
            let s = services.borrow(&handle);

            let entries = [
                SettingDesc::bool("flag", "Flag", true),
                SettingDesc::int("count", "Count", 3, Some((1, 5))),
                SettingDesc::float("gain", "Gain", 0.5, Some((0.0, 2.0))),
                SettingDesc::vec2("offset", "Offset", [1.0, -1.0], Some(([-5.0, -5.0], [5.0, 5.0]))),
                SettingDesc::vec3("tint", "Tint", [0.2, 0.4, 0.6], Some(([0.0; 3], [1.0; 3]))),
                SettingDesc::int_choice("rate", "Rate", 48000, &[("44.1k", 44100), ("48k", 48000)]),
                SettingDesc::str_choice("mode", "Mode", "line", &[("Line", "line"), ("Fill", "fill")]),
                SettingDesc::string("label", "Label", "hello"),
            ];
            assert_eq!(s.register("test.mod", "Test", Some("Plugins"), &entries), Ok(()));

            assert_eq!(s.get_bool("test.mod", "flag"), Some(true));
            assert_eq!(s.get_int("test.mod", "count"), Some(3));
            assert_eq!(s.get_float("test.mod", "gain"), Some(0.5));
            assert_eq!(s.get_vec2("test.mod", "offset"), Some([1.0, -1.0]));
            assert_eq!(s.get_vec3("test.mod", "tint"), Some([0.2, 0.4, 0.6]));
            assert_eq!(s.get_int("test.mod", "rate"), Some(48000));
            assert_eq!(s.get_string("test.mod", "mode").as_deref(), Some("line"));
            assert_eq!(s.get_string("test.mod", "label").as_deref(), Some("hello"));

            assert_eq!(s.set_bool("test.mod", "flag", false), Ok(()));
            assert_eq!(s.set_int("test.mod", "count", 5), Ok(()));
            assert_eq!(s.set_float("test.mod", "gain", 1.5), Ok(()));
            assert_eq!(s.set_vec2("test.mod", "offset", [2.0, 3.0]), Ok(()));
            assert_eq!(s.set_vec3("test.mod", "tint", [1.0, 0.0, 0.5]), Ok(()));
            assert_eq!(s.set_string("test.mod", "label", "world"), Ok(()));

            assert_eq!(s.get_bool("test.mod", "flag"), Some(false));
            assert_eq!(s.get_vec2("test.mod", "offset"), Some([2.0, 3.0]));
            assert_eq!(s.get_vec3("test.mod", "tint"), Some([1.0, 0.0, 0.5]));
            assert_eq!(s.get_string("test.mod", "label").as_deref(), Some("world"));

            // Out-of-range and wrong-type errors.
            assert_eq!(s.set_int("test.mod", "count", 99), Err(RvSettingResult::OutOfRange));
            assert_eq!(s.set_float("test.mod", "count", 1.0), Err(RvSettingResult::WrongType));
            assert_eq!(s.set_bool("missing.mod", "flag", true), Err(RvSettingResult::ModuleNotFound));
        });
    }

    #[test]
    fn raw_vtable_rejects_bad_pointers_counts_utf8_and_handles_short_string_buf() {
        let store = Rc::new(RefCell::new(SettingsStore::new()));
        let mut host = Box::new(SettingsHost::new(Rc::clone(&store)));
        // SAFETY: `host` stays pinned on the heap for the entire test.
        let vt = unsafe { SettingsHost::vtable_from_ptr(&raw mut *host) };

        let Some(reg) = vt.register else {
            panic!("missing register");
        };
        let Some(get_int) = vt.get_int else {
            panic!("missing get_int");
        };
        let Some(get_str) = vt.get_string else {
            panic!("missing get_string");
        };

        // Non-zero count with null entries, or count > MAX_REGISTER_ENTRIES.
        // SAFETY: null/oversized inputs are rejected before dereferencing.
        unsafe {
            assert_eq!(
                reg(vt.ctx, c"m".as_ptr(), c"M".as_ptr(), std::ptr::null(), std::ptr::null(), 1),
                RvSettingResult::Invalid as i32
            );
            assert_eq!(
                reg(vt.ctx, c"m".as_ptr(), c"M".as_ptr(), std::ptr::null(), std::ptr::null(), 2000),
                RvSettingResult::Invalid as i32
            );
        }

        // Invalid UTF-8 in optional category must return Invalid (not silently None).
        let bad_utf8: [u8; 2] = [0xFF, 0x00];
        // SAFETY: `bad_utf8` is a valid NUL-terminated byte array.
        unsafe {
            assert_eq!(
                reg(
                    vt.ctx,
                    c"m".as_ptr(),
                    c"M".as_ptr(),
                    bad_utf8.as_ptr().cast(),
                    std::ptr::null(),
                    0
                ),
                RvSettingResult::Invalid as i32
            );
        }

        // Misaligned output pointer rejected before write.
        let mut aligned_buf = [0i32; 2];
        #[allow(clippy::cast_ptr_alignment)]
        // SAFETY: `add(1)` is within `aligned_buf` and guaranteed misaligned for `i32`.
        let misaligned_i32 = unsafe { aligned_buf.as_mut_ptr().cast::<u8>().add(1).cast::<i32>() };
        assert!(!misaligned_i32.is_aligned());
        // SAFETY: misaligned pointer is rejected before dereferencing.
        unsafe {
            assert_eq!(
                get_int(vt.ctx, c"missing".as_ptr(), c"x".as_ptr(), misaligned_i32),
                RvSettingResult::Invalid as i32
            );
        }

        // Unregistered module returns ModuleNotFound on getters too.
        let mut out = 0i32;
        // SAFETY: valid aligned output pointer.
        unsafe {
            assert_eq!(
                get_int(vt.ctx, c"missing".as_ptr(), c"x".as_ptr(), &raw mut out),
                RvSettingResult::ModuleNotFound as i32
            );
        }

        // Register a string setting and exercise short-buffer truncation + full length report.
        let entry = RvSettingEntry {
            id: c"msg".as_ptr(),
            name: c"Message".as_ptr(),
            kind: RV_SETTING_STRING,
            str_default: c"abcdef".as_ptr(),
            ..RvSettingEntry::default()
        };
        // SAFETY: `entry` and its C strings are valid for this call.
        unsafe {
            assert_eq!(
                reg(vt.ctx, c"str.mod".as_ptr(), c"Str".as_ptr(), std::ptr::null(), &raw const entry, 1),
                RvSettingResult::Ok as i32
            );
            let mut short = [0u8; 3];
            let mut full_len = 0u64;
            assert_eq!(
                get_str(
                    vt.ctx,
                    c"str.mod".as_ptr(),
                    c"msg".as_ptr(),
                    short.as_mut_ptr(),
                    short.len() as u64,
                    &raw mut full_len
                ),
                RvSettingResult::Ok as i32
            );
            assert_eq!(full_len, 6);
            assert_eq!(&short, b"abc");
        }
    }

    #[test]
    fn raw_vtable_rejects_bad_reserved_and_vec_pointers() {
        let store = Rc::new(RefCell::new(SettingsStore::new()));
        let mut host = Box::new(SettingsHost::new(Rc::clone(&store)));
        // SAFETY: `host` stays pinned on the heap for the entire test.
        let vt = unsafe { SettingsHost::vtable_from_ptr(&raw mut *host) };
        let Some(reg) = vt.register else {
            panic!("missing register");
        };

        let bad_reserved = RvSettingEntry {
            id: c"flag".as_ptr(),
            name: c"Flag".as_ptr(),
            kind: RV_SETTING_BOOL,
            reserved: [1, 0],
            ..RvSettingEntry::default()
        };
        // SAFETY: `bad_reserved` and its strings are valid for this call.
        unsafe {
            assert_eq!(
                reg(
                    vt.ctx,
                    c"bad.mod".as_ptr(),
                    c"Bad".as_ptr(),
                    std::ptr::null(),
                    &raw const bad_reserved,
                    1
                ),
                RvSettingResult::Invalid as i32
            );
        }

        if let (Some(set_vec2), Some(set_vec3)) = (vt.set_vec2, vt.set_vec3) {
            let mut f32_aligned = [0.0f32; 4];
            #[allow(clippy::cast_ptr_alignment)]
            // SAFETY: `add(1)` is within `f32_aligned` and guaranteed misaligned for `f32`.
            let bad_vec_ptr = unsafe { f32_aligned.as_mut_ptr().cast::<u8>().add(1).cast::<f32>() };
            assert!(!bad_vec_ptr.is_aligned());
            // SAFETY: null/misaligned pointers are rejected before dereferencing.
            unsafe {
                assert_eq!(
                    set_vec2(vt.ctx, c"m".as_ptr(), c"v".as_ptr(), std::ptr::null()),
                    RvSettingResult::Invalid as i32
                );
                assert_eq!(
                    set_vec2(vt.ctx, c"m".as_ptr(), c"v".as_ptr(), bad_vec_ptr),
                    RvSettingResult::Invalid as i32
                );
                assert_eq!(
                    set_vec3(vt.ctx, c"m".as_ptr(), c"v".as_ptr(), std::ptr::null()),
                    RvSettingResult::Invalid as i32
                );
                assert_eq!(
                    set_vec3(vt.ctx, c"m".as_ptr(), c"v".as_ptr(), bad_vec_ptr),
                    RvSettingResult::Invalid as i32
                );
            }
        }
    }
}
