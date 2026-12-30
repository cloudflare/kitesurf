// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Checked conversions for raw pointers and lengths crossing the Wasm ABI.

/// # Safety
/// `ptr` must point to `len` readable bytes valid for the call, or `len` must be zero.
pub(crate) unsafe fn bytes<'a>(ptr: *const u8, len: usize) -> &'a [u8] {
    if len == 0 {
        return &[];
    }
    assert!(!ptr.is_null(), "ffi: null pointer with non-zero length");
    assert!(len <= isize::MAX as usize, "ffi: length exceeds isize::MAX");
    unsafe { std::slice::from_raw_parts(ptr, len) }
}

/// # Safety
/// `ptr` must point to `len` writable bytes valid for the call, or `len` must be zero.
pub(crate) unsafe fn bytes_mut<'a>(ptr: *mut u8, len: usize) -> &'a mut [u8] {
    if len == 0 {
        return &mut [];
    }
    assert!(!ptr.is_null(), "ffi: null pointer with non-zero length");
    assert!(len <= isize::MAX as usize, "ffi: length exceeds isize::MAX");
    unsafe { std::slice::from_raw_parts_mut(ptr, len) }
}

/// # Safety
/// `ptr` must point to `len` readable bytes of valid UTF-8 for the call, or `len` zero.
pub(crate) unsafe fn text<'a>(ptr: *const u8, len: usize) -> &'a str {
    std::str::from_utf8(unsafe { bytes(ptr, len) }).expect("ffi: text is not valid UTF-8")
}

/// # Safety
/// `ptr` must be null or point to two aligned writable `u32`s valid for the call.
pub(crate) unsafe fn pair_mut<'a>(ptr: *mut u32) -> Option<&'a mut [u32; 2]> {
    if ptr.is_null() || !ptr.is_aligned() {
        return None;
    }
    Some(unsafe { &mut *(ptr as *mut [u32; 2]) })
}

/// # Safety
/// `ptr` must be a pointer returned by `rt_alloc(len)` that has not been freed.
pub(crate) unsafe fn reclaim(ptr: *mut u8, len: usize) {
    if !ptr.is_null() && len > 0 {
        let _ = unsafe { Vec::from_raw_parts(ptr, 0, len) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pointer_length_conversions_check_null_alignment_and_utf8() {
        assert_eq!(unsafe { bytes(std::ptr::null(), 0) }, b"");
        assert_eq!(unsafe { bytes(b"abc".as_ptr(), 3) }, b"abc");
        assert_eq!(unsafe { text("é".as_ptr(), 2) }, "é");
        assert!(std::panic::catch_unwind(|| unsafe { text(b"\xff".as_ptr(), 1) }).is_err());
        assert_eq!(unsafe { pair_mut(std::ptr::null_mut()) }, None);
        assert!(std::panic::catch_unwind(|| unsafe { bytes(std::ptr::null(), 1) }).is_err());
    }
}
