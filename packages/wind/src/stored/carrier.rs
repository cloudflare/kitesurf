// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Where the bytes of a stored script are: in memory, or in a passive data segment of a Wasm
//! module that shares the memory of the engine. A segment costs a page nothing until it is read.

use std::sync::Arc;

use crate::atom::Atom;
use crate::value::Value;

/// The `take(to, from, length)` export of a carrier module, which is one `memory.init`. The host
/// puts it into the engine's function table, where its index is a function pointer.
pub type Take = unsafe extern "C" fn(to: *mut u8, from: u32, length: u32);

#[derive(Clone)]
enum Bytes {
    Memory(Arc<[u8]>),
    Segment { take: Take, len: u32 },
}

/// One stored script. Nothing writes to it, so any number of pages can use it at the same time.
#[derive(Clone)]
pub struct StoredFile(Bytes);

impl core::fmt::Debug for StoredFile {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "StoredFile({} bytes)", self.len())
    }
}

/// Types that can be copied out of a file as they are.
/// # Safety
/// The type has no padding, no invalid bit pattern and no destructor.
pub(super) unsafe trait Plain: Copy {}

// SAFETY: a plain integer.
unsafe impl Plain for u8 {}
// SAFETY: a plain integer.
unsafe impl Plain for u32 {}
// SAFETY: transparent over `u64`.
unsafe impl Plain for Value {}
// SAFETY: transparent over `u32`.
unsafe impl Plain for Atom {}

const _: () = assert!(cfg!(target_endian = "little"));

impl StoredFile {
    /// A file that is in memory as a whole.
    pub fn from_bytes(bytes: impl Into<Arc<[u8]>>) -> Self {
        Self(Bytes::Memory(bytes.into()))
    }

    /// A file in the data segment of a carrier module.
    /// # Safety
    /// While a clone of the result exists, `take` has to copy `length` bytes at `from` of a
    /// segment of at least `len` bytes, and to write to nothing else.
    pub unsafe fn from_segment(take: Take, len: u32) -> Self {
        Self(Bytes::Segment { take, len })
    }

    pub(super) fn len(&self) -> usize {
        match &self.0 {
            Bytes::Memory(bytes) => bytes.len(),
            Bytes::Segment { len, .. } => *len as usize,
        }
    }

    /// Copies `count` items at byte `at` straight into the buffer of a new vector.
    #[inline]
    pub(super) fn read<T: Plain>(&self, at: usize, count: usize) -> Vec<T> {
        let mut out = Vec::with_capacity(count);
        if count == 0 {
            return out;
        }
        let bytes = count * size_of::<T>();
        assert!(
            at + bytes <= self.len(),
            "read past the end of a stored script"
        );
        // SAFETY: the range is inside the file, `out` has room for `count` items, and `Plain`
        // allows any bytes in them.
        unsafe {
            let to = out.as_mut_ptr().cast::<u8>();
            match &self.0 {
                Bytes::Memory(all) => {
                    core::ptr::copy_nonoverlapping(all.as_ptr().add(at), to, bytes);
                }
                Bytes::Segment { take, .. } => take(to, at as u32, bytes as u32),
            }
            out.set_len(count);
        }
        out
    }
}
