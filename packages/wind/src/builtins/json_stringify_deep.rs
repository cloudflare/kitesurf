// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Iterative heap-backed writer for plain `JSON.stringify` past `MAX_JSON_DEPTH`,
//! keeping the recursive serializer untouched for ordinary documents.

use alloc::vec::Vec;

use crate::atom::{Atom, AtomTable, format_u64};
use crate::builtins::array::{is_array_value, sparse};
use crate::builtins::json_codec::stringify::{push_f64_buf, push_i32_buf, write_json_key};
use crate::builtins::json_codec::{Indent, JsonBuf, read_plain_property_fast, write_string};
use crate::collections::SeededHashSet;
use crate::error::{ErrorKind, JsError};
use crate::heap::{ElementsKind, FLAG_CALLABLE, Heap, ObjHeader, ObjectKind};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::property::atom_key_value;
use crate::vm::{ELEMENT_ACCESS_WORK, Vm, get_property, own_enumerable_keys};

use super::{
    Property, R, StringifyState, boxed_bigint, err, holder_get, is_callable, is_raw_json,
    key_string, length_of, sval, to_num, to_str, to_text, type_error, write_json_sparse_holes,
    write_key,
};

#[derive(Clone, Copy)]
struct PlainProtos {
    object_proto: Option<ObjectId>,
    array_proto: Option<ObjectId>,
    object_plain: bool,
    array_plain: bool,
}

impl PlainProtos {
    #[optimize(size)]
    fn from_vm(vm: &mut Vm) -> Self {
        let (object_plain, array_plain, _) = crate::vm::name_lists::json_plain_protos(vm);
        Self {
            object_proto: vm.intrinsics.object_proto,
            array_proto: vm.intrinsics.array_proto,
            object_plain,
            array_plain,
        }
    }
}

#[derive(Clone, Copy)]
enum DeepFrame {
    PlainArray {
        id: ObjectId,
        index: u32,
        len: u32,
        root_base: u32,
    },
    SparseArray {
        id: ObjectId,
        index: u32,
        len: u32,
        key_cursor: u32,
        key_base: u32,
        key_end: u32,
        root_base: u32,
        needs_refresh: bool,
    },
    GenericArray {
        id: ObjectId,
        index: u64,
        len: u64,
        root_base: u32,
    },
    Object {
        id: ObjectId,
        shape: ShapeId,
        cursor: u32,
        base: u32,
        end: u32,
        root_base: u32,
        first: bool,
    },
}

