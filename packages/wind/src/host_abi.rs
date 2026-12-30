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
        let id = self.strings.intern_utf16(units);
        self.root_host_allocation(Value::from_string(id));
        id
    }

    /// Interns UTF-8 text into the string arena without widening mostly-Latin-1 input to UTF-16.
    /// Long non-ASCII strings stream into compact wide blocks via `StringArena::intern_str`.
    #[inline]
    pub fn alloc_str(&mut self, text: &str) -> StringId {
        let id = self.strings.intern_str(text);
        self.root_host_allocation(Value::from_string(id));
        id
    }

    /// Takes an owned UTF-8 `String` into the string arena without duplicating buffers >= 4 KiB.
    /// Short texts keep their inline and static paths; long non-ASCII texts stream in place.
    #[inline]
    pub fn alloc_string(&mut self, text: String) -> StringId {
        let id = self.strings.intern_owned_string(text);
        self.root_host_allocation(Value::from_string(id));
        id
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

    /// Returns a lossy Rust `String` for `id`, replacing lone surrogates with U+FFFD.
    /// Reports `RangeError` if materializing `id` fails; invalid or freed ids yield `Ok("")`.
    #[inline]
    pub fn string_lossy(&self, id: StringId) -> Result<String, JsError> {
        self.strings.try_to_rust_string_lossy(id)
    }

    /// Borrows flat ASCII text for `id` without allocating or flattening ropes.
    /// Returns `None` for non-ASCII Latin-1, UTF-16, wide, rope, or invalid string ids.
    #[inline]
    pub fn string_ascii(&self, id: StringId) -> Option<&str> {
        self.strings.ascii_text(id)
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

    /// Reports whether any JavaScript call frame is currently active on `self`.
    /// Ignores Rust-only native entries so host getters can tell page runs from probes.
    #[inline]
    pub fn has_active_frames(&self) -> bool {
        !self.frames.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use alloc::borrow::ToOwned;
    use alloc::string::String;
    use std::cell::Cell;
    use std::thread_local;

    use crate::DefaultHost;
    use crate::error::{ErrorKind, JsError};
    use crate::heap::{Heap, SlabClass};
    use crate::host::HostHooks;
    use crate::realm::Realm;
    use crate::value::{ShapeId, StringId, Value};
    use crate::vm::Vm;

    thread_local! {
        static PROBE_DEPTH: Cell<u32> = const { Cell::new(0) };
    }

    fn probe_native(
        vm: &mut Vm,
        _host: &mut dyn HostHooks<Vm>,
        _this: Value,
        _args: &[Value],
    ) -> Result<Value, JsError> {
        PROBE_DEPTH.with(|cell| cell.set(vm.native_depth));
        Ok(if vm.has_active_frames() {
            Value::TRUE
        } else {
            Value::FALSE
        })
    }

    #[test]
    fn string_read_helpers_cover_ascii_latin1_utf16_surrogates_ropes_and_limits() {
        let mut heap = Heap::new();
        assert_eq!(heap.string_ascii(StringId::EMPTY), Some(""));
        assert_eq!(heap.string_lossy(StringId::EMPTY), Ok(String::new()));
        assert_eq!(heap.string_len(StringId::EMPTY), 0);

        let single = heap.alloc_str("a");
        assert_eq!(heap.string_ascii(single), Some("a"));
        assert_eq!(heap.string_lossy(single), Ok("a".to_owned()));
        let static_latin1 = heap.alloc_str("é");
        assert_eq!(heap.string_ascii(static_latin1), None);
        assert_eq!(heap.string_lossy(static_latin1), Ok("é".to_owned()));

        let short_ascii = heap.alloc_str("short ascii");
        assert_eq!(heap.string_ascii(short_ascii), Some("short ascii"));
        assert_eq!(heap.string_lossy(short_ascii), Ok("short ascii".to_owned()));
        let long_text = "a".repeat(5000);
        let long_ascii = heap.alloc_str(&long_text);
        assert_eq!(heap.string_ascii(long_ascii), Some(long_text.as_str()));
        assert_eq!(heap.string_lossy(long_ascii), Ok(long_text));

        let cafe = heap.alloc_str("café");
        assert_eq!(heap.string_ascii(cafe), None);
        assert_eq!(heap.string_lossy(cafe), Ok("café".to_owned()));

        let pair = heap.alloc_utf16(&[0xD83D, 0xDE00]);
        assert_eq!(heap.string_ascii(pair), None);
        assert_eq!(heap.string_lossy(pair), Ok("😀".to_owned()));
        assert_eq!(heap.string_len(pair), 2);
        let lone = heap.alloc_utf16(&[0x0041, 0xD800, 0x0042]);
        assert_eq!(heap.string_ascii(lone), None);
        assert_eq!(heap.string_lossy(lone), Ok("A\u{FFFD}B".to_owned()));

        let left = heap.alloc_str("abc");
        let right = heap.alloc_str("def");
        let rope = heap.strings.rope(left, right);
        assert_eq!(heap.string_ascii(rope), None);
        assert_eq!(heap.string_lossy(rope), Ok("abcdef".to_owned()));
        assert_eq!(heap.string_ascii(rope), None);

        let parent = heap.alloc_str("abcdefgh");
        let ascii_slice = heap.strings.slice_view(parent, 2, 3);
        assert_eq!(heap.string_ascii(ascii_slice), Some("cde"));
        assert_eq!(heap.string_lossy(ascii_slice), Ok("cde".to_owned()));
        let latin1_parent = heap.alloc_str("aébc");
        let latin1_slice = heap.strings.slice_view(latin1_parent, 1, 2);
        assert_eq!(heap.string_ascii(latin1_slice), None);
        assert_eq!(heap.string_lossy(latin1_slice), Ok("éb".to_owned()));

        let invalid = StringId(u32::MAX);
        assert_eq!(heap.string_ascii(invalid), None);
        assert_eq!(heap.string_lossy(invalid), Ok(String::new()));
        let freed = heap.alloc_str("freed-string");
        assert!(freed.is_gc_managed());
        heap.strings.free_dynamic(freed);
        assert_eq!(heap.string_ascii(freed), None);
        assert_eq!(heap.string_lossy(freed), Ok(String::new()));

        let over_left = heap.alloc_utf16(&[0xD83D, 0xDE00]);
        let over_right = heap.alloc_utf16(&[0x0041, 0x0042, 0x0043]);
        let over = heap.strings.rope(over_left, over_right);
        heap.set_string_max_units(4);
        let err = heap.string_lossy(over).expect_err("over limit");
        assert_eq!(err.kind, ErrorKind::RangeError);
    }

    #[test]
    fn has_active_frames_distinguishes_script_execution_from_host_probes() {
        let mut realm = Realm::new().expect("realm");
        assert!(!realm.vm.has_active_frames());
        let name = realm.vm.atoms.intern("probe");
        let getter = realm.vm.register_native(name, probe_native);
        let global = realm.vm.global_object.expect("global object");
        crate::vm::property::define_accessor_property(
            &mut realm.vm,
            global,
            name,
            getter,
            Value::UNDEFINED,
        )
        .expect("global probe");
        let proto = realm
            .vm
            .alloc_plain_object(SlabClass::Class3, ShapeId::EMPTY);
        let proto_id = proto.as_object().expect("proto object");
        crate::vm::property::define_accessor_property(
            &mut realm.vm,
            proto_id,
            name,
            getter,
            Value::UNDEFINED,
        )
        .expect("proto probe");
        let proto_atom = realm.vm.atoms.intern("protoWithProbe");
        realm.vm.declare_global(proto_atom, proto, true);
        let host = &mut DefaultHost;

        PROBE_DEPTH.with(|cell| cell.set(0));
        let direct = crate::vm::get_property(&mut realm.vm, host, Value::from_object(global), name)
            .expect("global probe read");
        assert_eq!(direct.as_bool(), Some(false));
        assert!(PROBE_DEPTH.with(|cell| cell.get()) > 0);

        let evaluated = realm.eval_value("probe", host).expect("js probe");
        assert_eq!(evaluated.as_bool(), Some(true));

        let object = realm
            .eval_value("var o = { __proto__: protoWithProbe }; o", host)
            .expect("o")
            .as_object()
            .expect("o object");
        let count = realm
            .eval_value(
                "var n = 0; for (let i = 0; i < 6; i++) if (o.probe) n++; n",
                host,
            )
            .expect("loop");
        assert_eq!(count.as_i32(), Some(6));
        PROBE_DEPTH.with(|cell| cell.set(0));
        let rust_proto =
            crate::vm::get_property(&mut realm.vm, host, Value::from_object(object), name)
                .expect("rust proto probe");
        assert_eq!(rust_proto.as_bool(), Some(false));
        assert!(PROBE_DEPTH.with(|cell| cell.get()) > 0);
        assert!(!realm.vm.has_active_frames());
    }
}
