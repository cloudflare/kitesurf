use smallvec::SmallVec;

use crate::builtins::collections::plain_array_values;
use crate::builtins::{Host, R, arg, fresh_object, make_array, make_array_owned, with_roots};
use crate::vm::property::{add_property, read_own_slot, write_own_slot};
use crate::vm::{Vm, array_from_values, atom_key_value, new_array, plain_object};
use super::imp::{
    KeyKind, key_kind, key_value, keys_of, nn, own_get, own_key_list, own_lookup, own_set,
};
    key_strings: &mut Vec<StringId>,
    crate::heap::set_key_string(key_strings, atom, id);
    key_strings: &mut Vec<StringId>,
    if let Some(cached) = crate::heap::key_string(key_strings, atom) {
        return None;
    };
    if slice.len() != len {
        return None;
    keys[..len].copy_from_slice(slice);
pub(super) fn from_entries_fast(vm: &mut Vm, host: Host<'_>, iterable: Value) -> R<Option<Value>> {
    let Some(id) = iterable.as_object() else {
        return Ok(None);
    };
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Array {
        return Ok(None);
    }
    let Some(elements) = header.elements else {
        return Ok(None);
    };
    if vm.heap.elements.len(elements) > 8 {
        return Ok(None);
    }
    let Some(values) = plain_array_values(vm, iterable) else {
        return Ok(None);
    };
    with_roots(vm, |vm| {
        vm.root_temp(iterable);
        let mut pairs: SmallVec<[(Atom, Value); 8]> = SmallVec::with_capacity(values.len());
        for &entry in &values {
            let Some(entry_id) = entry.as_object() else {
                return Ok(None);
            };
            let pair = vm.heap.header(entry_id);
            if pair.kind != ObjectKind::Array || pair.shape != ShapeId::DENSE_ARRAY {
                return Ok(None);
            }
            let Some(pe) = pair.elements else {
                return Ok(None);
            };
            let (Some(key), Some(value)) = (
                vm.heap.elements.get_elem(pe, 0),
                vm.heap.elements.get_elem(pe, 1),
            ) else {
                return Ok(None);
            };
            if key.is_empty() || value.is_empty() {
                return Ok(None);
            }
            let primitive = key.as_string().is_some()
                || key.as_symbol().is_some()
                || key.is_i32()
                || key.is_f64();
            if !primitive {
                return Ok(None);
            }
            let KeyKind::Atom(atom) = key_kind(vm, &mut *host, key)? else {
                return Ok(None);
            };
            vm.root_atom(atom);
            pairs.push((atom, value));
        }
        let result_id = fresh_object(
            vm,
            ObjectKind::Ordinary,
            SlabClass::Class3,
            ShapeId::EMPTY,
            vm.intrinsics.object_proto,
        );
        let result = Value::from_object(result_id);
        vm.root_temp(result);
        let inline = usize::from(SlabClass::Class3.inline_slots());
        if pairs.len() > inline
            && vm
                .heap
                .reserve_outside_exact(result_id, pairs.len() - inline)
                .is_none()
        {
            return Ok(None);
        }
        let mut seen: SmallVec<[(Atom, u16); 8]> = SmallVec::new();
        for (atom, value) in pairs {
            if let Some(&(_, offset)) = seen.iter().find(|(name, _)| *name == atom) {
                write_own_slot(vm, result_id, offset, value)?;
                continue;
            }
            let offset = seen.len() as u16;
            add_property(vm, result_id, atom, PropertyFlags::DEFAULT, value)?;
            if vm.heap.header(result_id).shape == ShapeId::DICT {
                return Ok(None);
            }
            seen.push((atom, offset));
        }
        Ok(Some(result))
    })
}

/// Whether the property is still there and enumerable.
            continue;
        }
    }
    if mode == 2 {
    }
            let keys = own_key_list(vm, host, source)?;
            for &key in &keys {
                if let KeyKind::Atom(atom) = key {
                    vm.root_atom(atom);
                }
            }
            for key in keys {
/// Lists a plain source shape for assign_plain and reserves the outside slots it may need.
fn plain_assign_keys(
    vm: &mut Vm,
    id: ObjectId,
    from: ObjectId,
) -> Option<SmallVec<[(Atom, u16); 8]>> {
    if vm.global_object == Some(id) || vm.global_object == Some(from) {
        return None;
    }
    let (src, dst) = (vm.heap.header(from), vm.heap.header(id));
    let plain = src.kind == ObjectKind::Ordinary
        && src.elements.is_none()
        && dst.kind == ObjectKind::Ordinary
        && dst.elements.is_none()
        && dst.shape != ShapeId::DICT
        && dst.shape != ShapeId::PROXY
        && (dst.shape == ShapeId::EMPTY || dst.shape.is_dynamic());
    if !plain {
        return None;
    }
    let keys = plain_object::plain_slots(vm, src.shape)?;
    let inline = u16::from(dst.inline_cap);
    let used = if dst.shape == ShapeId::EMPTY {
        0
    } else {
        vm.heap
            .shapes
            .shape(dst.shape)
            .map_or(0, |s| s.prop_count())
    };
    let needed = usize::from(used.saturating_sub(inline))
        + keys
            .len()
            .saturating_sub(usize::from(inline.saturating_sub(used)));
    if needed > vm.heap.outside_room(id) {
        let _ = vm.heap.reserve_outside_exact(id, needed);
    }
    Some(keys)
}

    if let Some(keys) = plain_assign_keys(vm, id, from) {
        let mut called = false;
        for (index, &(atom, offset)) in keys.iter().enumerate() {
            if called {
                assign_key(vm, host, target, source, KeyKind::Atom(atom))?;
                continue;
            }
            let value = read_own_slot(vm, from, vm.heap.header(from), offset);
            if plain_object::assign(vm, id, atom, value) {
                continue;
            }
            for &(rest, _) in keys.iter().skip(index) {
                vm.root_atom(rest);
            }
            called = true;
            assign_key(vm, host, target, source, KeyKind::Atom(atom))?;
        }
        return Ok(true);
    }
    for index in 0..properties.len() {
        let property = properties[index];
        if !called {
            let calls = property.flags.is_accessor()
                || !plain_object::assign(vm, id, property.name, property.value);
            if calls {
                for rest in properties.iter().skip(index) {
                    vm.root_atom(rest.name);
                }
            }
            called = calls;
        }
