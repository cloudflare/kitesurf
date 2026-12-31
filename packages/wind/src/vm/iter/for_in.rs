// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Loops over the enumerable names of an object and its prototypes.

use alloc::vec::Vec;

use smallvec::SmallVec;

use super::*;
use crate::builtins::object::{element_value, own_entry, parse_index_string};
use crate::shape::PropertyFlags;
use crate::value::ElementsId;
use crate::vm::ELEMENT_ACCESS_WORK;
use crate::vm::dispatch_cold::Pin;
use crate::vm::ic::watch;
use crate::vm::plain_object::{self, stores_names, visit_names};

type Host<'a> = &'a mut dyn HostHooks<Vm>;
type Names = SmallVec<[Atom; 8]>;
mod start;
use start::{start_dict_regs, start_elements_regs};

// A list starts with a shape, and an object that still has it also has all the names. After that
// come the elements, as numbers, and then the names. Lists without elements can be shared.
const SHAPE: u32 = 0;
const FIRST_ITEM: u32 = 1;
const NO_SHAPE_I32: i32 = -1;
/// Marks a list whose names all have to be looked up again. No object has this shape. A
/// dictionary can lose a name without changing its shape, and so can a prototype.
const NO_SHAPE: Value = Value::from_i32(NO_SHAPE_I32);
const NO_OFFSET: Value = Value::from_i32(-1);
const DICT_TAG_I32: i32 = -2;
const ELEM_TAG_I32: i32 = -3;
const PROTO_TAG_I32: i32 = -4;
const DICT_TAG: Value = Value::from_i32(DICT_TAG_I32);
const ELEM_TAG: Value = Value::from_i32(ELEM_TAG_I32);
const PROTO_TAG: Value = Value::from_i32(PROTO_TAG_I32);
const FIRST_DICT_ITEM: u32 = 2;
const FIRST_PROTO_ITEM: u32 = 5;

/// Starts a for-in enumerator over own and inherited enumerable keys.
pub(crate) fn for_in_start_register(
    vm: &mut Vm,
    host: Host<'_>,
    source: Value,
    dst: usize,
    _instr_pc: u32,
) -> Result<(), JsError> {
    if source.is_nullish() {
        write_empty_regs(vm, dst);
        return Ok(());
    }
    let base = vm.enter_roots();
    vm.root_temp(source);
    let result = start_for_in(vm, host, source, dst);
    vm.exit_roots(base);
    result
}

fn write_empty_regs(vm: &mut Vm, dst: usize) {
    if let Some(regs) = vm.regs.get_mut(dst..dst + 4) {
        regs[0] = Value::NULL;
        regs[1] = Value::UNDEFINED;
        regs[2] = Value::UNDEFINED;
        regs[3] = Value::UNDEFINED;
    }
}

fn start_for_in(vm: &mut Vm, host: Host<'_>, source: Value, dst: usize) -> Result<(), JsError> {
    let (target, first_cursor, list) = match start_named_regs(vm, source)? {
        Some(started) => started,
        None => {
            let source = if source.is_object() {
                source
            } else {
                let boxed = crate::builtins::number::box_primitive(vm, host, source)?;
                vm.root_temp(boxed);
                boxed
            };
            let mut items = every_key(vm, host, source)?;
            items.insert(SHAPE as usize, NO_SHAPE);
            let list = new_array(vm, ElementsKind::PackedValues(items));
            vm.root_temp(list);
            (source, FIRST_ITEM as i32, list)
        }
    };
    if target.is_null() {
        write_empty_regs(vm, dst);
        return Ok(());
    }
    let Some(list_elems) = list.as_object().and_then(|id| vm.heap.elements_of(id)) else {
        write_empty_regs(vm, dst);
        return Ok(());
    };
    if vm.heap.elements.len(list_elems) <= first_cursor as u32 {
        write_empty_regs(vm, dst);
        return Ok(());
    }
    vm.regs[dst] = target;
    vm.regs[dst + 1] = Value::from_i32(first_cursor);
    vm.regs[dst + 2] = list;
    vm.regs[dst + 3] = Value::from_i32(list_elems.raw() as i32);
    Ok(())
}