enum DeepScalar {
    Written,
    Null,
    Other,
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn stack_limit_error() -> JsError {
    err(ErrorKind::RangeError, "Maximum call stack size exceeded")
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn grow_deep_vec<T>(heap: &mut Heap, list: &mut Vec<T>) -> R<()> {
    let cap = list.capacity();
    let elem = core::mem::size_of::<T>();
    let old_bytes = cap.saturating_mul(elem);
    let add = cap.max(64);
    let new_bytes = cap.saturating_add(add).saturating_mul(elem);
    if new_bytes >= 128 * 1024 {
        heap.ensure_growth_room_below(list.as_ptr() as usize, old_bytes, new_bytes);
    }
    list.try_reserve(add).map_err(|_| stack_limit_error())
}

#[inline]
fn push_deep<T>(heap: &mut Heap, list: &mut Vec<T>, item: T) -> R<()> {
    if list.len() == list.capacity() {
        grow_deep_vec(heap, list)?;
    }
    list.push(item);
    Ok(())
}

#[optimize(size)]
fn insert_active(heap: &mut Heap, active: &mut SeededHashSet<Atom>, id: ObjectId) -> R<()> {
    if active.len() >= active.capacity() {
        let cap = active.capacity();
        let elem = core::mem::size_of::<Atom>();
        let add = cap.max(64);
        let new_bytes = cap.saturating_add(add).saturating_mul(elem);
        if new_bytes >= 128 * 1024 {
            heap.ensure_room_below(new_bytes);
        }
        active.try_reserve(add).map_err(|_| stack_limit_error())?;
    }
    active.insert(Atom(id.raw()));
    Ok(())
}

#[optimize(size)]
fn to_u32(len: usize) -> R<u32> {
    u32::try_from(len).map_err(|_| stack_limit_error())
}

#[optimize(size)]
fn is_array_index(key: &str) -> bool {
    let Some(first) = key.as_bytes().first() else {
        return false;
    };
    if !first.is_ascii_digit() || key.len() > 10 || (key.len() > 1 && key.starts_with('0')) {
        return false;
    }
    key.parse::<u32>().is_ok_and(|index| index != u32::MAX)
}

#[optimize(size)]
fn is_plain_ordinary_shaped(header: &ObjHeader, protos: &PlainProtos) -> bool {
    header.kind == ObjectKind::Ordinary
        && header.aux_u32 == 0
        && (header.flags & FLAG_CALLABLE) == 0
        && header.shape != ShapeId::DICT
        && header.shape != ShapeId::PROXY
        && header.shape != ShapeId::DENSE_ARRAY
        && header.elements.is_none()
        && ((header.proto == protos.object_proto && protos.object_plain) || header.proto.is_none())
}

#[optimize(size)]
fn is_plain_child(heap: &Heap, id: ObjectId, protos: &PlainProtos) -> bool {
    let header = heap.header(id);
    if header.kind == ObjectKind::Array
        && header.shape == ShapeId::DENSE_ARRAY
        && header.proto == protos.array_proto
        && protos.array_plain
    {
        return true;
    }
    is_plain_ordinary_shaped(&header, protos)
        && (header.shape == ShapeId::EMPTY
            || heap.shapes.lookup(header.shape, Atom::TO_JSON).is_none())
}

#[optimize(size)]
fn collect_plain_slots(
    heap: &mut Heap,
    atoms: &AtomTable,
    shape: ShapeId,
    slots: &mut Vec<(Atom, u16)>,
) -> R<Option<u32>> {
    let base = slots.len();
    let mut cursor = shape;
    while cursor.is_dynamic()
        && let Some(data) = heap.shapes.shape(cursor)
    {
        let atom = data.last_atom();
        let slot = data.last_slot();
        cursor = data.parent().unwrap_or(ShapeId::EMPTY);
        if atom == Atom::TO_JSON
            || slot.flags.is_accessor()
            || atoms.resolve(atom).is_some_and(is_array_index)
        {
            slots.truncate(base);
            return Ok(None);
        }
        if atom.is_symbol() || !slot.flags.contains(PropertyFlags::ENUMERABLE) {
            continue;
        }
        push_deep(heap, slots, (atom, slot.offset))?;
    }
    slots[base..].reverse();
    Ok(Some(to_u32(slots.len())?))
}

#[inline]
fn is_deep_scalar(value: Value) -> bool {
    value.is_null() || value.is_bool() || value.is_i32() || value.is_f64() || value.is_string()
}

#[optimize(size)]
fn write_deep_scalar(out: &mut JsonBuf, value: Value, heap: &Heap) -> DeepScalar {
    if value.is_null() {
        out.push_ascii(b"null");
        return DeepScalar::Written;
    }
    if let Some(flag) = value.as_bool() {
        out.push_ascii(if flag { b"true" } else { b"false" });
        return DeepScalar::Written;
    }
    if value.is_i32() {
        push_i32_buf(out, value.as_i32_unchecked());
        return DeepScalar::Written;
    }
    if value.is_f64() {
        push_f64_buf(out, value.as_f64_unchecked());
        return DeepScalar::Written;
    }
    if let Some(id) = value.as_string() {
        write_string(out, id, heap);
        return DeepScalar::Written;
    }
    if value.is_undefined() || value.is_symbol() {
        return DeepScalar::Null;
    }
    DeepScalar::Other
}

struct DeepWriter<'a> {
    out: &'a mut JsonBuf,
    frames: Vec<DeepFrame>,
    slots: Vec<(Atom, u16)>,
    keys: Vec<Value>,
    sparse_keys: Vec<u32>,
    active: SeededHashSet<Atom>,
    protos: PlainProtos,
}

impl StringifyState<'_> {
    #[optimize(size)]
    pub(super) fn write_deep(
        &mut self,
        root: Value,
        root_id: ObjectId,
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
    ) -> R<()> {
        let guard = super::enter_stringify_guard(vm)?;
        let vm = &mut *guard.vm;
        let deep_roots = vm.heap.roots.push_frame();
        let mut active = SeededHashSet::default();
        let mut result = Ok(());
        for &id in &self.stack {
            if let Err(error) = insert_active(&mut vm.heap, &mut active, id) {
                result = Err(error);
                break;
            }
        }
        if result.is_ok() {
            let mut writer = DeepWriter {
                out: &mut self.out,
                frames: Vec::new(),
                slots: Vec::new(),
                keys: Vec::new(),
                sparse_keys: Vec::new(),
                active,
                protos: PlainProtos::from_vm(vm),
            };
            result = writer.run(root, root_id, vm, host);
        }
        vm.heap.roots.pop_frame(deep_roots);
        result
    }
}

