// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Direct serializer for a `JSON.stringify` replacer array (the property list).

use alloc::vec::Vec;

use smallvec::SmallVec;

use super::buf::JsonBuf;
use super::members::{push_key_latin1, read_plain_property_fast};
use super::stringify::{
    DirectResult, FastError, Indent, Serializer, has_own, is_latin1_key, write_json_key,
};
use super::{Ctx, JsonWork, is_callable};
use crate::atom::Atom;
use crate::error::JsError;
use crate::heap::{ElementsKind, FLAG_CALLABLE, ObjHeader, ObjectKind};
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::Vm;

pub(super) struct PickedKey {
    pub(super) atom: Atom,
    pub(super) on_obj_proto: bool,
    pub(super) start: u32,
    pub(super) end: u32,
    pub(super) ascii: bool,
}

pub(super) struct PickedList {
    pub(super) keys: Vec<PickedKey>,
    pub(super) bytes: Vec<u8>,
}

/// Per-shape slot cache for the property list. `last_shape` is `ShapeId::DICT`
/// when the cache is cold, so a taken `last_slots` never looks fresh.
pub(super) struct PickedState<'a> {
    pub(super) picked: &'a PickedList,
    pub(super) last_shape: ShapeId,
    pub(super) last_slots: SmallVec<[u16; 32]>,
}

fn empty_picked() -> PickedList {
    PickedList {
        keys: Vec::new(),
        bytes: Vec::new(),
    }
}

fn intern_i32_atom(vm: &mut Vm, value: i32) -> Atom {
    let mut buf = [0u8; 10];
    if value >= 0 {
        let text = crate::atom::format_u32(value as u32, &mut buf);
        return vm.atoms.intern(text);
    }
    let mut signed = [0u8; 11];
    signed[0] = b'-';
    let text = crate::atom::format_u32(value.unsigned_abs(), &mut buf);
    signed[1..1 + text.len()].copy_from_slice(text.as_bytes());
    let signed_text = core::str::from_utf8(&signed[..1 + text.len()]).unwrap_or("-0");
    vm.atoms.intern(signed_text)
}

fn intern_picked_item(vm: &mut Vm, item: Value) -> Option<Option<Atom>> {
    if let Some(sid) = item.as_string() {
        return Some(Some(crate::vm::ops::string_to_atom(vm, sid)));
    }
    if let Some(int) = item.as_i32() {
        return Some(Some(intern_i32_atom(vm, int)));
    }
    if item.is_f64() {
        let mut buffer = ryu_js::Buffer::new();
        let text = buffer.format(item.as_f64_unchecked());
        return Some(Some(vm.atoms.intern(text)));
    }
    if item.is_object()
        && (super::super::number::boxed_string_id(vm, item).is_some()
            || super::super::number::boxed_number_value(vm, item).is_some())
    {
        return None;
    }
    Some(None)
}

fn push_picked_key(
    vm: &mut Vm,
    object_proto: Option<ObjectId>,
    list: &mut PickedList,
    atom: Atom,
) -> Option<()> {
    if list.keys.iter().any(|key| key.atom == atom) {
        return Some(());
    }
    if list.keys.len() > 64 {
        return None;
    }
    let on_obj_proto = object_proto.is_some_and(|op| has_own(&vm.heap, &vm.heap.header(op), atom));
    let (start, end, ascii) = match vm.atoms.resolve(atom) {
        Some(key) if is_latin1_key(key) => {
            let start = list.bytes.len() as u32;
            push_key_latin1(&mut list.bytes, key);
            let end = list.bytes.len() as u32;
            (start, end, key.is_ascii())
        }
        _ => (0, 0, false),
    };
    list.keys.push(PickedKey {
        atom,
        on_obj_proto,
        start,
        end,
        ascii,
    });
    Some(())
}

