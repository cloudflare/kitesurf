// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use smallvec::SmallVec;

use super::buf::JsonBuf;
use super::members::read_plain_property_fast;
use super::stringify::{
    DirectResult, FastError, Mode, Serializer, has_own, is_exotic, is_latin1_key, write_json_key,
    write_string,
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
    pub(super) keys: SmallVec<[PickedKey; 8]>,
    pub(super) bytes: SmallVec<[u8; 64]>,
}

pub(super) struct PickedState<'a> {
    pub(super) object_proto: Option<ObjectId>,
    pub(super) array_proto: Option<ObjectId>,
    pub(super) date_proto: Option<ObjectId>,
    pub(super) object_proto_plain: bool,
    pub(super) array_proto_plain: bool,
    pub(super) date_proto_plain: bool,
    pub(super) picked: &'a PickedList,
    pub(super) last_shape: ShapeId,
    pub(super) last_slots: SmallVec<[u16; 8]>,
    pub(super) other_plain_protos: SmallVec<[ObjectId; 8]>,
}

fn empty_picked() -> PickedList {
    PickedList {
        keys: SmallVec::new(),
        bytes: SmallVec::new(),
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

fn push_picked_key_byte(bytes: &mut SmallVec<[u8; 64]>, byte: u8) {
    match byte {
        b'"' => bytes.extend_from_slice(b"\\\""),
        b'\\' => bytes.extend_from_slice(b"\\\\"),
        0..=0x1F => {
            let (escape, len) = super::stringify::control_escape(byte);
            bytes.extend_from_slice(&escape[..len]);
        }
        _ => bytes.push(byte),
    }
}

fn push_picked_key_latin1(bytes: &mut SmallVec<[u8; 64]>, key: &str) {
    bytes.push(b',');
    bytes.push(b'"');
    if key.is_ascii() {
        let mut index = 0;
        let raw = key.as_bytes();
        while index < raw.len() {
            let run = super::scan_ascii_stop::<false>(&raw[index..]);
            if run > 0 {
                bytes.extend_from_slice(&raw[index..index + run]);
                index += run;
            }
            if index >= raw.len() {
                break;
            }
            push_picked_key_byte(bytes, raw[index]);
            index += 1;
        }
    } else {
        for character in key.chars() {
            push_picked_key_byte(bytes, character as u8);
        }
    }
    bytes.push(b'"');
    bytes.push(b':');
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
            push_picked_key_latin1(&mut list.bytes, key);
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
    let Some(elements) = rep_hdr.elements else {
        return Some(empty_picked());
    };
    let len = match vm.heap.elements.get(elements)? {
        ElementsKind::Empty => return Some(empty_picked()),
        ElementsKind::Sparse(_) => return None,
        kind => kind.len(),
    };
    let mut list = empty_picked();
    for index in 0..len {
        let item = vm.heap.elements.get(elements)?.get(index)?;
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
    let mut picked_state = PickedState {
        object_proto,
        array_proto,
        date_proto,
        object_proto_plain,
        array_proto_plain,
        date_proto_plain,
        picked: &picked,
        last_shape: ShapeId::DICT,
        last_slots: SmallVec::new(),
        other_plain_protos: SmallVec::new(),
    };
    let work = JsonWork::from_vm(vm);
    let (heap, atoms, _layouts, scratch) = vm.json_stringify_parts();
    let mut serializer = Serializer {
        out: JsonBuf::from_scratch(scratch),
        gap,
        indent: None,
        stack: SmallVec::new(),
        mode: Mode::Picked(&mut picked_state),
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
    let outcome = match result {
        Ok(true) => {
            let (id, scratch) = out.finish(&mut heap.strings);
            vm.return_json_buf(scratch);
            Ok(DirectResult::Value(id))
        }
        Ok(false) => {
            if let Some(buf) = out.into_reusable_buf() {
                vm.return_json_buf(buf);
            }
            Ok(DirectResult::Omitted)
        }
        Err(FastError::Fallback) => {
            if let Some(buf) = out.into_reusable_buf() {
                vm.return_json_buf(buf);
            }
            Ok(DirectResult::Fallback)
        }
        Err(FastError::Error(error)) => {
            if let Some(buf) = out.into_reusable_buf() {
                vm.return_json_buf(buf);
            }
            Err(error)
        }
    };
    work.restore(vm);
    outcome
}

impl Serializer<'_> {
    fn resolve_picked_slots(&mut self, header: &ObjHeader, ctx: &Ctx<'_>) -> Result<(), FastError> {
        let Mode::Picked(state) = &mut self.mode else {
            return Err(FastError::Fallback);
        };
        let state = &mut **state;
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
        if self.gap.is_empty() && key.end > 0 {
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
        if let Some(obj_id) = val.as_object() {
            if !*stacked {
                self.push_stack(id)?;
                *stacked = true;
            }
            let obj_header = ctx.heap.header(obj_id);
            self.write_object_with_header(obj_id, &obj_header, ctx, depth + 1, None)?;
            return Ok(());
        }
        if val.is_i32() {
            self.push_i32(val.as_i32_unchecked());
        } else if let Some(text) = val.as_string() {
            write_string(&mut self.out, text, ctx.heap);
        } else if val.is_f64() {
            self.push_f64(val.as_f64_unchecked());
        } else if let Some(flag) = val.as_bool() {
            self.out.push_ascii(if flag { b"true" } else { b"false" });
        } else if val.is_null() {
            self.out.push_ascii(b"null");
        } else if val.is_bigint() {
            self.bigint_error::<()>()?;
        } else {
            self.write_value(val, ctx, depth + 1, None)?;
        }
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
                    if self.mode.is_direct()
                        && (is_exotic(&obj_header)
                            || has_own(ctx.heap, &obj_header, Atom::TO_JSON)
                            || !self.is_plain_proto(ctx.heap, obj_header.proto))
                    {
                        return Err(FastError::Fallback);
                    }
                    continue;
                }
            }
            self.emit_picked_key(picked, key, *first, depth, ctx);
            *first = false;
            self.write_picked_value(val, id, ctx, depth, stacked)?;
        }
        Ok(())
    }

    pub(super) fn write_picked_object_entry(
        &mut self,
        id: ObjectId,
        header: &ObjHeader,
        ctx: &Ctx<'_>,
        depth: usize,
    ) -> Result<bool, FastError> {
        let (object_proto, array_proto, object_proto_plain, array_proto_plain) = match &self.mode {
            Mode::Picked(state) => (
                state.object_proto,
                state.array_proto,
                state.object_proto_plain,
                state.array_proto_plain,
            ),
            _ => return Err(FastError::Fallback),
        };
        if header.kind == ObjectKind::Array
            && header.shape == ShapeId::DENSE_ARRAY
            && header.proto == array_proto
            && array_proto_plain
        {
            self.push_stack(id)?;
            let result = self.write_array(header, ctx, depth, None);
            self.pop_stack();
            return result.map(|()| true);
        }
        let plain = header.kind == ObjectKind::Ordinary
            && header.aux_u32 == 0
            && (header.flags & FLAG_CALLABLE) == 0
            && header.shape != ShapeId::DICT
            && header.elements.is_none()
            && header.proto == object_proto
            && object_proto_plain;
        if !plain {
            return Err(FastError::Fallback);
        }
        self.resolve_picked_slots(header, ctx)?;
        let (picked, slots) = match &self.mode {
            Mode::Picked(state) => (state.picked, state.last_slots.clone()),
            _ => return Err(FastError::Fallback),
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
        if !first && !self.gap.is_empty() {
            self.newline_indent(depth);
        }
        self.out.push_ascii_byte(b'}');
        Ok(true)
    }
}