/// Collects candidate string keys across `source`'s prototype chain for the slow path.
/// Proxy descriptors are deferred to `key_if_present` so traps run lazily per step.
#[optimize(size)]
fn every_key(vm: &mut Vm, host: Host<'_>, source: Value) -> Result<Vec<Value>, JsError> {
    let mut keys = Vec::new();
    let mut seen = crate::collections::FxHashSet::<Atom>::default();
    let mut current = source;
    for _ in 0..256 {
        let Some(id) = current.as_object() else {
            break;
        };
        let header = vm.heap.header(id);
        let is_proxy = property_cold::is_proxy_object(header);
        let own = if header.kind == ObjectKind::Host {
            host.host_own_keys(vm, header.host_handle())?
        } else {
            crate::vm::own_property_keys(vm, host, current)?
        };
        for &key in &own {
            vm.root_temp(key);
        }
        for key in own {
            let Some(text) = key.as_string() else {
                continue;
            };
            if !seen.insert(ops::string_to_atom(vm, text)) {
                continue;
            }
            if is_proxy {
                keys.push(key);
                continue;
            }
            let desc = property_cold::get_own_property_desc(vm, host, current, key)?;
            if desc.is_some_and(|desc| desc.enumerable == Some(true)) {
                keys.push(key);
            }
        }
        let proto = if is_proxy {
            crate::builtins::proxy::proxy_get_prototype_of(vm, host, id)?
        } else {
            let header = vm.heap.header(id);
            if header.kind == ObjectKind::Host {
                host.host_get_proto(vm, header.host_handle())?
            } else {
                header.proto
            }
        };
        let Some(proto) = proto else {
            break;
        };
        current = Value::from_object(proto);
        vm.root_temp(current);
    }
    Ok(keys)
}

/// Starts a loop over an object whose names are all in shapes and dictionaries, and so are those
/// of its prototypes. Returns `None` for the others.
fn start_named_regs(vm: &mut Vm, source: Value) -> Result<Option<(Value, i32, Value)>, JsError> {
    let Some(id) = source.as_object() else {
        return Ok(None);
    };
    let header = vm.heap.header(id);
    if !stores_names(vm, id, header) || !inherits_no_elements(vm, header.proto) {
        return Ok(None);
    }
    let count = stored_elements(vm, header.elements);
    vm.charge_work(count * ELEMENT_ACCESS_WORK)?;
    crate::vm::name_lists::proto_is_empty_for_in(vm, header.proto);
    let empty_proto = header
        .proto
        .is_none_or(|p| crate::vm::name_lists::is_known_empty_for_in_proto(vm, p));
    let element_fast = header.elements.is_some()
        && ((header.kind == ObjectKind::Ordinary && header.shape == ShapeId::EMPTY)
            || (header.kind == ObjectKind::Array && header.shape == ShapeId::DENSE_ARRAY));
    if empty_proto
        && element_fast
        && let Some(started) = start_elements_regs(vm, source, id, header)
    {
        return Ok(Some(started));
    }
    if empty_proto
        && header.kind == ObjectKind::Ordinary
        && header.elements.is_none()
        && header.shape == ShapeId::DICT
        && let Some(started) = start_dict_regs(vm, source, id, header)
    {
        return Ok(Some(started));
    }
    let list = names_of(vm, id, header).and_then(|names| {
        vm.root_temp(names);
        match header.elements.filter(|_| count > 0) {
            Some(elements) => with_elements(vm, elements, names),
            None => Some(names),
        }
    });
    let Some(list) = list else {
        return Ok(None);
    };
    let head = list
        .as_object()
        .and_then(|id| vm.heap.elements_of(id))
        .and_then(|elems| vm.heap.elements.get_elem(elems, SHAPE));
    let first = if head == Some(PROTO_TAG) {
        FIRST_PROTO_ITEM
    } else {
        FIRST_ITEM
    };
    Ok(Some((source, first as i32, list)))
}

/// Built-ins write elements without starting an epoch, so a shared list cannot answer this. An
/// index that is inherited would come after the names of the object.
fn inherits_no_elements(vm: &Vm, start: Option<ObjectId>) -> bool {
    let mut current = start;
    while let Some(id) = current {
        if stored_elements(vm, vm.heap.elements_of(id)) > 0 {
            return false;
        }
        current = vm.heap.proto_of(id);
    }
    true
}

fn stored_elements(vm: &Vm, elements: Option<ElementsId>) -> u64 {
    match elements.and_then(|elements| vm.heap.elements.get(elements)) {
        Some(ElementsKind::Sparse(map)) => map.len() as u64,
        Some(kind) => u64::from(kind.len()),
        None => 0,
    }
}

