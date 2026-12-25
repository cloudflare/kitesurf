// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Loops over the enumerable names of an object and its prototypes.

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

// A loop keeps its object, the position of the next item and a list in an object of its own that
// only its register refers to. However the loop is left, nothing has to release it.
const TARGET: u8 = 0;
const CURSOR: u8 = 1;
const LIST: u8 = 2;

// A list starts with a shape, and an object that still has it also has all the names. After that
// come the elements, as numbers, and then the names. Lists without elements can be shared.
const SHAPE: u32 = 0;
const FIRST_ITEM: u32 = 1;
/// Marks a list whose names all have to be looked up again. No object has this shape. A
/// dictionary can lose a name without changing its shape, and so can a prototype.
const NO_SHAPE: Value = Value::from_i32(-1);
const NO_OFFSET: Value = Value::from_i32(-1);

/// Starts a for-in enumerator over own and inherited enumerable keys.
pub(crate) fn for_in_start(
    vm: &mut Vm,
    host: Host<'_>,
    source: Value,
    _instr_pc: u32,
) -> Result<Value, JsError> {
    if let Some(state) = start_named(vm, source)? {
        return Ok(state);
    }
    let boxed = !source.is_object() && !source.is_nullish();
    let source = if boxed {
        crate::builtins::number::box_primitive(vm, host, source)?
    } else {
        source
    };
    let base = vm.enter_roots();
    vm.root_temp(source);
    let state = every_key(vm, host, source).map(|mut items| {
        items.insert(SHAPE as usize, NO_SHAPE);
        let list = new_array(vm, ElementsKind::PackedValues(items));
        new_state(vm, source, list)
    });
    vm.exit_roots(base);
    state
}

fn new_state(vm: &mut Vm, target: Value, list: Value) -> Value {
    let header = ObjHeader::new(ObjectKind::Ordinary);
    let first = Value::from_i32(FIRST_ITEM as i32);
    let elems = list
        .as_object()
        .and_then(|id| vm.heap.elements_of(id))
        .map_or(Value::UNDEFINED, |e| Value::from_i32(e.raw() as i32));
    #[cfg(feature = "gc_zeal")]
    let state = {
        let base = vm.enter_roots();
        vm.root_temp(target);
        vm.root_temp(list);
        let id = vm
            .heap
            .alloc_class2_inline4(header, target, first, list, elems);
        vm.exit_roots(base);
        id
    };
    #[cfg(not(feature = "gc_zeal"))]
    let state = vm
        .heap
        .alloc_class2_inline4(header, target, first, list, elems);
    Value::from_object(state)
}

