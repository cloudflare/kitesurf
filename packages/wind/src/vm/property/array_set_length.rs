// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::boxed::Box;
use alloc::vec::Vec;

use crate::atom::Atom;
use crate::error::{ErrorKind, JsError};
use crate::heap::{
    ElementsKind, FLAG_FROZEN, FLAG_IS_PROTO, FLAG_SEALED, FLAG_SHARED_ELEMENTS, ObjHeader,
    ObjectKind, SparseElements,
};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::value::{ElementsId, ObjectId, ShapeId, Value};
use crate::vm::Vm;

use crate::builtins::{R, alloc_dense_values, charge_dense_growth, grow_dense_values};

use super::super::MAX_DENSE_ARRAY_LEN;
use super::{array_length, bump_proto_if_needed};

fn attach_hole_elements(vm: &mut Vm, id: ObjectId, length: u32) -> R<()> {
    if length == 0 {
        return Ok(());
    }
    let kind = if length > MAX_DENSE_ARRAY_LEN {
        ElementsKind::Sparse(Box::new(SparseElements::with_len(length)))
    } else {
        charge_dense_growth(vm, u64::from(length))?;
        let bytes = (length as usize).saturating_mul(core::mem::size_of::<Value>());
        if bytes >= 128 * 1024 {
            vm.heap.ensure_room_below(bytes);
        }
        ElementsKind::PackedValues(alloc_dense_values(length as usize)?)
    };
    let holes = vm.heap.alloc_elements(kind);
    let mut header = vm.heap.header(id);
    header.elements = Some(holes);
    vm.heap.set_header(id, &header);
    Ok(())
}

/// Shrinks a clean writable dense array to `new_len` without coercing or materializing inline
/// storage. Returns `false` when growth, frozen/sealed/shared/proto flags, or dict mode apply.
#[inline(always)]
pub(in crate::vm) fn shrink_dense_array_fast(vm: &mut Vm, id: ObjectId, new_len: u32) -> bool {
    const BLOCKED: u64 = (FLAG_FROZEN | FLAG_SEALED | FLAG_SHARED_ELEMENTS | FLAG_IS_PROTO) as u64;
    const KIND_MASK: u64 = 0xFF << 16;
    const EXPECTED: u64 = (ObjectKind::Array as u64) << 16;
    let Some((word0, word1, word3)) = vm.heap.array_header_words(id) else {
        return false;
    };
    if word0 as u32 != ShapeId::DENSE_ARRAY.0 || (word3 & (KIND_MASK | BLOCKED)) != EXPECTED {
        return false;
    }
    let Some(elements_id) = ElementsId::from_raw(word1 as u32) else {
        return new_len == 0;
    };
    let Some(mut kind) = vm.heap.elements.get_mut(elements_id) else {
        return false;
    };
    match &mut *kind {
        ElementsKind::PackedI32(data) if new_len as usize <= data.len() => {
            data.truncate(new_len as usize);
            true
        }
        ElementsKind::PackedF64(data) if new_len as usize <= data.len() => {
            data.truncate(new_len as usize);
            true
        }
        ElementsKind::PackedValues(data) if new_len as usize <= data.len() => {
            data.truncate(new_len as usize);
            true
        }
        ElementsKind::InlineI32 { len, .. } if new_len <= u32::from(*len) => {
            if new_len == 0 {
                *kind = ElementsKind::Empty;
            } else {
                *len = new_len as u8;
            }
            true
        }
        ElementsKind::InlineValue(_) if new_len <= 1 => {
            if new_len == 0 {
                *kind = ElementsKind::Empty;
            }
            true
        }
        ElementsKind::Empty => new_len == 0,
        _ => false,
    }
}

// Very long arrays can hold their length in the dictionary while index writes grow
// elements storage, so the larger value is always the current array length.
pub(crate) fn current_array_length_u32(vm: &Vm, id: ObjectId, header: ObjHeader) -> u32 {
    let stored = if header.shape == ShapeId::DICT {
        vm.heap
            .dicts
            .get_raw(header.aux)
            .and_then(|dict| dict.get(Atom::LENGTH))
            .and_then(|entry| entry.value.as_f64())
            .map_or(0, |value| value.max(0.0).min(f64::from(u32::MAX)) as u32)
    } else {
        0
    };
    array_length(vm, id).max(stored)
}