/// Returns the list of the names of `id`, which is the same for all objects with its shape and
/// its prototype.
fn names_of(vm: &mut Vm, id: ObjectId, header: ObjHeader) -> Option<Value> {
    let (shape, proto) = (header.shape, header.proto);
    let epoch = vm.heap.shapes.global_proto_epoch_u32();
    if let Some(list) = vm
        .name_lists
        .find_for_in(shape, proto, epoch)
        .map(|(list, _, _)| list)
    {
        return Some(Value::from_object(list));
    }
    #[cfg(test)]
    crate::counters::count(crate::counters::Event::NameList);
    let (names, all_own) = collect_names(vm, id)?;
    let fast = all_own && shape.is_dynamic();
    let proto_fast = !all_own && shape.is_dynamic() && proto.is_some();
    let mut items;
    if proto_fast {
        let proto_id = proto?;
        watch(vm, proto_id, None);
        items = Vec::with_capacity(FIRST_PROTO_ITEM as usize + names.len());
        items.push(PROTO_TAG);
        items.push(Value::from_i32(shape.0 as i32));
        items.push(Value::from_i32(proto_id.raw() as i32));
        items.push(Value::from_i32(0));
        items.push(Value::from_i32(0));
        for name in names {
            let key = property::atom_key_value(vm, name);
            vm.root_temp(key);
            items.push(key);
        }
    } else {
        let stride = if fast { 2 } else { 1 };
        items = Vec::with_capacity(names.len() * stride + FIRST_ITEM as usize);
        items.push(if fast {
            Value::from_i32(shape.0 as i32)
        } else {
            NO_SHAPE
        });
        for name in names {
            let key = property::atom_key_value(vm, name);
            vm.root_temp(key);
            items.push(key);
            if fast {
                let offset = vm
                    .heap
                    .shapes
                    .lookup(shape, name)
                    .filter(|slot| !slot.flags.is_accessor())
                    .map_or(NO_OFFSET, |slot| Value::from_i32(i32::from(slot.offset)));
                items.push(offset);
            }
        }
    }
    let list = new_array(vm, ElementsKind::PackedValues(items));
    if proto_fast {
        let list_id = list.as_object()?;
        let list_elems = vm.heap.elements_of(list_id)?;
        let gepoch = vm.heap.shapes.global_proto_epoch();
        let _ = vm
            .heap
            .elements
            .overwrite(list_elems, 3, Value::from_i32(gepoch as i32));
        let _ = vm
            .heap
            .elements
            .overwrite(list_elems, 4, Value::from_i32((gepoch >> 32) as i32));
        let first = if vm.heap.elements.len(list_elems) <= FIRST_PROTO_ITEM {
            0
        } else {
            FIRST_PROTO_ITEM as u8
        };
        let epoch_u32 = vm.fresh_global_proto_epoch_u32();
        vm.name_lists
            .insert(shape, proto, epoch_u32, list_id, list_elems, first);
        return Some(list);
    }
    if shape != ShapeId::DICT {
        if let Some(proto) = proto {
            watch(vm, proto, None);
        }
        // The allocation can have started a new epoch, and only a page changes prototypes.
        // So what was collected is still true in the current one.
        let epoch = vm.fresh_global_proto_epoch_u32();
        debug_assert_ne!(epoch, u32::MAX);
        let list_id = list.as_object()?;
        let list_elems = vm.heap.elements_of(list_id)?;
        let first = if vm.heap.elements.len(list_elems) <= FIRST_ITEM {
            0
        } else {
            FIRST_ITEM as u8
        };
        vm.name_lists
            .insert(shape, proto, epoch, list_id, list_elems, first);
    }
    Some(list)
}

