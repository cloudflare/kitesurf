// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Integrity levels: preventExtensions, seal, freeze, and the checks for them.

use alloc::vec::Vec;

use crate::atom::Atom;
use crate::builtins::{R, arg, err, with_roots};
use crate::error::ErrorKind;
use crate::heap::{ElementsKind, FLAG_EXTENSIBLE, FLAG_FROZEN, FLAG_SEALED, ObjectKind};
use crate::host::PropDesc;
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, Value};
use crate::vm::Vm;

use super::imp::{
    CONF, Desc, Host, KeyKind, WRITE, b, bump_proto, complete, convert_dict, define_own,
    index_atom, is_proxy_header, key_kind, own_key_list, own_lookup,
};
use super::proxy;

fn materialize_elements(vm: &mut Vm, id: ObjectId) -> R<()> {
    let h = vm.heap.header(id);
    if h.kind == ObjectKind::Array || h.elements.is_none() {
        return Ok(());
    }
    convert_dict(vm, id)?;
    let h = vm.heap.header(id);
    let Some(elements) = h.elements else {
        return Ok(());
    };
    let flags = crate::vm::property_cold::element_flags(h);
    let aux = h.aux;
    match vm.heap.elements.get(elements) {
        Some(ElementsKind::Sparse(map)) => {
            let mut entries: Vec<(u32, Value)> = map
                .iter()
                .filter(|(_, value)| !value.is_empty())
                .map(|(&index, &value)| (index, value))
                .collect();
            entries.sort_unstable_by_key(|&(index, _)| index);
            for (index, value) in entries {
                let atom = vm.atoms.intern_u32(index);
                if let Some(mut dict) = vm.heap.dicts.get_raw_mut(aux) {
                    dict.insert(atom, flags, value, Value::UNDEFINED);
                }
            }
        }
        Some(kind) => {
            let len = kind.len();
            for index in 0..len {
                let Some(value) = vm.heap.elements.get_elem(elements, index) else {
                    continue;
                };
                if value.is_empty() {
                    continue;
                }
                let atom = vm.atoms.intern_u32(index);
                if let Some(mut dict) = vm.heap.dicts.get_raw_mut(aux) {
                    dict.insert(atom, flags, value, Value::UNDEFINED);
                }
            }
        }
        None => {}
    }
    let mut next = vm.heap.header(id);
    next.elements = None;
    vm.heap.set_header(id, &next);
    Ok(())
}
fn typed_array_integrity(vm: &Vm, id: ObjectId) -> (bool, bool) {
    let h = vm.heap.header(id);
    let Some(view) = vm.heap.typed_arrays.get_raw(h.payload as u32).copied() else {
        return (false, false);
    };
    if view.kind == crate::realm::TYPED_DATA_VIEW {
        return (false, false);
    }
    let Some(buffer) = view.buffer else {
        return (false, false);
    };
    let bh = vm.heap.header(buffer);
    if bh.kind != ObjectKind::ArrayBuffer {
        return (false, false);
    }
    // Flag bits mirror builtins/typed_array/view.rs (AB_RESIZABLE/AB_GROWABLE/VIEW_TRACKING).
    let blocked =
        bh.flags & (1 << 8) != 0 || (bh.flags & (1 << 10) != 0 && h.flags & (1 << 11) != 0);
    let live = !vm
        .heap
        .array_buffers
        .get_raw(bh.payload as u32)
        .is_some_and(|d| d.is_detached());
    (blocked, view.length > 0 && live)
}
pub(crate) fn typed_array_prevent_extensions_blocked(vm: &Vm, id: ObjectId) -> bool {
    typed_array_integrity(vm, id).0
}
/// Moves mapped attributes into the dictionary before the seal/freeze flag sweep.
fn prepare_arguments_integrity(vm: &mut Vm, id: ObjectId, freeze: bool) -> R<()> {
    let indices = crate::vm::arguments::mapped_indices(vm, id);
    for index in indices {
        let Some((flags, value)) = crate::vm::arguments::mapped_props(vm, id, index) else {
            continue;
        };
        if freeze {
            crate::vm::arguments::clear_mapping(vm, id, index);
        }
        let atom = index_atom(vm, index);
        if let Some(mut dict) = vm.heap.dicts.get_raw_mut(vm.heap.header(id).aux) {
            dict.insert(atom, flags, value, Value::UNDEFINED);
        }
    }
    Ok(())
}
/// Restricts all properties of an object that has only named ones, and keeps its shape. Code
/// that reads a frozen object often is common, and a dictionary would make it slower.
fn restrict_in_shape(
    vm: &mut Vm,
    id: ObjectId,
    restrict: impl Fn(Atom, PropertyFlags) -> PropertyFlags,
) -> bool {
    let h = vm.heap.header(id);
    matches!(
        h.kind,
        ObjectKind::Ordinary | ObjectKind::Closure | ObjectKind::NativeFn
    ) && h.elements.is_none()
        && vm.global_object != Some(id)
        && crate::vm::property::change_attributes(vm, id, restrict)
}
fn freeze_in_shape(vm: &mut Vm, id: ObjectId) -> bool {
    let mut h = vm.heap.header(id);
    if !matches!(
        h.kind,
        ObjectKind::Ordinary | ObjectKind::Closure | ObjectKind::NativeFn
    ) || h.elements.is_some()
        || vm.global_object == Some(id)
    {
        return false;
    }
    let Some(shape) = vm.heap.shapes.frozen_shape(h.shape) else {
        return false;
    };
    if shape == crate::value::ShapeId::DICT {
        return false;
    }
    h.shape = shape;
    vm.heap.set_header(id, &h);
    true
}
fn set_integrity(vm: &mut Vm, host: Host<'_>, target: Value, freeze: bool, seal: bool) -> R<Value> {
    let Some(id) = target.as_object() else {
        return Ok(target);
    };
    if vm.heap.header(id).kind == ObjectKind::TypedArray {
        let (blocked, indices) = typed_array_integrity(vm, id);
        if blocked {
            return Err(err(
                ErrorKind::TypeError,
                "Cannot set integrity level on TypedArray",
            ));
        }
        let mut h = vm.heap.header(id);
        h.flags &= !FLAG_EXTENSIBLE;
        vm.heap.set_header(id, &h);
        if (freeze || seal) && indices {
            return Err(err(
                ErrorKind::TypeError,
                "Cannot set integrity level on TypedArray",
            ));
        }
    }
    if is_proxy_header(vm.heap.header(id)) {
        if let Some(raw) = proxy::proxy_data_id(vm.heap.header(id))
            && let Some(d) = vm.heap.proxies.get_raw(raw).copied()
            && !d.revoked
            && let Some(t) = d.target.as_object()
        {
            materialize_elements(vm, t)?;
        }
        if !proxy::proxy_prevent_extensions(vm, host, id)? {
            return Err(err(ErrorKind::TypeError, "Cannot prevent extensions"));
        }
        if !freeze && !seal {
            return Ok(target);
        }
        let keys = proxy::proxy_own_keys(vm, host, id)?;
        with_roots(vm, |vm| {
            for &key in &keys {
                vm.root_temp(key);
            }
            for key in keys {
                let atom = match key_kind(vm, host, key)? {
                    KeyKind::Index(i) => index_atom(vm, i),
                    KeyKind::Atom(a) => a,
                };
                let mut desc = Desc {
                    configurable: Some(false),
                    ..Desc::default()
                };
                if freeze {
                    let Some(current) =
                        proxy::proxy_get_own_property_descriptor(vm, host, id, atom)?
                    else {
                        continue;
                    };
                    if !current.is_accessor() {
                        desc.writable = Some(false);
                    }
                }
                let prop = PropDesc {
                    value: desc.value,
                    get: desc.get,
                    set: desc.set,
                    writable: desc.writable,
                    enumerable: desc.enumerable,
                    configurable: desc.configurable,
                };
                if !proxy::proxy_define_own_property(vm, host, id, atom, &prop)? {
                    return Err(err(ErrorKind::TypeError, "Cannot define property"));
                }
            }
            Ok(())
        })?;
        return Ok(target);
    }
    if freeze || seal {
        complete(vm, id)?;
        let synthetic: &[&str] = match vm.heap.header(id).kind {
            ObjectKind::RegExp => &["lastIndex"],
            _ => &[],
        };
        for name in synthetic {
            let atom = vm.atoms.intern(name);
            let _ = define_own(
                vm,
                host,
                id,
                KeyKind::Atom(atom),
                &Desc {
                    configurable: Some(false),
                    writable: freeze.then_some(false),
                    ..Desc::default()
                },
            )?;
        }
        if vm.heap.header(id).kind == ObjectKind::Arguments {
            prepare_arguments_integrity(vm, id, freeze)?;
        }
        let restrict = |atom: Atom, old: PropertyFlags| {
            if crate::vm::is_private_atom(atom) {
                return old;
            }
            let kept = if freeze && !old.is_accessor() {
                !(CONF.0 | WRITE.0)
            } else {
                !CONF.0
            };
            PropertyFlags(old.0 & kept)
        };
        let restricted = if freeze {
            freeze_in_shape(vm, id)
        } else {
            restrict_in_shape(vm, id, restrict)
        };
        if !restricted {
            materialize_elements(vm, id)?;
            convert_dict(vm, id)?;
            let raw = vm.heap.header(id).aux;
            if let Some(mut dict) = vm.heap.dicts.get_raw_mut(raw) {
                for entry in dict.iter_mut() {
                    entry.flags = restrict(entry.atom, entry.flags);
                }
            }
        }
    }
    let mut h = vm.heap.header(id);
    h.flags &= !FLAG_EXTENSIBLE;
    if seal || freeze {
        h.flags |= FLAG_SEALED;
    }
    if freeze {
        h.flags |= FLAG_FROZEN;
    }
    vm.heap.set_header(id, &h);
    if seal || freeze {
        bump_proto(vm, id);
    }
    Ok(target)
}
/// Fast path for `Object.freeze(x)` on primitives and plain shaped objects without elements.
/// Reuses `ShapeTable::frozen_shape` to skip closure/string completion and shape walks.
#[inline(never)]
pub(crate) fn freeze_shortcut(vm: &mut Vm, argc: usize, first: Value) -> Value {
    if argc == 0 {
        return Value::UNDEFINED;
    }
    let Some(id) = first.as_object() else {
        return first;
    };
    let mut h = vm.heap.header(id);
    if h.kind != ObjectKind::Ordinary
        || h.elements.is_some()
        || vm.global_object == Some(id)
        || (h.shape != crate::value::ShapeId::EMPTY && !h.shape.is_dynamic())
    {
        return Value::EMPTY;
    }
    if h.shape != crate::value::ShapeId::EMPTY {
        let Some(next) = vm.heap.shapes.frozen_shape(h.shape) else {
            return Value::EMPTY;
        };
        if next == crate::value::ShapeId::DICT {
            return Value::EMPTY;
        }
        h.shape = next;
    }
    let was_proto = h.flags & crate::heap::FLAG_IS_PROTO != 0;
    h.flags = (h.flags & !FLAG_EXTENSIBLE) | FLAG_SEALED | FLAG_FROZEN;
    vm.heap.set_header(id, &h);
    if was_proto {
        vm.heap.shapes.bump_proto_for_object(id);
    }
    first
}

