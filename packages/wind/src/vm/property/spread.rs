// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::{
    FLAG_EXTENSIBLE, HostHooks, JsError, ObjectId, ObjectKind, PropertyFlags, ShapeId, Vm,
    add_property, define_data_property, read_own_slot,
};
use crate::atom::Atom;
use crate::value::Value;
use crate::vm::plain_object::own_properties;
use smallvec::SmallVec;

pub(super) fn excludes(vm: &Vm, set: Option<ObjectId>, atom: crate::atom::Atom) -> bool {
    set.is_some_and(|id| crate::builtins::object::own_entry(vm, id, atom).is_some())
}

pub(crate) fn copy_plain(vm: &mut Vm, dest: ObjectId, source: ObjectId) -> bool {
    copy_plain_fast(vm, dest, source)
}

#[inline(always)]
pub(crate) fn copy_plain_fast(vm: &mut Vm, dest: ObjectId, source: ObjectId) -> bool {
    if vm.global_object == Some(dest) || vm.global_object == Some(source) {
        return false;
    }
    let Some((src_w0, src_w1, src_w3)) = vm.heap.array_header_words(source) else {
        return false;
    };
    let Some((dst_w0, dst_w1, dst_w3)) = vm.heap.array_header_words(dest) else {
        return false;
    };
    let plain_word3 = u64::from(FLAG_EXTENSIBLE) | (u64::from(ObjectKind::Ordinary.as_u8()) << 16);
    let mask = u64::from(!crate::heap::FLAG_CLEAN) | (0xFF << 16);
    if (src_w3 & mask) != plain_word3
        || src_w1 as u32 != 0
        || (dst_w3 & mask) != plain_word3
        || dst_w1 != 0
        || dst_w0 as u32 != ShapeId::EMPTY.0
    {
        return false;
    }
    let src_shape = ShapeId(src_w0 as u32);
    if src_shape == ShapeId::EMPTY {
        return true;
    }
    let Some(count) = vm.heap.shapes.plain_spread_count(src_shape) else {
        return false;
    };
    let dst_cap = ((dst_w3 >> 24) & 0xFF) as u16;
    let src_cap = ((src_w3 >> 24) & 0xFF) as u16;
    if count <= dst_cap && count <= src_cap {
        if dst_w3 & u64::from(crate::heap::FLAG_CLEAN) != 0 {
            vm.heap.record_write(dest);
        }
        vm.heap
            .copy_inline_and_shape_admitted(dest, source, dst_w0, count, src_shape);
        return true;
    }
    copy_plain_overflow(vm, dest, source, count, src_shape, dst_cap)
}

#[inline(always)]
fn alloc_empty_ordinary_spread(
    vm: &mut Vm,
    class: crate::heap::SlabClass,
    proto: Option<ObjectId>,
) -> Value {
    #[cfg(not(feature = "gc_zeal"))]
    {
        Value::from_object(vm.heap.alloc_ordinary_empty_fast(class, proto))
    }
    #[cfg(feature = "gc_zeal")]
    {
        Value::from_object(vm.alloc_ordinary_empty(class, proto))
    }
}

#[inline(always)]
pub(crate) fn alloc_spread_plain_fast(
    vm: &mut Vm,
    class: crate::heap::SlabClass,
    source: Value,
) -> Value {
    let proto = vm.intrinsics.object_proto;
    let Some(src_id) = source.as_object() else {
        if source.is_string() {
            return Value::EMPTY;
        }
        return alloc_empty_ordinary_spread(vm, class, proto);
    };
    if vm.global_object == Some(src_id) {
        return Value::EMPTY;
    }
    let Some((src_w0, src_w1, src_w3)) = vm.heap.array_header_words(src_id) else {
        return Value::EMPTY;
    };
    let plain_word3 = u64::from(FLAG_EXTENSIBLE) | (u64::from(ObjectKind::Ordinary.as_u8()) << 16);
    let mask = u64::from(!crate::heap::FLAG_CLEAN) | (0xFF << 16);
    if (src_w3 & mask) != plain_word3 || src_w1 as u32 != 0 {
        return Value::EMPTY;
    }
    let src_shape = ShapeId(src_w0 as u32);
    if src_shape == ShapeId::EMPTY {
        return alloc_empty_ordinary_spread(vm, class, proto);
    }
    let Some(count) = vm.heap.shapes.plain_spread_count(src_shape) else {
        return Value::EMPTY;
    };
    let src_cap = ((src_w3 >> 24) & 0xFF) as u16;
    if count > src_cap || count > crate::heap::SlabClass::Class4.inline_slots().into() {
        return Value::EMPTY;
    }
    // A wider source fits a larger slab class, keeping the copy inline without an outside buffer.
    let class = if count <= u16::from(class.inline_slots()) {
        class
    } else {
        crate::heap::SlabClass::for_prop_count(count)
    };
    vm.with_zeal_collect(&[source], |vm| {
        vm.heap
            .alloc_cloned_inline_fast(class, proto, src_id, count, src_shape)
    })
}