/// Collects the names of an object and its prototypes in the order of the loop, and tells whether
/// all are its own. Returns `None` when something other than the names decides.
#[optimize(size)]
fn collect_names(vm: &Vm, id: ObjectId) -> Option<(Names, bool)> {
    let mut names = Names::new();
    let mut indices = SmallVec::<[u64; 8]>::new();
    let mut below = SmallVec::<[ObjectId; 4]>::new();
    let mut own = 0;
    let mut current = Some(id);
    while let Some(id) = current {
        if !below.is_empty() && crate::vm::name_lists::is_known_empty_for_in_proto(vm, id) {
            break;
        }
        let start = names.len();
        let hidden = |name| below.iter().any(|&object| has_own_name(vm, object, name));
        let listed = visit_names(vm, id, |property| {
            let name = property.name;
            let shown = property.flags.contains(PropertyFlags::ENUMERABLE) && !hidden(name);
            match property_cold::atom_index(vm, name) {
                Some(_) if !below.is_empty() => return false,
                Some(index) if shown => {
                    indices.push((u64::from(index) << 32) | u64::from(name.0));
                }
                None if shown => names.push(name),
                _ => {}
            }
            true
        });
        if !listed {
            return None;
        }
        names[start..].reverse();
        if below.is_empty() {
            own = names.len();
        }
        below.push(id);
        current = vm.heap.proto_of(id);
    }
    let all_own = own == names.len();
    crate::cold_sort::cold_sort_u64(&mut indices);
    names.insert_many(0, indices.into_iter().map(|packed| Atom(packed as u32)));
    Some((names, all_own))
}

fn has_own_name(vm: &Vm, id: ObjectId, name: Atom) -> bool {
    let length_of_array = name == Atom::LENGTH && vm.heap.kind_of(id) == ObjectKind::Array;
    length_of_array || own_entry(vm, id, name).is_some()
}

/// Makes a list for one object, with its elements before the shared names. They stay numbers
/// until the loop gets to them, because each one needs a new string.
#[optimize(size)]
fn with_elements(vm: &mut Vm, elements: ElementsId, names: Value) -> Option<Value> {
    let names = vm.heap.elements_of(names.as_object()?)?;
    let (ElementsKind::PackedValues(names), stored) = (
        vm.heap.elements.get(names)?,
        vm.heap.elements.get(elements)?,
    ) else {
        return None;
    };
    let (shape, names) = names.split_first()?;
    let (shape, names) = if *shape == PROTO_TAG {
        (&NO_SHAPE, names.get((FIRST_PROTO_ITEM as usize - 1)..)?)
    } else {
        (shape, names)
    };
    let first = names.first().and_then(|name| name.as_string());
    let first = first.and_then(|name| vm.heap.strings.ascii_text(name));
    if first.and_then(parse_index_string).is_some() {
        return None;
    }
    let present = |index: &u32| stored.get(*index).is_some_and(|value| !value.is_empty());
    let mut indices: Vec<u32> = match stored {
        ElementsKind::Sparse(map) => map.keys().copied().filter(present).collect(),
        kind => (0..kind.len()).filter(present).collect(),
    };
    if matches!(stored, ElementsKind::Sparse(_)) {
        crate::cold_sort::cold_sort_u32(&mut indices, &mut |left, right| left.cmp(&right));
    }
    let fast = *shape != NO_SHAPE;
    let mut items = Vec::with_capacity(1 + indices.len() * if fast { 2 } else { 1 } + names.len());
    items.push(*shape);
    for &index in &indices {
        items.push(Value::from_i32(index as i32));
        if fast {
            items.push(NO_OFFSET);
        }
    }
    items.extend_from_slice(names);
    Some(new_array(vm, ElementsKind::PackedValues(items)))
}

fn for_in_next_parts(
    vm: &mut Vm,
    host: Host<'_>,
    target: Value,
    cursor: i32,
    list: Value,
) -> Result<(Value, bool, i32), JsError> {
    let Some(list) = list.as_object().and_then(|list| vm.heap.elements_of(list)) else {
        return Err(internal_error("invalid for-in state"));
    };
    let shape = target.as_object().map(|id| vm.heap.shape_of(id).0 as i32);
    let listed = vm.heap.elements.get_elem(list, SHAPE);
    let keeps_names = shape.is_some()
        && listed
            .and_then(Value::as_i32)
            .is_some_and(|s| s >= 0 && Some(s) == shape);
    let has_offsets = listed != Some(NO_SHAPE) && listed != Some(PROTO_TAG);
    let step = if has_offsets { 2u32 } else { 1u32 };
    let mut cursor = cursor as u32;
    while let Some(item) = vm.heap.elements.get_elem(list, cursor) {
        cursor += step;
        let key = if keeps_names && item.is_string() {
            Some(item)
        } else {
            key_if_present(vm, host, target, item)?
        };
        if let Some(key) = key {
            return Ok((key, false, cursor as i32));
        }
    }
    Ok((Value::UNDEFINED, true, cursor as i32))
}