// Keep a dictionary array's stored `length` entry in sync when an index write extends
// elements storage, without shrinking an already larger dictionary length.
pub(crate) fn bump_dict_array_length(vm: &mut Vm, id: ObjectId, new_len: u32) {
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Array || header.shape != ShapeId::DICT {
        return;
    }
    let Some(mut dict) = vm.heap.dicts.get_raw_mut_same_bytes(header.aux) else {
        return;
    };
    let Some(entry) = dict.get_mut(Atom::LENGTH) else {
        return;
    };
    if entry.flags.is_accessor() || !entry.flags.is_writable() {
        return;
    }
    let current = entry
        .value
        .as_f64()
        .map_or(0, |value| value.max(0.0).min(f64::from(u32::MAX)) as u32);
    if new_len > current {
        entry.value = Value::from_number(f64::from(new_len));
    }
}

pub(super) fn set_array_length(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    raw: Value,
) -> Result<bool, JsError> {
    if let Some(new_len) = raw.as_i32()
        && new_len >= 0
        && shrink_dense_array_fast(vm, id, new_len as u32)
    {
        return Ok(true);
    }
    let header = vm.heap.header(id);
    if !super::super::reflect_api::is_array_length_writable(vm, header) {
        return Ok(false);
    }
    let first = super::super::ops::to_number(vm, host, raw)?;
    let new_len = crate::builtins::number_ops::to_uint32(first);
    let second = super::super::ops::to_number(vm, host, raw)?;
    if f64::from(new_len) != second {
        return Err(JsError::new(ErrorKind::RangeError, "invalid array length"));
    }
    let header = vm.heap.header(id);
    if !super::super::reflect_api::is_array_length_writable(vm, header) {
        return Ok(false);
    }
    let length_atom = Atom::LENGTH;
    let current_len = current_array_length_u32(vm, id, header);
    let mut final_len = new_len;
    let mut blocked = false;
    if new_len < current_len
        && let Some(stop) = array_shrink_stop(vm, header, current_len, new_len)
    {
        final_len = stop.saturating_add(1);
        blocked = true;
    }
    if header.shape == ShapeId::DICT {
        let aux = header.aux;
        if let Some(mut dict) = vm.heap.dicts.get_raw_mut(aux) {
            let flags = dict
                .get(length_atom)
                .map_or(PropertyFlags::WRITABLE, |e| e.flags);
            dict.insert(
                length_atom,
                flags,
                Value::from_number(f64::from(final_len)),
                Value::UNDEFINED,
            );
            if final_len <= current_len {
                let remove: Vec<Atom> = dict
                    .iter()
                    .filter(|e| {
                        vm.atoms
                            .resolve(e.atom)
                            .and_then(crate::builtins::object::parse_index_string)
                            .is_some_and(|i| i >= final_len)
                    })
                    .map(|e| e.atom)
                    .collect();
                for atom in remove {
                    dict.remove(atom);
                }
            }
        }
        bump_proto_if_needed(vm, id);
    }
    if final_len > MAX_DENSE_ARRAY_LEN
        && let Some(elements_id) = vm.heap.own_elements(id)
        && let Some(mut kind) = vm.heap.elements.get_mut(elements_id)
        && !matches!(&*kind, ElementsKind::Sparse(_))
    {
        kind.make_sparse(final_len);
    }
    let Some(elements_id) = vm.heap.own_elements(id) else {
        attach_hole_elements(vm, id, final_len)?;
        bump_proto_if_needed(vm, id);
        return Ok(!blocked);
    };
    let dense_len = vm.heap.elements.len(elements_id);
    if final_len <= MAX_DENSE_ARRAY_LEN && final_len > dense_len {
        charge_dense_growth(vm, u64::from(final_len - dense_len))?;
        let bytes = (final_len as usize).saturating_mul(core::mem::size_of::<Value>());
        if bytes >= 128 * 1024 {
            vm.heap.ensure_room_below(bytes);
        }
    }
    let Some(mut kind) = vm.heap.elements.get_mut(elements_id) else {
        return Ok(!blocked);
    };
    resize_elements(&mut kind, final_len)?;
    drop(kind);
    bump_proto_if_needed(vm, id);
    Ok(!blocked)
}

fn resize_elements(kind: &mut ElementsKind, length: u32) -> R<()> {
    let len = length as usize;
    if matches!(
        kind,
        ElementsKind::InlineI32 { .. } | ElementsKind::InlineValue(_)
    ) {
        kind.materialize_vec();
    }
    if matches!(
        &*kind,
        ElementsKind::PackedI32(_) | ElementsKind::PackedF64(_)
    ) && len > kind.len() as usize
    {
        if length <= MAX_DENSE_ARRAY_LEN {
            kind.promote_to_values();
            if let ElementsKind::PackedValues(values) = &mut *kind {
                grow_dense_values(values, len)?;
            }
        }
        return Ok(());
    }
    match kind {
        ElementsKind::PackedI32(data) => data.truncate(len),
        ElementsKind::PackedF64(data) => data.truncate(len),
        ElementsKind::PackedValues(data) if length <= MAX_DENSE_ARRAY_LEN => {
            grow_dense_values(data, len)?;
        }
        ElementsKind::PackedValues(data) => data.truncate(len),
        ElementsKind::Sparse(map) => map.shrink(length),
        ElementsKind::Empty if length > 0 && length <= MAX_DENSE_ARRAY_LEN => {
            *kind = ElementsKind::PackedValues(alloc_dense_values(len)?);
        }
        ElementsKind::Empty => {}
        ElementsKind::InlineI32 { .. } | ElementsKind::InlineValue(_) => unreachable!(),
    }
    Ok(())
}