pub(super) fn object_prevent_extensions(
    vm: &mut Vm,
    host: Host<'_>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    set_integrity(vm, host, arg(args, 0), false, false)
}
pub(super) fn object_seal(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
    set_integrity(vm, host, arg(args, 0), false, true)
}
pub(super) fn object_freeze(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
    set_integrity(vm, host, arg(args, 0), true, true)
}
fn integrity_check(vm: &mut Vm, host: Host<'_>, target: Value, frozen: bool) -> R<bool> {
    let Some(id) = target.as_object() else {
        return Ok(true);
    };
    let h = vm.heap.header(id);
    if is_proxy_header(h) {
        return with_roots(vm, |vm| {
            if proxy::proxy_is_extensible(vm, host, id)? {
                return Ok(false);
            }
            let keys = proxy::proxy_own_keys(vm, host, id)?;
            for &key in &keys {
                vm.root_temp(key);
            }
            for key in keys {
                let atom = match key_kind(vm, host, key)? {
                    KeyKind::Index(i) => index_atom(vm, i),
                    KeyKind::Atom(a) => a,
                };
                if let Some(desc) = proxy::proxy_get_own_property_descriptor(vm, host, id, atom)?
                    && (desc.configurable.unwrap_or(false)
                        || (frozen && !desc.is_accessor() && desc.writable.unwrap_or(false)))
                {
                    return Ok(false);
                }
            }
            Ok(true)
        });
    }
    if h.flags & FLAG_EXTENSIBLE != 0
        || (h.kind == ObjectKind::Host && host.host_is_extensible(vm, h.host_handle())?)
    {
        return Ok(false);
    }
    for key in own_key_list(vm, host, target)? {
        let Some(entry) = own_lookup(vm, host, target, key)? else {
            continue;
        };
        if entry.flags.contains(CONF)
            || (frozen && !entry.flags.is_accessor() && entry.flags.is_writable())
        {
            return Ok(false);
        }
    }
    Ok(true)
}
pub(super) fn object_is_sealed(
    vm: &mut Vm,
    host: Host<'_>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    Ok(b(integrity_check(vm, host, arg(args, 0), false)?))
}
pub(super) fn object_is_frozen(
    vm: &mut Vm,
    host: Host<'_>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    Ok(b(integrity_check(vm, host, arg(args, 0), true)?))
}