/// Steps or starts a cached `for-in` loop directly from `run_u32` without `vm::ext::exec`'s
/// frame. Returns the word offset from `ipc` on a hit, or `0` to fall back untouched.
#[inline(never)]
pub(crate) fn for_in_fast(vm: &mut Vm, pin: Pin, word: u32, payload: u32) -> i32 {
    let op_byte = (word >> 8) as u8;
    let arg0 = crate::compiler::bytecode::decode_bx(word);
    if op_byte == crate::compiler::bytecode::ExtOp::ForInStart as u8 {
        return if for_in_start_fast(vm, pin, arg0 as u8, payload as u8) {
            2
        } else {
            0
        };
    }
    for_in_next_fast(vm, pin, arg0 as u8, (arg0 >> 8) as u8, payload)
}

/// Starts a cached plain-object `for-in` loop without `exec_ext`. Returns `false` on a
/// cache miss, elements, globals, or exotic objects so `for_in_start_register` takes over.
#[inline(always)]
fn for_in_start_fast(vm: &mut Vm, pin: Pin, dst: u8, src: u8) -> bool {
    let source = pin.reg(usize::from(src));
    let d = usize::from(dst);
    if source.is_nullish() {
        write_fast_empty(pin, d);
        return true;
    }
    let Some(id) = source.as_object() else {
        return false;
    };
    let Some((word0, word1, word3)) = vm.heap.array_header_words(id) else {
        return false;
    };
    let kind = ObjectKind::from_u8(((word3 >> 16) & 0xFF) as u8);
    let elements = ElementsId::from_raw(word1 as u32);
    let shape = ShapeId(word0 as u32);
    let proto = ObjectId::from_raw((word0 >> 32) as u32);
    if vm.global_object == Some(id) {
        return false;
    }
    let plain_kind = matches!(
        kind,
        ObjectKind::Ordinary | ObjectKind::DomNode | ObjectKind::NativeFn
    ) || (kind == ObjectKind::Closure
        && ((word3 as u16) & crate::builtins::object::CLOSURE_META_FLAG != 0
            || shape == ShapeId::EMPTY));
    if elements.is_none() && plain_kind && shape.is_dynamic() {
        let epoch = vm.heap.shapes.global_proto_epoch_u32();
        let Some((list, elems_id, first)) = vm.name_lists.find_for_in(shape, proto, epoch) else {
            return false;
        };
        let mut cur = proto;
        while let Some(p) = cur {
            let Some((word0, word1, _)) = vm.heap.array_header_words(p) else {
                return false;
            };
            if (word1 as u32) != 0 {
                return false;
            }
            cur = ObjectId::from_raw((word0 >> 32) as u32);
        }
        if first == 0 {
            write_fast_empty(pin, d);
            return true;
        }
        write_fast_list(pin, d, source, u32::from(first), list, elems_id);
        return true;
    }
    if elements.is_none() && plain_kind && shape == ShapeId::EMPTY {
        if crate::vm::name_lists::proto_is_empty_for_in(vm, proto) {
            write_fast_empty(pin, d);
            return true;
        }
        return false;
    }
    start::for_in_start_other_fast(vm, pin, d, source)
}

#[inline(always)]
fn write_fast_cached(
    vm: &Vm,
    pin: Pin,
    d: usize,
    source: Value,
    first: u32,
    list: ObjectId,
    list_elems: ElementsId,
) {
    if vm.heap.elements.len(list_elems) <= first {
        write_fast_empty(pin, d);
    } else {
        write_fast_list(pin, d, source, first, list, list_elems);
    }
}

#[inline(always)]
fn write_fast_empty(pin: Pin, d: usize) {
    pin.set_reg(d, Value::NULL);
    pin.set_reg(d + 1, Value::UNDEFINED);
    pin.set_reg(d + 2, Value::UNDEFINED);
}

#[inline(always)]
fn write_fast_list(
    pin: Pin,
    d: usize,
    source: Value,
    first: u32,
    list: ObjectId,
    list_elems: ElementsId,
) {
    pin.set_reg(d, source);
    pin.set_reg(d + 1, Value::from_i32(first as i32));
    pin.set_reg(d + 2, Value::from_object(list));
    pin.set_reg(d + 3, Value::from_i32(list_elems.raw() as i32));
}

