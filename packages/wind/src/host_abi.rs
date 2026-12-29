// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Public linear-memory, string, and construct ABI for zero-crossing embedders.

use alloc::string::String;
use alloc::vec::Vec;

use crate::atom::Atom;
use crate::error::JsError;
use crate::heap::{ElementsKind, Heap};
use crate::host::HostHooks;
use crate::value::{ElementsId, ShapeId, StringId, Value};
use crate::vm::Vm;

impl Heap {
    /// Returns the raw base pointer and granule count of the linear cell slab.
    #[inline]
    pub fn cells_raw(&self) -> (*const [u64; 2], usize) {
        (self.cells.as_ptr(), self.cells.len())
    }

    /// Returns the direct `PackedI32` buffer pointer and length when backed by i32 elements.
    #[inline]
    pub fn elements_i32_raw(&self, id: ElementsId) -> Option<(*const i32, usize)> {
        match self.elements.get(id)? {
            ElementsKind::PackedI32(vec) => Some((vec.as_ptr(), vec.len())),
            ElementsKind::InlineI32 { len, data } => {
                Some((data.as_ptr(), usize::from(*len).min(3)))
            }
            _ => None,
        }
    }

    /// Returns the direct `PackedF64` buffer pointer and length when backed by f64 elements.
    #[inline]
    pub fn elements_f64_raw(&self, id: ElementsId) -> Option<(*const f64, usize)> {
        match self.elements.get(id)? {
            ElementsKind::PackedF64(vec) => Some((vec.as_ptr(), vec.len())),
            _ => None,
        }
    }

    /// Interns a UTF-16 code-unit slice into the string arena.
    #[inline]
    pub fn alloc_utf16(&mut self, units: &[u16]) -> StringId {
        self.strings.intern_utf16(units)
    }

    /// Interns UTF-8 text into the string arena without widening mostly-Latin-1 input to UTF-16.
    /// Long non-ASCII strings stream into compact wide blocks via `StringArena::intern_str`.
    #[inline]
    pub fn alloc_str(&mut self, text: &str) -> StringId {
        self.strings.intern_str(text)
    }

    /// Takes an owned UTF-8 `String` into the string arena without duplicating buffers >= 4 KiB.
    /// Short texts keep their inline and static paths; long non-ASCII texts stream in place.
    #[inline]
    pub fn alloc_string(&mut self, text: String) -> StringId {
        self.strings.intern_owned_string(text)
    }

    /// Returns the UTF-16 code-unit length of `id`.
    #[inline]
    pub fn string_len(&self, id: StringId) -> u32 {
        self.strings.len(id)
    }

    /// Returns the per-arena maximum UTF-16 code units of one string.
    #[inline]
    pub fn string_max_units(&self) -> u32 {
        self.strings.max_string_units()
    }

    /// Sets the per-arena maximum UTF-16 code units of one string.
    #[inline]
    pub fn set_string_max_units(&mut self, limit: u32) {
        self.strings.set_max_string_units(limit);
    }

    /// Copies the UTF-16 code units of `id` into a vector.
    #[inline]
    pub fn string_code_units(&self, id: StringId) -> Vec<u16> {
        self.strings.code_units(id)
    }

    /// Returns a direct Latin-1 byte slice when `id` is Latin-1 encoded.
    #[inline]
    pub fn string_latin1_bytes(&mut self, id: StringId) -> Option<&[u8]> {
        self.strings.as_latin1(id)
    }

    /// Looks up the inline slot index of `atom` on `shape`, if it is an own data slot.
    #[inline]
    pub fn shape_inline_slot(&self, shape: ShapeId, atom: Atom) -> Option<u16> {
        let entry = self.shapes.lookup(shape, atom)?;
        if entry.flags.is_accessor() {
            return None;
        }
        Some(entry.offset)
    }
}

impl Vm {
    /// Invokes a JavaScript or host constructor with `args`.
    pub fn construct_value(
        &mut self,
        host: &mut dyn HostHooks<Vm>,
        callee: Value,
        args: &[Value],
    ) -> Result<Value, JsError> {
        crate::vm::construct_value_inner(self, host, callee, args)
    }

    /// Returns whether the VM has no objects, frames, queued jobs or pending error.
    pub fn is_empty(&self) -> bool {
        self.heap.alloc_count() == 0
            && self.heap.live_bytes() == 0
            && self.no_call_active()
            && self.stack_base == 0
            && self.stack_weight == 0
            && self.cold_frames.is_empty()
            && self.regs.is_empty()
            && self.handle_stack.is_empty()
            && self.microtasks.is_empty()
            && self.pending_error.is_none()
            && self.pending_throw.is_none()
            && self.pending_thrown_value.is_none()
            && self.pending_thrown_error.is_none()
    }
}