fn array_shrink_stop(vm: &Vm, header: ObjHeader, current: u32, new_len: u32) -> Option<u32> {
    let mut stop: Option<u32> = None;
    let mut note = |index: u32| {
        if index >= new_len && (index < current || header.shape == ShapeId::DICT) {
            stop = Some(stop.map_or(index, |s| s.max(index)));
        }
    };
    if header.flags & (FLAG_SEALED | FLAG_FROZEN) != 0
        && let Some(kind) = header
            .elements
            .and_then(|elements| vm.heap.elements.get(elements))
    {
        let last = match kind {
            ElementsKind::PackedI32(data) => data.len().checked_sub(1).map(|i| i as u32),
            ElementsKind::PackedF64(data) => data.len().checked_sub(1).map(|i| i as u32),
            ElementsKind::PackedValues(data) => data
                .iter()
                .rposition(|value| !value.is_empty())
                .map(|i| i as u32),
            ElementsKind::InlineI32 { len, .. } => {
                usize::from(*len).checked_sub(1).map(|i| i as u32)
            }
            ElementsKind::InlineValue(_) => Some(0),
            ElementsKind::Sparse(map) => map
                .iter()
                .filter(|entry| !entry.1.is_empty())
                .map(|(index, _)| *index)
                .max(),
            ElementsKind::Empty => None,
        };
        if let Some(index) = last {
            note(index);
        }
    }
    if header.shape == ShapeId::DICT
        && let Some(dict) = vm.heap.dicts.get_raw(header.aux)
    {
        for entry in dict.iter() {
            let Some(index) = vm
                .atoms
                .resolve(entry.atom)
                .and_then(crate::builtins::object::parse_index_string)
            else {
                continue;
            };
            if !entry.flags.contains(PropertyFlags::CONFIGURABLE) {
                note(index);
            }
        }
    }
    stop
}

#[cfg(test)]
mod tests {
    #[test]
    fn dense_array_length_shrink_fast_path_and_bailouts() {
        let source = r#"
            const out = [];
            const i1 = [1]; i1.length = 0; i1.push(9);
            const i3 = [1, 2, 3]; i3.length = 1;
            const iv = ["a"]; iv.length = 0;
            const pi = [1, 2, 3, 4, 5]; pi.length = 2;
            const pf = [1.5, 2.5, 3.5, 4.5]; pf.length = 2;
            const pv = [{ a: 1 }, "x", 1, 2]; pv.length = 1;
            const em = []; em.length = 0;
            out.push(
                i1.join(","), i3.join(","), iv.length, pi.join(","),
                pf.join(","), pv.length, em.length
            );
            function shared() { const a = [1, 2, 3]; a.length = 0; return a.length; }
            function sharedRead() { return [1, 2, 3].length; }
            out.push(shared(), shared(), sharedRead());
            const sealed = Object.seal([1, 2]);
            sealed.length = 0;
            let strictErr = "";
            try {
                (function() { "use strict"; sealed.length = 0; })();
            } catch (e) { strictErr = e.name; }
            const nw = [1, 2];
            Object.defineProperty(nw, "length", { writable: false });
            let nwErr = "";
            try {
                (function() { "use strict"; nw.length = 0; })();
            } catch (e) { nwErr = e.name; }
            const p = [10, 20, 30];
            const c = Object.create(p);
            let before = 0;
            for (let i = 0; i < 4; i++) before = c[2];
            p.length = 1;
            const after = c[2];
            const g = [1]; g.length = 3;
            let negErr = "", objLog = 0;
            try { g.length = -1; } catch (e) { negErr = e.name; }
            g.length = { valueOf() { objLog++; return 1; } };
            out.push(
                sealed.length, strictErr, nwErr, before, String(after),
                g.length, negErr, objLog
            );
            out.join("|")
        "#;
        assert_eq!(
            crate::eval_fresh(source).expect("array_length_shrink"),
            "9|1|0|1,2|1.5,2.5|1|0|0|0|3|2|TypeError|TypeError|30|undefined|1|RangeError|2"
        );
    }
}