#[inline(always)]
fn for_in_next_fast(vm: &mut Vm, pin: Pin, val_reg: u8, iter_reg: u8, payload: u32) -> i32 {
    let slot = usize::from(iter_reg);
    let target_val = pin.reg(slot);
    if target_val.is_null() {
        return 2 + super::super::sign_extend_24(payload) as i32;
    }
    let Some(cursor_i32) = pin.reg(slot + 1).as_i32() else {
        return 0;
    };
    if cursor_i32 < 0 {
        return 0;
    }
    let cursor = cursor_i32 as usize;
    let Some(target_id) = target_val.as_object() else {
        return 0;
    };
    let Some(elems_raw) = pin.reg(slot + 3).as_i32() else {
        return 0;
    };
    let Some(elements_id) = ElementsId::from_raw(elems_raw as u32) else {
        return 0;
    };
    let Some(ElementsKind::PackedValues(items)) = vm.heap.elements.get(elements_id) else {
        return 0;
    };
    let Some(listed) = items.first().and_then(|v| v.as_i32()) else {
        return 0;
    };
    let shape = vm.heap.shape_of(target_id);
    if listed != shape.0 as i32 {
        if listed == NO_SHAPE_I32 {
            return 0;
        }
        return for_in_next_other(vm, pin, val_reg, iter_reg, payload)
            .map_or(0, core::num::NonZeroI32::get);
    }
    let next = cursor + 2;
    let Some(&[key, offset]) = items.get(cursor..next) else {
        if cursor >= items.len() {
            write_fast_empty(pin, slot);
            return 2 + super::super::sign_extend_24(payload) as i32;
        }
        return 0;
    };
    let Some(key_id) = key.as_string() else {
        return 0;
    };
    if next >= items.len() {
        write_fast_empty(pin, slot);
    } else {
        pin.set_reg(slot + 1, Value::from_i32(next as i32));
    }
    if let Some(off) = offset.as_i32()
        && off >= 0
    {
        let gc = vm.heap.gc_count() as u32;
        vm.name_lists.set_hint(shape, key_id, off as u16, gc);
    }
    pin.set_reg(usize::from(val_reg), key);
    2
}

