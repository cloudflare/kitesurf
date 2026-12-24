// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Integrity levels: preventExtensions, seal, freeze, and the checks for them.

use crate::atom::Atom;
use crate::builtins::{FALSE, R, TRUE, arg, err, with_roots};
use crate::error::ErrorKind;
use crate::heap::{FLAG_EXTENSIBLE, FLAG_FROZEN, FLAG_SEALED, ObjectKind};
use crate::host::PropDesc;
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, Value};
use crate::vm::Vm;

use super::imp::{
    CONF, Desc, Host, KeyKind, WRITE, b, bump_proto, complete, convert_dict, define_own,
    index_atom, is_proxy_header, key_atom, key_kind, own_key_list, own_lookup,
};
use super::proxy;

#[derive(Clone, Copy, PartialEq)]
enum Level {
    Prevent,
    Seal,
    Freeze,
}

impl Level {
    fn from_magic(magic: u16) -> Self {
        match magic {
            0 => Self::Prevent,
            1 => Self::Seal,
            _ => Self::Freeze,
        }
    }
    fn seals(self) -> bool {
        self != Self::Prevent
    }
    fn freezes(self) -> bool {
        self == Self::Freeze
    }
}
#[optimize(size)]
fn materialize_elements(vm: &mut Vm, id: ObjectId) {
    let h = vm.heap.header(id);
    if h.kind == ObjectKind::Array || h.elements.is_none() {
        return;
    }
    let _ = convert_dict(vm, id);
    let h = vm.heap.header(id);
    let Some(elements) = h.elements else {
        return;
    };
    let flags = crate::vm::property_cold::element_flags(h);
    for index in 0..vm.heap.elements.len(elements) {
        let Some(value) = vm.heap.elements.get_elem(elements, index) else {
            continue;
        };
        if value.is_empty() {
            continue;
        }
        let atom = vm.atoms.intern_u32(index);
        if let Some(mut dict) = vm.heap.dicts.get_raw_mut(h.aux) {
            dict.insert(atom, flags, value, Value::UNDEFINED);
        }
    }
    let mut next = vm.heap.header(id);
    next.elements = None;
    vm.heap.set_header(id, &next);
}
#[optimize(size)]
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
#[optimize(size)]
pub(crate) fn typed_array_prevent_extensions_blocked(vm: &Vm, id: ObjectId) -> bool {
    typed_array_integrity(vm, id).0
}
/// Moves mapped attributes into the dictionary before the seal/freeze flag sweep.
#[optimize(size)]
fn prepare_arguments_integrity(vm: &mut Vm, id: ObjectId, freeze: bool) {
    for index in crate::vm::arguments::mapped_indices(vm, id) {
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
}
#[optimize(size)]
pub(super) fn set_integrity(
    vm: &mut Vm,
    host: Host<'_>,
    _this: Value,
    args: &[Value],
    magic: u16,
) -> R<Value> {
    let level = Level::from_magic(magic);
    let (freeze, seal) = (level.freezes(), level.seals());
    let target = arg(args, 0);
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
        if let Some(d) = vm
            .heap
            .proxies
            .get_raw(vm.heap.header(id).payload as u32)
            .copied()
            && !d.revoked
            && let Some(t) = d.target.as_object()
        {
            materialize_elements(vm, t);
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
                let kind = key_kind(vm, host, key)?;
                let atom = key_atom(vm, kind);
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
                let prop = PropDesc::from(&desc);
                if !proxy::proxy_define_own_property(vm, host, id, atom, &prop)? {
                    return Err(err(ErrorKind::TypeError, "Cannot define property"));
                }
            }
            Ok(())
        })?;
        return Ok(target);
    }
    if freeze || seal {
        complete(vm, id);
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
            prepare_arguments_integrity(vm, id, freeze);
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
        // Keep the shape when possible: frozen-object readers are common and a dictionary is slower.
        let h = vm.heap.header(id);
        let in_shape = matches!(
            h.kind,
            ObjectKind::Ordinary | ObjectKind::Closure | ObjectKind::NativeFn
        ) && h.elements.is_none()
            && vm.global_object != Some(id);
        if !in_shape || !crate::vm::property::change_attributes(vm, id, restrict) {
            convert_dict(vm, id)?;
            materialize_elements(vm, id);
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
#[optimize(size)]
pub(super) fn integrity_query(
    vm: &mut Vm,
    host: Host<'_>,
    _this: Value,
    args: &[Value],
    magic: u16,
) -> R<Value> {
    let target = arg(args, 0);
    if magic == 0 {
        let Some(id) = target.as_object() else {
            return Ok(FALSE);
        };
        return Ok(b(crate::builtins::reflect::object_is_extensible(
            vm,
            host,
            Value::from_object(id),
        )?));
    }
    let frozen = Level::from_magic(magic).freezes();
    let Some(id) = target.as_object() else {
        return Ok(TRUE);
    };
    let h = vm.heap.header(id);
    if is_proxy_header(h) {
        return with_roots(vm, |vm| {
            if proxy::proxy_is_extensible(vm, host, id)? {
                return Ok(b(false));
            }
            let keys = proxy::proxy_own_keys(vm, host, id)?;
            for &key in &keys {
                vm.root_temp(key);
            }
            for key in keys {
                let kind = key_kind(vm, host, key)?;
                let atom = key_atom(vm, kind);
                if let Some(desc) = proxy::proxy_get_own_property_descriptor(vm, host, id, atom)?
                    && (desc.configurable.unwrap_or(false)
                        || (frozen && !desc.is_accessor() && desc.writable.unwrap_or(false)))
                {
                    return Ok(b(false));
                }
            }
            Ok(b(true))
        });
    }
    if h.flags & FLAG_EXTENSIBLE != 0
        || (h.kind == ObjectKind::Host && host.host_is_extensible(vm, h.host_handle())?)
    {
        return Ok(b(false));
    }
    for key in own_key_list(vm, host, target)? {
        let Some(entry) = own_lookup(vm, host, target, key)? else {
            continue;
        };
        if entry.flags.contains(CONF)
            || (frozen && !entry.flags.is_accessor() && entry.flags.is_writable())
        {
            return Ok(b(false));
        }
    }
    Ok(b(true))
}
