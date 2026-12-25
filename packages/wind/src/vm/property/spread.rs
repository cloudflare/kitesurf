// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::{
    FLAG_EXTENSIBLE, HostHooks, JsError, ObjectId, ObjectKind, PropertyFlags, ShapeId, Vm,
    define_data_property, read_own_slot,
};
use crate::value::Value;
use crate::vm::plain_object::own_properties;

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

#[cfg(not(feature = "gc_zeal"))]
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
        return Value::from_object(vm.heap.alloc_ordinary_empty_fast(class, proto));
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
        return Value::from_object(vm.heap.alloc_ordinary_empty_fast(class, proto));
    }
    let Some(count) = vm.heap.shapes.plain_spread_count(src_shape) else {
        return Value::EMPTY;
    };
    let dst_cap = u16::from(class.inline_slots());
    let src_cap = ((src_w3 >> 24) & 0xFF) as u16;
    if count <= dst_cap && count <= src_cap {
        return vm
            .heap
            .alloc_cloned_inline_fast(class, proto, src_id, count, src_shape);
    }
    Value::EMPTY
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