#[inline(never)]
fn for_in_next_other(
    vm: &mut Vm,
    pin: Pin,
    val_reg: u8,
    iter_reg: u8,
    payload: u32,
) -> Option<core::num::NonZeroI32> {
    let slot = usize::from(iter_reg);
    let target_val = pin.reg(slot);
    let done = core::num::NonZeroI32::new(2 + super::super::sign_extend_24(payload) as i32);
    if target_val.is_null() {
        return done;
    }
    let cursor = usize::try_from(pin.reg(slot + 1).as_i32()?).ok()?;
    let target_id = target_val.as_object()?;
    let elements_id = ElementsId::from_raw(pin.reg(slot + 3).as_i32()? as u32)?;
    let listed = vm.heap.elements.get_elem(elements_id, 0)?.as_i32()?;
    let shape = vm.heap.shape_of(target_id);
    if listed == DICT_TAG_I32 {
        if shape != ShapeId::DICT {
            return None;
        }
        let ElementsKind::PackedValues(items) = vm.heap.elements.get(elements_id)? else {
            return None;
        };
        let saved_epoch = items.get(1)?.as_i32()? as u32;
        let (_, word1, _) = vm.heap.array_header_words(target_id)?;
        let aux = (word1 >> 32) as u32;
        if vm.heap.dicts.get_raw(aux)?.layout_epoch() != saved_epoch {
            return None;
        }
        if cursor >= items.len() {
            write_fast_empty(pin, slot);
            return done;
        }
        let &[key, pos_val] = items.get(cursor..cursor + 2)? else {
            return None;
        };
        let key_id = key.as_string()?;
        if cursor + 2 >= items.len() {
            write_fast_empty(pin, slot);
        } else {
            pin.set_reg(slot + 1, Value::from_i32((cursor + 2) as i32));
        }
        if let Some(pos) = pos_val.as_i32()
            && pos >= 0
        {
            let gc = vm.heap.gc_count() as u32;
            vm.name_lists
                .set_dict_hint(aux, saved_epoch, key_id, pos as u32, gc);
        }
        pin.set_reg(usize::from(val_reg), key);
        return core::num::NonZeroI32::new(2);
    }
    if listed == ELEM_TAG_I32 {
        let ElementsKind::PackedValues(items) = vm.heap.elements.get(elements_id)? else {
            return None;
        };
        if cursor >= items.len() {
            write_fast_empty(pin, slot);
            return done;
        }
        let &[key, idx_val] = items.get(cursor..cursor + 2)? else {
            return None;
        };
        let key_id = key.as_string()?;
        let idx = u32::try_from(idx_val.as_i32()?).ok()?;
        let target_elems = vm.heap.elements_of(target_id)?;
        if !vm
            .heap
            .elements
            .get_elem(target_elems, idx)
            .is_some_and(|v| !v.is_empty())
        {
            return None;
        }
        if cursor + 2 >= items.len() {
            write_fast_empty(pin, slot);
        } else {
            pin.set_reg(slot + 1, Value::from_i32((cursor + 2) as i32));
        }
        let gc = vm.heap.gc_count() as u32;
        vm.name_lists.set_index_hint(key_id, idx, gc);
        pin.set_reg(usize::from(val_reg), key);
        return core::num::NonZeroI32::new(2);
    }
    if listed == PROTO_TAG_I32 {
        let ElementsKind::PackedValues(items) = vm.heap.elements.get(elements_id)? else {
            return None;
        };
        let (word0, _, _) = vm.heap.array_header_words(target_id)?;
        let gepoch = vm.heap.shapes.global_proto_epoch();
        if items.get(1)?.as_i32()? != shape.0 as i32
            || (word0 >> 32) as i32 != items.get(2)?.as_i32()?
            || items.get(3)?.as_i32()? != gepoch as i32
            || items.get(4)?.as_i32()? != (gepoch >> 32) as i32
        {
            return None;
        }
        if cursor >= items.len() {
            write_fast_empty(pin, slot);
            return done;
        }
        let key = *items.get(cursor)?;
        if cursor + 1 >= items.len() {
            write_fast_empty(pin, slot);
        } else {
            pin.set_reg(slot + 1, Value::from_i32((cursor + 1) as i32));
        }
        pin.set_reg(usize::from(val_reg), key);
        return core::num::NonZeroI32::new(2);
    }
    if listed >= 0 {
        let len = vm.heap.elements.len(elements_id) as usize;
        if cursor >= len {
            write_fast_empty(pin, slot);
            return done;
        }
        let (word0, word1, word3) = vm.heap.array_header_words(target_id)?;
        let ordinary = ((word3 >> 16) & 0xFF) == ObjectKind::Ordinary as u64;
        if !ordinary
            || (word1 as u32) != 0
            || shape == ShapeId::PROXY
            || vm.global_object == Some(target_id)
        {
            return None;
        }
        let proto = ObjectId::from_raw((word0 >> 32) as u32);
        if !proto.is_none_or(|p| crate::vm::name_lists::is_known_empty_for_in_proto(vm, p)) {
            return None;
        }
        let aux = (word1 >> 32) as u32;
        let mut c = cursor;
        while c < len {
            let key = vm.heap.elements.get_elem(elements_id, c as u32)?;
            let key_id = key.as_string()?;
            let atom = vm.heap.strings.key_atom(key_id)?;
            if shape.is_dynamic()
                && let Some(s) = super::super::ic::place(vm, shape, atom)
            {
                if c + 2 >= len {
                    write_fast_empty(pin, slot);
                } else {
                    pin.set_reg(slot + 1, Value::from_i32((c + 2) as i32));
                }
                if !s.flags.is_accessor() {
                    let gc = vm.heap.gc_count() as u32;
                    vm.name_lists.set_hint(shape, key_id, s.offset, gc);
                }
                pin.set_reg(usize::from(val_reg), key);
                return core::num::NonZeroI32::new(2);
            }
            if shape == ShapeId::DICT && vm.heap.dicts.get_raw(aux)?.contains_key(atom) {
                if c + 2 >= len {
                    write_fast_empty(pin, slot);
                } else {
                    pin.set_reg(slot + 1, Value::from_i32((c + 2) as i32));
                }
                pin.set_reg(usize::from(val_reg), key);
                return core::num::NonZeroI32::new(2);
            }
            if let Some(p) = proto {
                let ph = vm.heap.header(p);
                let pshape = ph.shape;
                let plain = ph.kind == ObjectKind::Ordinary
                    && ph.elements.is_none()
                    && ph.proto.is_none()
                    && pshape.is_dynamic();
                if !plain || super::super::ic::place(vm, pshape, atom).is_some() {
                    return None;
                }
            }
            c += 2;
        }
        write_fast_empty(pin, slot);
        return done;
    }
    None
}