fn build_picked_list(vm: &mut Vm, replacer: Value) -> Option<PickedList> {
    let rep_id = replacer.as_object()?;
    let rep_hdr = vm.heap.header(rep_id);
    if rep_hdr.kind != ObjectKind::Array || rep_hdr.shape != ShapeId::DENSE_ARRAY {
        return None;
    }
    let object_proto = vm.intrinsics.object_proto;
    if let Some(op) = object_proto {
        let header = vm.heap.header(op);
        if header.proto.is_some()
            || header.elements.is_some()
            || header.kind != ObjectKind::Ordinary
            || header.shape == ShapeId::PROXY
        {
            return None;
        }
    }
    let inline =
        rep_hdr.elements.is_none() && rep_hdr.flags & crate::heap::FLAG_INLINE_ELEMENTS != 0;
    let (elements, len) = if inline {
        (None, rep_hdr.aux_u32)
    } else {
        let Some(elements) = rep_hdr.elements else {
            return Some(empty_picked());
        };
        let len = match vm.heap.elements.get(elements)? {
            ElementsKind::Empty => return Some(empty_picked()),
            ElementsKind::Sparse(_) => return None,
            kind => kind.len(),
        };
        (Some(elements), len)
    };
    let mut list = empty_picked();
    for index in 0..len {
        let item = match elements {
            Some(elements) => vm.heap.elements.get(elements)?.get(index)?,
            None => vm.heap.inline_value(rep_id, index as u8),
        };
        if item.is_empty() {
            return None;
        }
        let atom = intern_picked_item(vm, item)?;
        let Some(atom) = atom else {
            continue;
        };
        push_picked_key(vm, object_proto, &mut list, atom)?;
    }
    Some(list)
}

pub(crate) fn json_stringify_picked_direct(
    vm: &mut Vm,
    value: Value,
    replacer: Value,
    gap: &str,
) -> Result<DirectResult, JsError> {
    let Some(picked) = build_picked_list(vm, replacer) else {
        return Ok(DirectResult::Fallback);
    };
    let object_proto = vm.intrinsics.object_proto;
    let array_proto = vm.intrinsics.array_proto;
    let date_proto = vm.intrinsics.date_proto;
    let (object_proto_plain, array_proto_plain, date_proto_plain) = if value.is_object() {
        crate::vm::name_lists::json_plain_protos(vm)
    } else {
        (true, true, true)
    };
    let work = JsonWork::from_vm(vm);
    let string_limit = vm.heap.strings.max_string_units() as usize;
    let (heap, atoms, _layouts, scratch) = vm.json_stringify_parts();
    let mut serializer = Serializer {
        out: JsonBuf::from_scratch(scratch).with_limit(string_limit),
        indent: Indent::new(gap),
        stack: SmallVec::new(),
        object_proto,
        array_proto,
        date_proto,
        object_proto_plain,
        array_proto_plain,
        date_proto_plain,
        other_plain_protos: SmallVec::new(),
        picked: Some(PickedState {
            picked: &picked,
            last_shape: ShapeId::DICT,
            last_slots: SmallVec::new(),
        }),
    };
    let result = {
        let ctx = Ctx {
            heap: &*heap,
            atoms: &*atoms,
            work: Some(&work),
        };
        serializer.write_value(value, &ctx, 0, None)
    };
    let out = serializer.out;
    let outcome = out.finish_direct(vm, result);
    work.restore(vm);
    outcome
}

