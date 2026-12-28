mod abi;

use std::ffi::c_char;

pub use abi::canvas::*;
pub use abi::core::*;
pub use abi::lists::*;
pub use abi::widgets::*;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct RawStr {
    pub data: *const c_char,
    pub packed: u64,
}

const _: () = {
    assert!(core::mem::size_of::<RawStr>() == 16, "RawStr size drift");
    assert!(core::mem::align_of::<RawStr>() == 8, "RawStr align drift");
    assert!(
        core::mem::offset_of!(RawStr, data) == 0,
        "RawStr.data offset drift"
    );
    assert!(
        core::mem::offset_of!(RawStr, packed) == 8,
        "RawStr.packed offset drift"
    );
};

impl Default for RawStr {
    fn default() -> Self {
        Self::EMPTY
    }
}

impl RawStr {
    pub const EMPTY: Self = Self {
        data: std::ptr::null(),
        packed: 0,
    };

    pub const MAX_LEN: u64 = (1u64 << 62) - 1;
    const STATIC_BIT: u32 = 62;
    const ASCII_BIT: u32 = 63;

    pub const fn from_parts(
        data: *const c_char,
        len: u64,
        is_static: bool,
        is_ascii: bool,
    ) -> Self {
        assert!(len <= Self::MAX_LEN, "RawStr length exceeds 62 bits");
        Self {
            data,
            packed: len
                | ((is_static as u64) << Self::STATIC_BIT)
                | ((is_ascii as u64) << Self::ASCII_BIT),
        }
    }

    pub fn borrow(s: &str) -> Self {
        Self::from_parts(
            s.as_ptr().cast::<c_char>(),
            s.len() as u64,
            false,
            s.is_ascii(),
        )
    }

    pub const fn len(self) -> usize {
        (self.packed & Self::MAX_LEN) as usize
    }

    pub const fn is_empty(self) -> bool {
        self.data.is_null() || self.len() == 0
    }

    /// # Safety
    /// When non-empty, `self.data` must point to `self.len()` initialized, readable, immutable
    /// bytes valid for `'a`. Invalid UTF-8 returns `""`.
    pub unsafe fn as_str<'a>(self) -> &'a str {
        if self.is_empty() {
            return "";
        }
        // SAFETY: caller guarantees `self.data` points to `self.len()` readable bytes for `'a`.
        let bytes = unsafe { std::slice::from_raw_parts(self.data.cast::<u8>(), self.len()) };
        std::str::from_utf8(bytes).unwrap_or("")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_str_borrows_ascii_utf8_and_handles_invalid_utf8() {
        let ascii = RawStr::borrow("hello");
        assert_eq!(ascii.len(), 5);
        assert_eq!(ascii.packed >> RawStr::ASCII_BIT, 1);
        assert_eq!((ascii.packed >> RawStr::STATIC_BIT) & 1, 0);
        // SAFETY: `ascii` borrows a live string literal.
        assert_eq!(unsafe { ascii.as_str() }, "hello");

        let utf8 = RawStr::borrow("héllo");
        assert_eq!(utf8.len(), 6);
        assert_eq!(utf8.packed >> RawStr::ASCII_BIT, 0);
        // SAFETY: `utf8` borrows a live string literal.
        assert_eq!(unsafe { utf8.as_str() }, "héllo");

        let bad = [0xffu8, 0xfe];
        let invalid = RawStr::from_parts(bad.as_ptr().cast(), bad.len() as u64, false, false);
        // SAFETY: `invalid` points to `bad` for this call.
        assert_eq!(unsafe { invalid.as_str() }, "");

        // SAFETY: `EMPTY` has null data and zero length.
        assert_eq!(unsafe { RawStr::EMPTY.as_str() }, "");
    }
}