pub(crate) fn for_in_next_register(
    vm: &mut Vm,
    host: Host<'_>,
    site: IterSite,
    pc: &mut u32,
) -> Result<(), JsError> {
    let slot = site.base + usize::from(site.iter_reg);
    let cursor = vm.regs.get(slot + 1).copied().unwrap_or(Value::UNDEFINED);
    let (value, done) = match cursor.as_i32() {
        Some(pos) => {
            let target = vm.regs.get(slot).copied().unwrap_or(Value::UNDEFINED);
            let list = vm.regs.get(slot + 2).copied().unwrap_or(Value::UNDEFINED);
            let (value, done, next) = for_in_next_parts(vm, host, target, pos, list)?;
            if !done && let Some(reg) = vm.regs.get_mut(slot + 1) {
                *reg = Value::from_i32(next);
            }
            (value, done)
        }
        None => (Value::UNDEFINED, true),
    };
    if done {
        clear_for_in_regs(vm, slot);
        *pc = (i64::from(site.instr_pc) + 2 + super::super::sign_extend_24(site.payload)) as u32;
    } else if let Some(reg) = vm.regs.get_mut(site.base + usize::from(site.val_reg)) {
        *reg = value;
    }
    Ok(())
}

fn clear_for_in_regs(vm: &mut Vm, slot: usize) {
    if let Some(reg) = vm.regs.get_mut(slot) {
        *reg = Value::NULL;
    }
    if let Some(reg) = vm.regs.get_mut(slot + 2) {
        *reg = Value::UNDEFINED;
    }
}

/// The body may have deleted a key that the loop has not reached yet. The specification says that
/// such a key must not be visited.
fn key_if_present(
    vm: &mut Vm,
    host: Host<'_>,
    target: Value,
    item: Value,
) -> Result<Option<Value>, JsError> {
    let id = target.as_object();
    let index = item.as_i32().map(|index| index as u32);
    let text = match index {
        Some(index) => vm.heap.strings.primitive_text(Value::from_u32(index)),
        None => item.as_string(),
    };
    let Some(text) = text else {
        return Ok(None);
    };
    let key = Some(Value::from_string(text));
    let element = id.zip(index);
    if element.is_some_and(|(id, index)| element_value(vm, id, index).is_some()) {
        return Ok(key);
    }
    let atom = ops::string_to_atom(vm, text);
    let present = match id.and_then(|id| plain_object::read(vm, id, atom)) {
        Some(found) => found.is_some(),
        None => vm.with_root(Value::from_string(text), |vm| {
            has_for_in_property(vm, &mut *host, target, atom)
        })?,
    };
    Ok(key.filter(|_| present))
}

/// Checks whether `atom` is visible to `for-in` on `target` or its prototypes.
/// Proxies answer through `[[GetOwnProperty]]` and `[[GetPrototypeOf]]`, never `has`.
#[inline(never)]
#[optimize(size)]
fn has_for_in_property(
    vm: &mut Vm,
    host: Host<'_>,
    target: Value,
    atom: Atom,
) -> Result<bool, JsError> {
    let Some(mut current) = target.as_object() else {
        return Ok(target.is_string() && atom == Atom::LENGTH);
    };
    let base = vm.enter_roots();
    let result = has_for_in_property_walk(vm, host, &mut current, atom);
    vm.exit_roots(base);
    result
}

#[optimize(size)]
fn has_for_in_property_walk(
    vm: &mut Vm,
    host: Host<'_>,
    current: &mut ObjectId,
    atom: Atom,
) -> Result<bool, JsError> {
    for _ in 0..256 {
        vm.charge_work(1)?;
        let id = *current;
        vm.root_temp(Value::from_object(id));
        let header = vm.heap.header(id);
        if header.kind == ObjectKind::Host {
            let key = property::atom_key_value(vm, atom);
            vm.root_temp(key);
            return host.host_has_prop(vm, header.host_handle(), key);
        }
        if property_cold::is_proxy_object(header) {
            if let Some(desc) =
                crate::builtins::proxy::proxy_get_own_property_descriptor(vm, host, id, atom)?
            {
                return Ok(desc.enumerable == Some(true));
            }
            let Some(proto) = crate::builtins::proxy::proxy_get_prototype_of(vm, host, id)? else {
                return Ok(false);
            };
            *current = proto;
            continue;
        }
        if property_cold::own_descriptor_atom(vm, host, id, atom)?.is_some() {
            return Ok(true);
        }
        let Some(proto) = vm.heap.header(id).proto else {
            return Ok(false);
        };
        *current = proto;
    }
    Ok(false)
}

#[cfg(test)]
mod proxy_tests;