impl Serializer<'_> {
    /// Entry for every object seen while a property list is active: the list
    /// applies at all depths, so the plain and array fast paths are bypassed.
    pub(super) fn write_picked_entry(
        &mut self,
        id: ObjectId,
        header: &ObjHeader,
        ctx: &Ctx<'_>,
        depth: usize,
    ) -> Result<bool, FastError> {
        if header.kind == ObjectKind::Date
            && header.shape == ShapeId::EMPTY
            && header.proto == self.date_proto
            && self.date_proto_plain
        {
            self.write_date_iso(f64::from_bits(header.payload));
            return Ok(true);
        }
        if header.kind == ObjectKind::Array
            && header.shape == ShapeId::DENSE_ARRAY
            && header.proto == self.array_proto
            && self.array_proto_plain
        {
            self.push_stack(id)?;
            let result = self.write_array(id, header, ctx, depth, None);
            self.pop_stack();
            return result.map(|()| true);
        }
        let plain = header.kind == ObjectKind::Ordinary
            && header.aux_u32 == 0
            && (header.flags & FLAG_CALLABLE) == 0
            && header.shape != ShapeId::DICT
            && header.elements.is_none()
            && header.proto == self.object_proto
            && self.object_proto_plain;
        if !plain {
            return Err(FastError::Fallback);
        }
        self.resolve_picked_slots(header, ctx)?;
        let (picked, slots) = match self.picked.as_mut() {
            Some(state) => {
                state.last_shape = ShapeId::DICT;
                (state.picked, core::mem::take(&mut state.last_slots))
            }
            None => return Err(FastError::Fallback),
        };
        self.out.push_ascii_byte(b'{');
        let mut first = true;
        let mut stacked = false;
        let result = self.write_picked_members(
            id,
            header,
            ctx,
            depth,
            picked,
            &slots,
            &mut first,
            &mut stacked,
        );
        if stacked {
            self.pop_stack();
        }
        result?;
        if !first && !self.indent.is_empty() {
            self.indent.newline(&mut self.out, depth);
        }
        self.out.push_ascii_byte(b'}');
        Ok(true)
    }

    fn resolve_picked_slots(&mut self, header: &ObjHeader, ctx: &Ctx<'_>) -> Result<(), FastError> {
        let Some(state) = self.picked.as_mut() else {
            return Err(FastError::Fallback);
        };
        if state.last_shape == header.shape {
            return Ok(());
        }
        if has_own(ctx.heap, header, Atom::TO_JSON) {
            return Err(FastError::Fallback);
        }
        let picked = state.picked;
        state.last_slots.clear();
        for key in &picked.keys {
            match ctx.heap.shapes.lookup(header.shape, key.atom) {
                Some(slot) if slot.flags.is_accessor() => {
                    return Err(FastError::Fallback);
                }
                Some(slot) => state.last_slots.push(slot.offset),
                None if key.on_obj_proto => return Err(FastError::Fallback),
                None => state.last_slots.push(u16::MAX),
            }
        }
        state.last_shape = header.shape;
        Ok(())
    }

    fn emit_picked_key(
        &mut self,
        picked: &PickedList,
        key: &PickedKey,
        first: bool,
        depth: usize,
        ctx: &Ctx<'_>,
    ) {
        if self.indent.is_empty() && key.end > 0 {
            let start = key.start as usize + usize::from(first);
            let raw = &picked.bytes[start..key.end as usize];
            if key.ascii {
                self.out.push_ascii(raw);
            } else {
                self.out.push_latin1(raw);
            }
            return;
        }
        self.write_member_separator(first, depth);
        if key.end > 0 {
            let raw = &picked.bytes[key.start as usize + 1..key.end as usize - 1];
            if key.ascii {
                self.out.push_ascii(raw);
            } else {
                self.out.push_latin1(raw);
            }
        } else {
            let text = ctx.atoms.resolve(key.atom).unwrap_or("");
            write_json_key(&mut self.out, text);
        }
        self.write_colon();
    }

    fn write_picked_value(
        &mut self,
        val: Value,
        id: ObjectId,
        ctx: &Ctx<'_>,
        depth: usize,
        stacked: &mut bool,
    ) -> Result<(), FastError> {
        let Some(obj_id) = val.as_object() else {
            return self.write_scalar_fast(val, ctx, depth);
        };
        if !*stacked {
            self.push_stack(id)?;
            *stacked = true;
        }
        let obj_header = ctx.heap.header(obj_id);
        self.write_object_with_header(obj_id, &obj_header, ctx, depth + 1, None)?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn write_picked_members(
        &mut self,
        id: ObjectId,
        header: &ObjHeader,
        ctx: &Ctx<'_>,
        depth: usize,
        picked: &PickedList,
        slots: &[u16],
        first: &mut bool,
        stacked: &mut bool,
    ) -> Result<(), FastError> {
        for (key_idx, &offset) in slots.iter().enumerate() {
            if offset == u16::MAX {
                continue;
            }
            let key = &picked.keys[key_idx];
            let val = read_plain_property_fast(ctx.heap, id, header, offset);
            if val.is_undefined() || val.is_symbol() {
                continue;
            }
            if let Some(obj_id) = val.as_object() {
                let obj_header = ctx.heap.header(obj_id);
                if is_callable(&obj_header) {
                    // A callable may carry toJSON or a non-plain prototype.
                    return Err(FastError::Fallback);
                }
            }
            self.emit_picked_key(picked, key, *first, depth, ctx);
            *first = false;
            self.write_picked_value(val, id, ctx, depth, stacked)?;
        }
        Ok(())
    }
}
