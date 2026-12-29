// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Zero-copy views of Wind string arena data for V8 glue.
//! Latin-1 strings expose the arena bytes directly; UTF-16 strings keep their
//! copied code-unit buffer alive in caller-owned storage until the V8 read.
#![allow(dead_code)]

use wind::value::StringId;
use wind::vm::Vm;

/// Where a Wind string's code units live inside wasm linear memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StringRef {
    /// Empty string (`StringId::EMPTY`).
    Empty,
    /// Static one-code-unit ASCII string.
    Static(u16),
    /// Latin-1 bytes: each byte is one UTF-16 code unit.
    Latin1 {
        ptr: usize,
        len: usize,
        native: bool,
    },
    /// UTF-16 code units.
    Utf16 {
        ptr: usize,
        len: usize,
        native: bool,
    },
}

impl StringRef {
    /// Packs the view into metadata words for the JS glue.
    #[inline]
    pub fn pack(self) -> (u32, u32) {
        const UTF16: u32 = 0x8000_0000;
        const NATIVE: u32 = 0x4000_0000;
        match self {
            Self::Empty => (0, 0),
            Self::Static(unit) => (u32::from(unit), UTF16),
            Self::Latin1 { ptr, len, native } => {
                (ptr as u32, len as u32 | if native { NATIVE } else { 0 })
            }
            Self::Utf16 { ptr, len, native } => (
                ptr as u32,
                UTF16 | len as u32 | if native { NATIVE } else { 0 },
            ),
        }
    }

    /// Returns the code-unit length of the view.
    #[inline]
    pub fn len(self) -> usize {
        match self {
            Self::Empty => 0,
            Self::Static(_) => 1,
            Self::Latin1 { len, .. } | Self::Utf16 { len, .. } => len,
        }
    }
}

/// Reusable UTF-16 storage that keeps views valid until the next encode batch.
pub struct Utf16Hold {
    units: Vec<u16>,
    spill: Vec<Box<[u16]>>,
}

impl Default for Utf16Hold {
    fn default() -> Self {
        Self::new()
    }
}

impl Utf16Hold {
    /// Creates a hold with a reusable 16K code-unit buffer.
    pub fn new() -> Self {
        Self {
            units: Vec::with_capacity(16384),
            spill: Vec::new(),
        }
    }

    /// Resets the hold for a new export batch.
    pub fn clear(&mut self) {
        self.units.clear();
        self.spill.clear();
    }

    fn put(&mut self, units: &[u16]) -> (usize, usize) {
        if self.units.len() + units.len() <= self.units.capacity() {
            let start = self.units.len();
            self.units.extend_from_slice(units);
            return (self.units.as_ptr() as usize + start * 2, units.len());
        }
        let boxed = units.to_vec().into_boxed_slice();
        let ptr = boxed.as_ptr() as usize;
        let len = boxed.len();
        self.spill.push(boxed);
        (ptr, len)
    }
}

/// Describes `id` without copying Latin-1 bytes; `hold` keeps UTF-16 buffers alive.
pub fn describe(vm: &mut Vm, id: StringId, hold: &mut Utf16Hold) -> StringRef {
    if id.0 == 0 {
        return StringRef::Empty;
    }
    if id.0 <= 128 {
        return StringRef::Static((id.0 - 1) as u16);
    }
    if let Some(bytes) = vm.heap.string_latin1_bytes(id) {
        if !bytes.is_empty() {
            let native = !bytes.iter().any(|&byte| (0x80..=0x9f).contains(&byte));
            return StringRef::Latin1 {
                ptr: bytes.as_ptr() as usize,
                len: bytes.len(),
                native,
            };
        }
    }
    let units = vm.heap.string_code_units(id);
    if units.is_empty() {
        return StringRef::Empty;
    }
    let native = valid_utf16(&units);
    let (ptr, len) = hold.put(&units);
    StringRef::Utf16 { ptr, len, native }
}

fn valid_utf16(units: &[u16]) -> bool {
    let mut index = 0usize;
    while index < units.len() {
        let unit = units[index];
        if (0xd800..=0xdbff).contains(&unit) {
            let Some(&low) = units.get(index + 1) else {
                return false;
            };
            if !(0xdc00..=0xdfff).contains(&low) {
                return false;
            }
            index += 2;
        } else if (0xdc00..=0xdfff).contains(&unit) {
            return false;
        } else {
            index += 1;
        }
    }
    true
}

/// Interns UTF-16 code units into the Wind string arena, narrowing Latin-1.
#[inline]
pub fn intern_units(vm: &mut Vm, units: &[u16], scratch: &mut Vec<u8>) -> StringId {
    if units.is_empty() {
        return StringId::EMPTY;
    }
    if units.len() == 1 && units[0] < 128 {
        return StringId(u32::from(units[0]) + 1);
    }
    let latin1 = units.iter().all(|&unit| unit <= 0xff);
    if latin1 {
        scratch.clear();
        scratch.reserve(units.len());
        for &unit in units {
            scratch.push(unit as u8);
        }
        return vm.heap.alloc_latin1(scratch);
    }
    vm.heap.alloc_utf16(units)
}

/// Interns UTF-8 text into the Wind string arena without widening mostly-Latin-1 input to UTF-16.
/// Empty, single-ASCII, Latin-1, and long wide-block cases are all handled by `Heap::alloc_str`.
pub fn intern_text(vm: &mut Vm, text: &str) -> StringId {
    vm.heap.alloc_str(text)
}

/// Interns an owned UTF-8 `String` into the Wind string arena without copying buffers >= 4 KiB.
/// Short strings keep inline/static paths while long inputs adopt or stream their buffer in place.
pub fn intern_string(vm: &mut Vm, text: String) -> StringId {
    vm.heap.alloc_string(text)
}