impl DeepWriter<'_> {
    #[optimize(size)]
    fn run(
        &mut self,
        root: Value,
        root_id: ObjectId,
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
    ) -> R<()> {
        let root_base = to_u32(vm.heap.roots.len())?;
        vm.root_temp(root);
        self.open_frame(root, root_id, root_base, vm, host)?;
        while !self.frames.is_empty() {
            vm.check_runnable()?;
            vm.charge_work(1)?;
            self.out.check_js()?;
            let kind = match self.frames.last() {
                Some(DeepFrame::PlainArray { .. }) => 0u8,
                Some(DeepFrame::SparseArray { .. }) => 1u8,
                Some(DeepFrame::GenericArray { .. }) => 2u8,
                Some(DeepFrame::Object { shape, .. }) if *shape == ShapeId::DICT => 3u8,
                Some(DeepFrame::Object { .. }) => 4u8,
                None => break,
            };
            match kind {
                0 => self.step_plain_array(vm, host)?,
                1 => self.step_sparse_array(vm, host)?,
                2 => self.step_generic_array(vm, host)?,
                3 => self.step_generic_object(vm, host)?,
                _ => self.step_plain_object(vm, host)?,
            }
        }
        Ok(())
    }

    #[optimize(size)]
    fn open_frame(
        &mut self,
        value: Value,
        id: ObjectId,
        root_base: u32,
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
    ) -> R<()> {
        if self.active.contains(&Atom(id.raw())) {
            return Err(type_error("Converting circular structure to JSON"));
        }
        let header = vm.heap.header(id);
        let plain_array = header.kind == ObjectKind::Array
            && header.shape == ShapeId::DENSE_ARRAY
            && header.proto == self.protos.array_proto
            && self.protos.array_plain;
        if plain_array {
            let kind = header.elements.and_then(|eid| vm.heap.elements.get(eid));
            let len = kind.map_or(0, ElementsKind::len);
            if len == 0 {
                self.out.push_ascii(b"[]");
                vm.heap.roots.truncate(root_base as usize);
                return Ok(());
            }
            let sparse_array = matches!(kind, Some(ElementsKind::Sparse(_)));
            if sparse_array {
                sparse::check_json_array_length(vm, u64::from(len))?;
            }
            insert_active(&mut vm.heap, &mut self.active, id)?;
            let frame = if sparse_array {
                self.open_sparse_frame(id, len, root_base)?
            } else {
                DeepFrame::PlainArray {
                    id,
                    index: 0,
                    len,
                    root_base,
                }
            };
            push_deep(&mut vm.heap, &mut self.frames, frame)?;
            self.out.push_ascii_byte(b'[');
            return Ok(());
        }
        if is_plain_ordinary_shaped(&header, &self.protos) {
            if header.shape == ShapeId::EMPTY {
                self.out.push_ascii(b"{}");
                vm.heap.roots.truncate(root_base as usize);
                return Ok(());
            }
            let base = self.slots.len();
            let base_u32 = to_u32(base)?;
            let end = collect_plain_slots(&mut vm.heap, &vm.atoms, header.shape, &mut self.slots)?;
            if let Some(end) = end {
                if end == base_u32 {
                    self.out.push_ascii(b"{}");
                    vm.heap.roots.truncate(root_base as usize);
                    return Ok(());
                }
                insert_active(&mut vm.heap, &mut self.active, id)?;
                push_deep(
                    &mut vm.heap,
                    &mut self.frames,
                    DeepFrame::Object {
                        id,
                        shape: header.shape,
                        cursor: base_u32,
                        base: base_u32,
                        end,
                        root_base,
                        first: true,
                    },
                )?;
                self.out.push_ascii_byte(b'{');
                return Ok(());
            }
        }
        insert_active(&mut vm.heap, &mut self.active, id)?;
        if is_array_value(vm, host, value)? {
            let len = length_of(vm, host, value)?;
            self.protos = PlainProtos::from_vm(vm);
            if len == 0 {
                self.active.remove(&Atom(id.raw()));
                self.out.push_ascii(b"[]");
                vm.heap.roots.truncate(root_base as usize);
                return Ok(());
            }
            if !sparse::is_dense_array(&vm.heap, value) {
                sparse::check_json_array_length(vm, len)?;
            }
            let frame = if sparse::is_sparse_array(&vm.heap, value)
                && let Ok(len32) = u32::try_from(len)
            {
                self.open_sparse_frame(id, len32, root_base)?
            } else {
                DeepFrame::GenericArray {
                    id,
                    index: 0,
                    len,
                    root_base,
                }
            };
            push_deep(&mut vm.heap, &mut self.frames, frame)?;
            self.out.push_ascii_byte(b'[');
            return Ok(());
        }
        let raw_roots = vm.heap.roots.len();
        let raw = own_enumerable_keys(vm, host, value)?;
        for &key in &raw {
            vm.root_temp(key);
        }
        let key_base = self.keys.len();
        for raw_key in raw {
            let key = key_string(vm, host, raw_key)?;
            if key.is_gc_managed() {
                vm.root_temp(key);
            }
            push_deep(&mut vm.heap, &mut self.keys, key)?;
        }
        let key_end = self.keys.len();
        vm.heap.roots.truncate(raw_roots);
        for index in key_base..key_end {
            let key = self.keys[index];
            if key.is_gc_managed() {
                vm.root_temp(key);
            }
        }
        self.protos = PlainProtos::from_vm(vm);
        if key_end == key_base {
            self.active.remove(&Atom(id.raw()));
            self.out.push_ascii(b"{}");
            vm.heap.roots.truncate(root_base as usize);
            return Ok(());
        }
        let base = to_u32(key_base)?;
        let end = to_u32(key_end)?;
        push_deep(
            &mut vm.heap,
            &mut self.frames,
            DeepFrame::Object {
                id,
                shape: ShapeId::DICT,
                cursor: base,
                base,
                end,
                root_base,
                first: true,
            },
        )?;
        self.out.push_ascii_byte(b'{');
        Ok(())
    }

    #[optimize(size)]
    fn take_first(&mut self) -> bool {
        if let Some(DeepFrame::Object { first, .. }) = self.frames.last_mut() {
            let previous = *first;
            *first = false;
            previous
        } else {
            true
        }
    }

    #[optimize(size)]
    fn emit_property_value(
        &mut self,
        value: Value,
        step_roots: usize,
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
    ) -> R<()> {
        if let Some(id) = value.as_object() {
            let root_base = to_u32(step_roots)?;
            vm.heap.roots.truncate(step_roots);
            vm.root_temp(value);
            return self.open_frame(value, id, root_base, vm, host);
        }
        let _ = write_deep_scalar(self.out, value, &vm.heap);
        vm.heap.roots.truncate(step_roots);
        Ok(())
    }

    #[optimize(size)]
    fn emit_array_property(
        &mut self,
        prop: Option<Property>,
        step_roots: usize,
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
    ) -> R<()> {
        match prop {
            None => {
                self.out.push_ascii(b"null");
                vm.heap.roots.truncate(step_roots);
                Ok(())
            }
            Some(Property::Raw(text)) => {
                self.out.push_utf8(&text);
                vm.heap.roots.truncate(step_roots);
                Ok(())
            }
            Some(Property::Value(value)) => self.emit_property_value(value, step_roots, vm, host),
        }
    }

    #[optimize(size)]
    fn emit_object_property(
        &mut self,
        key: Value,
        prop: Property,
        step_roots: usize,
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
    ) -> R<()> {
        if !self.take_first() {
            self.out.push_ascii_byte(b',');
        }
        write_key(self.out, vm, host, key)?;
        self.out.push_ascii_byte(b':');
        match prop {
            Property::Raw(text) => {
                self.out.push_utf8(&text);
                vm.heap.roots.truncate(step_roots);
                Ok(())
            }
            Property::Value(value) => self.emit_property_value(value, step_roots, vm, host),
        }
    }

    #[optimize(size)]
    fn emit_object_option(
        &mut self,
        prop: Option<Property>,
        key: Value,
        step_roots: usize,
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
    ) -> R<()> {
        match prop {
            Some(prop) => self.emit_object_property(key, prop, step_roots, vm, host),
            None => {
                vm.heap.roots.truncate(step_roots);
                Ok(())
            }
        }
    }

    #[optimize(size)]
    fn open_sparse_frame(&self, id: ObjectId, len: u32, root_base: u32) -> R<DeepFrame> {
        let key_base = to_u32(self.sparse_keys.len())?;
        Ok(DeepFrame::SparseArray {
            id,
            index: 0,
            len,
            key_cursor: key_base,
            key_base,
            key_end: key_base,
            root_base,
            needs_refresh: true,
        })
    }

    #[optimize(size)]
    fn step_plain_array(&mut self, vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> R<()> {
        let (id, prev, len, root_base) = {
            let Some(DeepFrame::PlainArray {
                id,
                index,
                len,
                root_base,
            }) = self.frames.last_mut()
            else {
                return Ok(());
            };
            let prev = *index;
            *index = prev + 1;
            (*id, prev, *len, *root_base)
        };
        if prev == len {
            self.frames.pop();
            self.out.push_ascii_byte(b']');
            self.active.remove(&Atom(id.raw()));
            vm.heap.roots.truncate(root_base as usize);
            return Ok(());
        }
        if prev > 0 {
            self.out.push_ascii_byte(b',');
        }
        let step_roots = vm.heap.roots.len();
        let header = vm.heap.header(id);
        let still_plain = header.shape == ShapeId::DENSE_ARRAY
            && header.proto == self.protos.array_proto
            && self.protos.array_plain;
        if still_plain {
            let value = header
                .elements
                .and_then(|eid| vm.heap.elements.get(eid))
                .and_then(|kind| kind.get(prev));
            if let Some(value) = value
                && !value.is_empty()
            {
                match write_deep_scalar(self.out, value, &vm.heap) {
                    DeepScalar::Written => return Ok(()),
                    DeepScalar::Null => {
                        self.out.push_ascii(b"null");
                        return Ok(());
                    }
                    DeepScalar::Other => {}
                }
                if let Some(child_id) = value.as_object()
                    && is_plain_child(&vm.heap, child_id, &self.protos)
                {
                    let root_base = to_u32(step_roots)?;
                    vm.heap.roots.truncate(step_roots);
                    vm.root_temp(value);
                    return self.open_frame(value, child_id, root_base, vm, host);
                }
                let mut buf = [0u8; 20];
                let key = sval(vm, format_u64(u64::from(prev), &mut buf));
                vm.root_temp(key);
                let prop = self.resolve_deep_value(vm, host, value, key)?;
                return self.emit_array_property(prop, step_roots, vm, host);
            }
        }
        let mut buf = [0u8; 20];
        let key = sval(vm, format_u64(u64::from(prev), &mut buf));
        vm.root_temp(key);
        let holder = Value::from_object(id);
        let prop = self.resolve_deep_property(vm, host, key, holder)?;
        self.emit_array_property(prop, step_roots, vm, host)
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn refresh_sparse_keys(
        &mut self,
        vm: &mut Vm,
        holder: Value,
        index: u32,
        len: u32,
        key_base: u32,
    ) -> R<Option<u32>> {
        self.sparse_keys.truncate(key_base as usize);
        let Some((_, elements)) = sparse::plain_sparse_elements(vm, holder) else {
            return Ok(None);
        };
        let (start, end) = (u64::from(index), u64::from(len));
        let keys = sparse::collect_sparse_keys(vm, elements, start, end, ELEMENT_ACCESS_WORK)?;
        let Some(keys) = keys else {
            return Ok(None);
        };
        for key in keys {
            push_deep(&mut vm.heap, &mut self.sparse_keys, key)?;
        }
        Ok(Some(to_u32(self.sparse_keys.len())?))
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn step_sparse_array(&mut self, vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> R<()> {
        let Some(DeepFrame::SparseArray {
            id,
            index,
            len,
            mut key_cursor,
            key_base,
            mut key_end,
            root_base,
            needs_refresh,
        }) = self.frames.last().copied()
        else {
            return Ok(());
        };
        let holder = Value::from_object(id);
        if needs_refresh && index < len {
            let Some(new_end) = self.refresh_sparse_keys(vm, holder, index, len, key_base)? else {
                // Prototype or shape no longer guarantees clean holes;
                // fall back to per-index lookups just like write_array.
                if let Some(frame) = self.frames.last_mut() {
                    *frame = DeepFrame::GenericArray {
                        id,
                        index: u64::from(index),
                        len: u64::from(len),
                        root_base,
                    };
                }
                return self.step_generic_array(vm, host);
            };
            key_cursor = key_base;
            key_end = new_end;
        }
        if index == len || key_cursor == key_end {
            let count = u64::from(len) - u64::from(index);
            write_json_sparse_holes(vm, self.out, &Indent::new(""), 0, u64::from(index), count)?;
            self.frames.pop();
            self.sparse_keys.truncate(key_base as usize);
            self.out.push_ascii_byte(b']');
            self.active.remove(&Atom(id.raw()));
            vm.heap.roots.truncate(root_base as usize);
            return Ok(());
        }
        let key_u32 = self.sparse_keys[key_cursor as usize];
        let k = u64::from(key_u32);
        let holes = k - u64::from(index);
        write_json_sparse_holes(vm, self.out, &Indent::new(""), 0, u64::from(index), holes)?;
        vm.charge_work(ELEMENT_ACCESS_WORK)?;
        self.out.check_js()?;
        if key_u32 > 0 {
            self.out.push_ascii_byte(b',');
        }
        let eid = vm.heap.header(id).elements;
        let elem = eid.and_then(|eid| vm.heap.elements.get_elem(eid, key_u32));
        let may_mutate = elem.is_none_or(|v| v.is_empty() || v.is_object() || v.is_bigint());
        if may_mutate {
            self.sparse_keys.truncate(key_base as usize);
        }
        if let Some(DeepFrame::SparseArray {
            index: cur,
            key_cursor: cursor,
            key_end: end,
            needs_refresh: refresh,
            ..
        }) = self.frames.last_mut()
        {
            *cur = key_u32 + 1;
            *cursor = if may_mutate { key_base } else { key_cursor + 1 };
            *end = if may_mutate { key_base } else { key_end };
            *refresh = may_mutate;
        }
        if !may_mutate && let Some(value) = elem {
            if let DeepScalar::Null = write_deep_scalar(self.out, value, &vm.heap) {
                self.out.push_ascii(b"null");
            }
            return self.out.check_js();
        }
        let step_roots = vm.heap.roots.len();
        let mut buf = [0u8; 20];
        let key = sval(vm, format_u64(k, &mut buf));
        vm.root_temp(key);
        let prop = self.resolve_deep_property(vm, host, key, holder)?;
        self.emit_array_property(prop, step_roots, vm, host)?;
        self.out.check_js()
    }

    #[optimize(size)]
    fn step_generic_array(&mut self, vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> R<()> {
        let (id, prev, len, root_base) = {
            let Some(DeepFrame::GenericArray {
                id,
                index,
                len,
                root_base,
            }) = self.frames.last_mut()
            else {
                return Ok(());
            };
            let prev = *index;
            *index = prev + 1;
            (*id, prev, *len, *root_base)
        };
        if prev == len {
            self.frames.pop();
            self.out.push_ascii_byte(b']');
            self.active.remove(&Atom(id.raw()));
            vm.heap.roots.truncate(root_base as usize);
            return Ok(());
        }
        vm.charge_work(ELEMENT_ACCESS_WORK)?;
        self.out.check_js()?;
        if prev > 0 {
            self.out.push_ascii_byte(b',');
        }
        let step_roots = vm.heap.roots.len();
        let mut buf = [0u8; 20];
        let key = sval(vm, format_u64(prev, &mut buf));
        vm.root_temp(key);
        let holder = Value::from_object(id);
        let prop = self.resolve_deep_property(vm, host, key, holder)?;
        self.emit_array_property(prop, step_roots, vm, host)?;
        self.out.check_js()
    }

    #[optimize(size)]
    fn step_plain_object(&mut self, vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> R<()> {
        let (id, shape, cursor, base, end, root_base) = {
            let Some(DeepFrame::Object {
                id,
                shape,
                cursor,
                base,
                end,
                root_base,
                ..
            }) = self.frames.last_mut()
            else {
                return Ok(());
            };
            let cur = *cursor;
            *cursor = cur + 1;
            (*id, *shape, cur, *base, *end, *root_base)
        };
        if cursor == end {
            self.frames.pop();
            self.out.push_ascii_byte(b'}');
            self.slots.truncate(base as usize);
            self.active.remove(&Atom(id.raw()));
            vm.heap.roots.truncate(root_base as usize);
            return Ok(());
        }
        let (atom, offset) = self.slots[cursor as usize];
        let step_roots = vm.heap.roots.len();
        let header = vm.heap.header(id);
        if header.shape == shape && header.elements.is_none() {
            let value = read_plain_property_fast(&vm.heap, id, &header, offset);
            if value.is_undefined() || value.is_symbol() {
                return Ok(());
            }
            if is_deep_scalar(value) {
                let Some(key_str) = vm.atoms.resolve(atom) else {
                    return Ok(());
                };
                if !self.take_first() {
                    self.out.push_ascii_byte(b',');
                }
                write_json_key(self.out, key_str);
                self.out.push_ascii_byte(b':');
                let _ = write_deep_scalar(self.out, value, &vm.heap);
                return Ok(());
            }
            if let Some(child_id) = value.as_object()
                && is_plain_child(&vm.heap, child_id, &self.protos)
            {
                let Some(key_str) = vm.atoms.resolve(atom) else {
                    return Ok(());
                };
                if self.active.contains(&Atom(child_id.raw())) {
                    return Err(type_error("Converting circular structure to JSON"));
                }
                if !self.take_first() {
                    self.out.push_ascii_byte(b',');
                }
                write_json_key(self.out, key_str);
                self.out.push_ascii_byte(b':');
                let root_base = to_u32(step_roots)?;
                vm.heap.roots.truncate(step_roots);
                vm.root_temp(value);
                return self.open_frame(value, child_id, root_base, vm, host);
            }
            let key = atom_key_value(vm, atom);
            vm.root_temp(key);
            let prop = self.resolve_deep_value(vm, host, value, key)?;
            return self.emit_object_option(prop, key, step_roots, vm, host);
        }
        let key = atom_key_value(vm, atom);
        vm.root_temp(key);
        let holder = Value::from_object(id);
        let prop = self.resolve_deep_property(vm, host, key, holder)?;
        self.emit_object_option(prop, key, step_roots, vm, host)
    }

    #[optimize(size)]
    fn step_generic_object(&mut self, vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> R<()> {
        let (id, cursor, base, end, root_base) = {
            let Some(DeepFrame::Object {
                id,
                cursor,
                base,
                end,
                root_base,
                ..
            }) = self.frames.last_mut()
            else {
                return Ok(());
            };
            let cur = *cursor;
            *cursor = cur + 1;
            (*id, cur, *base, *end, *root_base)
        };
        if cursor == end {
            self.frames.pop();
            self.out.push_ascii_byte(b'}');
            self.keys.truncate(base as usize);
            self.active.remove(&Atom(id.raw()));
            vm.heap.roots.truncate(root_base as usize);
            return Ok(());
        }
        let key = self.keys[cursor as usize];
        let step_roots = vm.heap.roots.len();
        let holder = Value::from_object(id);
        let prop = self.resolve_deep_property(vm, host, key, holder)?;
        self.emit_object_option(prop, key, step_roots, vm, host)
    }

    #[optimize(size)]
    fn resolve_deep_property(
        &mut self,
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
        key: Value,
        holder: Value,
    ) -> R<Option<Property>> {
        let value = holder_get(vm, host, holder, key)?;
        self.protos = PlainProtos::from_vm(vm);
        self.resolve_deep_value(vm, host, value, key)
    }

    #[optimize(size)]
    fn resolve_deep_value(
        &mut self,
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
        mut value: Value,
        key: Value,
    ) -> R<Option<Property>> {
        vm.root_temp(value);
        if value.is_object() || value.is_bigint() {
            let to_json = get_property(vm, host, value, Atom::TO_JSON)?;
            self.protos = PlainProtos::from_vm(vm);
            if is_callable(vm, to_json) {
                let call_args = [key];
                value = vm.call_value(to_json, value, &call_args, host)?;
                self.protos = PlainProtos::from_vm(vm);
                vm.root_temp(value);
            }
        }
        if let Some(id) = value.as_object() {
            if is_raw_json(&vm.heap.header(id)) {
                let atom = vm.atoms.intern("rawJSON");
                let raw = get_property(vm, host, value, atom)?;
                self.protos = PlainProtos::from_vm(vm);
                let text = to_text(vm, host, raw)?;
                self.protos = PlainProtos::from_vm(vm);
                return Ok(Some(Property::Raw(text)));
            }
            if let Some(big) = boxed_bigint(vm, id) {
                value = big;
            } else if crate::builtins::number::boxed_number_value(vm, value).is_some() {
                value = Value::from_f64(to_num(vm, host, value)?);
                self.protos = PlainProtos::from_vm(vm);
                vm.root_temp(value);
            } else if crate::builtins::number::boxed_string_id(vm, value).is_some() {
                value = Value::from_string(to_str(vm, host, value)?);
                self.protos = PlainProtos::from_vm(vm);
                vm.root_temp(value);
            } else if let Some(flag) = crate::builtins::number::boxed_boolean_value(vm, value) {
                value = if flag { Value::TRUE } else { Value::FALSE };
            }
        }
        if value.is_bigint() {
            return Err(type_error("Do not know how to serialize a BigInt"));
        }
        let Some(id) = value.as_object() else {
            let writable =
                value.is_null() || value.is_bool() || value.is_string() || value.is_number();
            return Ok(writable.then_some(Property::Value(value)));
        };
        if is_callable(vm, value) {
            return Ok(None);
        }
        if self.active.contains(&Atom(id.raw())) {
            return Err(type_error("Converting circular structure to JSON"));
        }
        Ok(Some(Property::Value(value)))
    }
}

#[cfg(test)]
#[path = "json_stringify_deep_tests.rs"]
mod tests;