#[cold]
#[inline(never)]
fn copy_plain_overflow(
    vm: &mut Vm,
    dest: ObjectId,
    source: ObjectId,
    count: u16,
    src_shape: ShapeId,
    dst_cap: u16,
) -> bool {
    let src = vm.heap.header(source);
    let inline = count.min(dst_cap);
    for offset in 0..inline {
        let value = read_own_slot(vm, source, src, offset);
        vm.heap.set_inline_value(dest, offset as u8, value);
    }
    if inline < count {
        let outside = usize::from(count - inline);
        if vm.heap.reserve_outside_exact(dest, outside).is_none() {
            return false;
        }
        for offset in inline..count {
            let value = read_own_slot(vm, source, src, offset);
            let index = u32::from(offset - inline);
            vm.heap.set_outside_value(dest, index, value);
        }
    }
    vm.heap.set_shape(dest, src_shape);
    true
}

/// Copies a plain object's default data properties into an empty plain object, minus excluded keys.
pub(super) fn copy_plain_excluding(
    vm: &mut Vm,
    dest: ObjectId,
    source: ObjectId,
    excluded: Option<ObjectId>,
) -> bool {
    if vm.global_object == Some(dest) || vm.global_object == Some(source) {
        return false;
    }
    let Some((src_w0, src_w1, src_w3)) = vm.heap.array_header_words(source) else {
        return false;
    };
    let Some((dst_w0, dst_w1, dst_w3)) = vm.heap.array_header_words(dest) else {
        return false;
    };
    let plain = u64::from(FLAG_EXTENSIBLE) | (u64::from(ObjectKind::Ordinary.as_u8()) << 16);
    let mask = u64::from(!crate::heap::FLAG_CLEAN) | (0xFF << 16);
    if (src_w3 & mask) != plain
        || src_w1 as u32 != 0
        || (dst_w3 & mask) != plain
        || dst_w1 != 0
        || dst_w0 as u32 != ShapeId::EMPTY.0
    {
        return false;
    }
    let src_shape = ShapeId(src_w0 as u32);
    if src_shape == ShapeId::EMPTY {
        return true;
    }
    let Some(props) = crate::vm::plain_object::plain_slots(vm, src_shape) else {
        return false;
    };
    let mut skip: SmallVec<[Atom; 8]> = SmallVec::new();
    if let Some(set) = excluded {
        let Some((set_w0, set_w1, set_w3)) = vm.heap.array_header_words(set) else {
            return false;
        };
        let set_shape = ShapeId(set_w0 as u32);
        if vm.global_object == Some(set)
            || (set_w3 & mask) != plain
            || set_w1 as u32 != 0
            || (set_shape != ShapeId::EMPTY && !set_shape.is_dynamic())
        {
            return false;
        }
        let mut cursor = set_shape;
        while cursor.is_dynamic() {
            let Some(node) = vm.heap.shapes.shape(cursor) else {
                return false;
            };
            if node.last_slot().flags.is_accessor() || skip.len() == 8 {
                return false;
            }
            skip.push(node.last_atom());
            cursor = node.parent().unwrap_or(ShapeId::EMPTY);
        }
    }
    let kept = props
        .iter()
        .filter(|(atom, _)| !skip.contains(atom))
        .count();
    let cap = usize::from(((dst_w3 >> 24) & 0xFF) as u16);
    if kept > cap && vm.heap.reserve_outside_exact(dest, kept - cap).is_none() {
        return false;
    }
    let header = vm.heap.header(source);
    for &(atom, offset) in &props {
        if skip.contains(&atom) {
            continue;
        }
        let value = read_own_slot(vm, source, header, offset);
        if add_property(vm, dest, atom, PropertyFlags::DEFAULT, value).is_err() {
            return false;
        }
    }
    true
}

/// Copies a plain object to one that may have properties already. Without a getter nothing can
/// change the source in between, so one list of its properties is enough.
pub(super) fn copy_listed(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    dest: ObjectId,
    source: ObjectId,
    excluded: Option<ObjectId>,
) -> Result<bool, JsError> {
    let listed = own_properties(vm, source).filter(|properties| {
        properties
            .iter()
            .all(|property| !property.flags.is_accessor())
    });
    let Some(properties) = listed else {
        return Ok(false);
    };
    for property in properties {
        let copied = property.flags.contains(PropertyFlags::ENUMERABLE)
            && !excludes(vm, excluded, property.name);
        if copied {
            let flags = PropertyFlags::DEFAULT;
            define_data_property(vm, host, dest, property.name, property.value, flags)?;
        }
    }
    Ok(true)
}