/// Lists the keys of any object. Proxies and the embedder answer for their own objects, which can
/// run code of the page, so every key is asked about in turn.
#[optimize(size)]
fn every_key(vm: &mut Vm, host: Host<'_>, source: Value) -> Result<Vec<Value>, JsError> {
    let mut keys = Vec::new();
    let mut seen = rustc_hash::FxHashSet::<Atom>::default();
    let mut current = source;
    for _ in 0..256 {
        let Some(id) = current.as_object() else {
            break;
        };
        let header = vm.heap.header(id);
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
            let desc = property_cold::get_own_property_desc(vm, host, current, key)?;
            if desc.is_some_and(|desc| desc.enumerable == Some(true)) {
                keys.push(key);
            }
        }
        let proto = {
            let header = vm.heap.header(id);
            if header.kind == ObjectKind::Proxy || header.shape == ShapeId::PROXY {
                crate::builtins::proxy::proxy_get_prototype_of(vm, host, id)?
            } else if header.kind == ObjectKind::Host {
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
fn start_named(vm: &mut Vm, source: Value) -> Result<Option<Value>, JsError> {
    let Some(id) = source.as_object() else {
        return Ok(None);
    };
    let header = vm.heap.header(id);
    if !stores_names(vm, id, header) || !inherits_no_elements(vm, header.proto) {
        return Ok(None);
    }
    let count = stored_elements(vm, header.elements);
    vm.charge_work(count * ELEMENT_ACCESS_WORK)?;
    let base = vm.enter_roots();
    vm.root_temp(source);
    crate::vm::name_lists::proto_is_empty_for_in(vm, header.proto);
    let list = names_of(vm, id, header).and_then(|names| {
        vm.root_temp(names);
        match header.elements.filter(|_| count > 0) {
            Some(elements) => with_elements(vm, elements, names),
            None => Some(names),
        }
    });
    let state = list.map(|list| new_state(vm, source, list));
    vm.exit_roots(base);
    Ok(state)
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
    let epoch = vm.heap.shapes.global_proto_epoch() as u32;
    if let Some(list) = vm.name_lists.find(shape, proto, epoch) {
        return Some(Value::from_object(list));
    }
    #[cfg(test)]
    crate::counters::count(crate::counters::Event::NameList);
    let (names, all_own) = collect_names(vm, id)?;
    let fast = all_own && shape.is_dynamic();
    let stride = if fast { 2 } else { 1 };
    let mut items = Vec::with_capacity(names.len() * stride + FIRST_ITEM as usize);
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
    let list = new_array(vm, ElementsKind::PackedValues(items));
    if shape != ShapeId::DICT {
        if let Some(proto) = proto {
            watch(vm, proto, None);
        }
        // The allocation can have started a new epoch, and only a page changes prototypes.
        // So what was collected is still true in the current one.
        let epoch = vm.heap.shapes.global_proto_epoch() as u32;
        vm.name_lists.insert(shape, proto, epoch, list.as_object()?);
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
    indices.sort_unstable();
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
        indices.sort_unstable();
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
    let keeps_names = shape.is_some() && shape == listed.and_then(Value::as_i32);
    let has_offsets = listed != Some(NO_SHAPE);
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

/// Stays out of the function that runs most other instructions, among them all loops over
/// iterators. Those would have to set up the registers of this one, too.
#[inline(never)]
pub(super) fn for_in_next(
    vm: &mut Vm,
    host: Host<'_>,
    state: ObjectId,
) -> Result<(Value, bool), JsError> {
    let read = |slot| vm.heap.inline_value(state, slot);
    let (target, cursor, list) = (read(TARGET), read(CURSOR), read(LIST));
    let Some(cursor) = cursor.as_i32() else {
        return Err(internal_error("invalid for-in state"));
    };
    let (key, done, next) = for_in_next_parts(vm, host, target, cursor, list)?;
    if !done {
        vm.heap
            .set_inline_primitive(state, CURSOR, Value::from_i32(next));
    }
    Ok((key, done))
}

/// Starts a cached plain-object `for-in` loop without `exec_ext`. Returns `false` on a
/// cache miss, elements, globals, or exotic objects so `for_in_start` takes over.
pub(crate) fn for_in_start_fast(vm: &mut Vm, pin: Pin, dst: u8, src: u8) -> bool {
    let source = pin.reg(usize::from(src));
    let d = usize::from(dst);
    if source.is_nullish() {
        pin.set_reg(d, Value::NULL);
        pin.set_reg(d + 1, Value::UNDEFINED);
        pin.set_reg(d + 2, Value::UNDEFINED);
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
    let plain_kind = matches!(kind, ObjectKind::Ordinary | ObjectKind::NativeFn)
        || (kind == ObjectKind::Closure
            && ((word3 as u16) & crate::builtins::object::CLOSURE_META_FLAG != 0
                || shape == ShapeId::EMPTY));
    if !plain_kind || elements.is_some() || vm.global_object == Some(id) {
        return false;
    }
    if shape == ShapeId::EMPTY {
        if crate::vm::name_lists::proto_is_empty_for_in(vm, proto) {
            pin.set_reg(d, Value::NULL);
            pin.set_reg(d + 1, Value::UNDEFINED);
            pin.set_reg(d + 2, Value::UNDEFINED);
            return true;
        }
        return false;
    }
    if !shape.is_dynamic() {
        return false;
    }
    let epoch = vm.heap.shapes.global_proto_epoch() as u32;
    let Some((list, proto_empty)) = vm.name_lists.find_for_in(shape, proto, epoch) else {
        return false;
    };
    let clear = (proto_empty && proto.is_none_or(|p| vm.heap.elements_of(p).is_none()))
        || crate::vm::name_lists::proto_is_empty_for_in(vm, proto)
        || inherits_no_elements(vm, proto);
    if !clear {
        return false;
    }
    let Some(elems_id) = vm.heap.elements_of(list) else {
        return false;
    };
    if vm.heap.elements.len(elems_id) <= FIRST_ITEM {
        pin.set_reg(d, Value::NULL);
        pin.set_reg(d + 1, Value::UNDEFINED);
        pin.set_reg(d + 2, Value::UNDEFINED);
        return true;
    }
    pin.set_reg(d, source);
    pin.set_reg(d + 1, Value::from_i32(FIRST_ITEM as i32));
    pin.set_reg(d + 2, Value::from_object(list));
    pin.set_reg(d + 3, Value::from_i32(elems_id.raw() as i32));
    true
}

/// Steps an unchanged dynamic-shape `for-in` loop in `loop_ops::run`, returning the word
/// offset from `ipc` (2 to continue, `2 + delta` on exit) or `None` to fall back.
pub(crate) fn for_in_next_fast(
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
    let ElementsKind::PackedValues(items) = vm.heap.elements.get(elements_id)? else {
        return None;
    };
    let listed = items.first()?.as_i32()?;
    let shape = vm.heap.shape_of(target_id);
    if listed != shape.0 as i32 {
        return None;
    }
    let Some(&[key, offset]) = items.get(cursor..cursor + 2) else {
        if cursor >= items.len() {
            pin.set_reg(slot, Value::NULL);
            pin.set_reg(slot + 2, Value::UNDEFINED);
            return done;
        }
        return None;
    };
    let key_id = key.as_string()?;
    pin.set_reg(slot + 1, Value::from_i32((cursor + 2) as i32));
    if let Some(off) = offset.as_i32()
        && off >= 0
    {
        let gc = vm.heap.gc_count() as u32;
        vm.name_lists.set_hint(shape, key_id, off as u16, gc);
    }
    pin.set_reg(usize::from(val_reg), key);
    core::num::NonZeroI32::new(2)
}

pub(crate) fn for_in_next_register(
    vm: &mut Vm,
    host: Host<'_>,
    site: IterSite,
    pc: &mut u32,
) -> Result<(), JsError> {
    let slot = site.base + usize::from(site.iter_reg);
    let cursor = vm.regs.get(slot + 1).copied().unwrap_or(Value::UNDEFINED);
    let (value, done) = if let Some(pos) = cursor.as_i32() {
        let target = vm.regs.get(slot).copied().unwrap_or(Value::UNDEFINED);
        let list = vm.regs.get(slot + 2).copied().unwrap_or(Value::UNDEFINED);
        let (value, done, next) = for_in_next_parts(vm, host, target, pos, list)?;
        if done {
            clear_for_in_regs(vm, slot);
        } else if let Some(reg) = vm.regs.get_mut(slot + 1) {
            *reg = Value::from_i32(next);
        }
        (value, done)
    } else {
        let token = vm.regs.get(slot).copied().unwrap_or(Value::UNDEFINED);
        let (value, done) = iter_next(vm, host, token)?;
        if done {
            clear_for_in_regs(vm, slot);
        }
        (value, done)
    };
    if done {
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
            property_cold::has_property_full(vm, &mut *host, target, atom)
        })?,
    };
    Ok(key.filter(|_| present))
}
