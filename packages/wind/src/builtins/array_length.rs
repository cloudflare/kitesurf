// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `ArraySetLength` (ECMA-262 10.4.2.4), shared by `Object.defineProperty` and
//! `Reflect.defineProperty`.

use alloc::vec::Vec;

use super::imp::{Desc, OwnEntry, bump_proto, merge_desc, store_entry};
use crate::atom::Atom;
use crate::builtins::{R, alloc_dense_values, charge_dense_growth, err, grow_dense_values};
use crate::error::ErrorKind;
use crate::heap::{ElementsKind, FLAG_FROZEN, FLAG_SEALED, ObjHeader};
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::Vm;

const MAX_ARRAY_LEN: u32 = crate::builtins::MAX_DENSE_ARRAY_LEN;
const WRITE: PropertyFlags = PropertyFlags::WRITABLE;
const CONF: PropertyFlags = PropertyFlags::CONFIGURABLE;

#[rustfmt::skip]
fn sparse_for_length(vm: &mut Vm, id: ObjectId, len: u32) {
    let existing = vm.heap.own_elements(id);
    if let Some(e) = existing { if let Some(mut kind) = vm.heap.elements.get_mut(e) { kind.make_sparse(len); } }
    else { let e = vm.heap.alloc_elements(ElementsKind::Empty.into_sparse(len)); let mut h = vm.heap.header(id); h.elements = Some(e); vm.heap.set_header(id, &h); }
    bump_proto(vm, id);
}
#[rustfmt::skip]
pub(super) fn size_array_storage(vm: &mut Vm, id: ObjectId, len: u32) -> R<()> {
    if len > MAX_ARRAY_LEN { sparse_for_length(vm, id, len); return Ok(()); }
    let elements = match vm.heap.own_elements(id) {
        Some(e) => e,
        None => {
            charge_dense_growth(vm, u64::from(len))?;
            let kind = ElementsKind::PackedValues(alloc_dense_values(len as usize)?);
            let e = vm.heap.alloc_elements(kind);
            let mut h = vm.heap.header(id);
            h.elements = Some(e);
            vm.heap.set_header(id, &h);
            bump_proto(vm, id);
            return Ok(());
        }
    };
    let current = vm.heap.elements.len(elements);
    if len > current { charge_dense_growth(vm, u64::from(len - current))?; }
    if let Some(mut kind) = vm.heap.elements.get_mut(elements) {
        match &mut *kind {
            ElementsKind::Sparse(map) => {
                let mut data = alloc_dense_values(len as usize)?;
                for (k, &v) in map.iter().filter(|(k, _)| **k < len) { data[*k as usize] = v; }
                *kind = ElementsKind::PackedValues(data);
            }
            ElementsKind::PackedValues(data) => grow_dense_values(data, len as usize)?,
            _ => {
                kind.promote_to_values();
                if let ElementsKind::PackedValues(data) = &mut *kind {
                    grow_dense_values(data, len as usize)?;
                }
            }
        }
    }
    bump_proto(vm, id);
    Ok(())
}
#[rustfmt::skip]
fn shrink_stop(vm: &Vm, id: ObjectId, h: ObjHeader, new_len: u32) -> Option<u32> {
    let current = crate::builtins::array_len(vm, id);
    let mut stop = if h.flags & (FLAG_SEALED | FLAG_FROZEN) != 0 && h.elements.is_some() && current > new_len { Some(current - 1) } else { None };
    let Some(dict) = (if h.shape == ShapeId::DICT { vm.heap.dicts.get_raw(h.aux) } else { None }) else { return stop; };
    for entry in dict.iter() {
        let Some(index) = vm.atoms.resolve(entry.atom).and_then(crate::builtins::object::parse_index_string) else { continue };
        if index >= new_len && !entry.flags.contains(CONF) { stop = Some(stop.map_or(index, |s| s.max(index))); }
    }
    stop
}
#[rustfmt::skip]
pub(crate) fn array_length_writable(vm: &Vm, id: ObjectId, atom: Atom) -> bool {
    let h = vm.heap.header(id);
    if h.flags & FLAG_FROZEN != 0 { return false; }
    if h.shape == ShapeId::DICT && let Some(entry) = vm.heap.dicts.get_raw(h.aux).and_then(|d| d.get(atom)) { return entry.flags.is_writable(); }
    true
}
#[rustfmt::skip]
pub(crate) fn define_array_length(vm: &mut Vm, host: crate::builtins::Host<'_>, id: ObjectId, atom: Atom, desc: &Desc) -> R<bool> {
    if desc.get.is_some() || desc.set.is_some() { return Ok(false); }
    let mut requested: Option<u32> = None;
    if let Some(raw) = desc.value {
        let new_len = crate::builtins::number_ops::to_uint32(crate::builtins::to_num(vm, host, raw)?);
        if f64::from(new_len) != crate::builtins::to_num(vm, host, raw)? { return Err(err(ErrorKind::RangeError, "Invalid array length")); }
        requested = Some(new_len);
    }
    let current_len = crate::vm::property::current_array_length_u32(vm, id, vm.heap.header(id));
    let writable = array_length_writable(vm, id, atom);
    let normalized = Desc { value: requested.map(|len| Value::from_number(f64::from(len))), get: None, set: None, writable: desc.writable, enumerable: desc.enumerable, configurable: desc.configurable };
    let cur = OwnEntry { flags: if writable { WRITE } else { PropertyFlags::NONE }, value: Value::from_number(f64::from(current_len)), setter: Value::UNDEFINED };
    let Some(merged) = merge_desc(vm, cur, &normalized) else { return Ok(false) };
    let mut new_len = requested.unwrap_or(current_len);
    let new_writable = merged.flags.is_writable();
    let flags = if new_writable { WRITE } else { PropertyFlags::NONE };
    if new_len > current_len && new_len > MAX_ARRAY_LEN {
        sparse_for_length(vm, id, new_len);
        store_entry(vm, id, atom, OwnEntry { flags, value: Value::from_number(f64::from(new_len)), setter: Value::UNDEFINED })?;
        return Ok(true);
    }
    let mut blocked = false;
    if new_len < current_len {
        let stop = shrink_stop(vm, id, vm.heap.header(id), new_len);
        let final_len = stop.map_or(new_len, |i| i + 1);
        if final_len != current_len {
            if let Some(elements) = vm.heap.own_elements(id)
                && let Some(mut kind) = vm.heap.elements.get_mut(elements)
            {
                match &mut *kind {
                    ElementsKind::PackedI32(data) => data.truncate(final_len as usize),
                    ElementsKind::PackedF64(data) => data.truncate(final_len as usize),
                    ElementsKind::PackedValues(data) => data.truncate(final_len as usize),
                    ElementsKind::Sparse(map) => map.shrink(final_len),
                    ElementsKind::InlineI32 { .. } if final_len == 0 => {
                        *kind = ElementsKind::Empty;
                    }
                    ElementsKind::InlineI32 { len, .. } => {
                        *len = u32::from(*len).min(final_len) as u8;
                    }
                    ElementsKind::InlineValue(_) if final_len == 0 => {
                        *kind = ElementsKind::Empty;
                    }
                    ElementsKind::InlineValue(_) => {}
                    ElementsKind::Empty => {}
                }
            }
            if let Some(mut dict) = if vm.heap.header(id).shape == ShapeId::DICT { vm.heap.dicts.get_raw_mut(vm.heap.header(id).aux) } else { None } {
                let remove: Vec<Atom> = dict.iter().filter(|e| vm.atoms.resolve(e.atom).and_then(crate::builtins::object::parse_index_string).is_some_and(|i| i >= final_len)).map(|e| e.atom).collect();
                for a in remove { dict.remove(a); }
            }
        }
        if stop.is_some() { blocked = true; new_len = final_len; }
    } else if new_len > current_len { size_array_storage(vm, id, new_len)?; }
    if (!new_writable && vm.heap.elements_of(id).is_some()) || blocked { sparse_for_length(vm, id, new_len); }
    if !new_writable || blocked || vm.heap.header(id).shape == ShapeId::DICT { store_entry(vm, id, atom, OwnEntry { flags, value: Value::from_number(f64::from(new_len)), setter: Value::UNDEFINED })?; }
    Ok(!blocked)
}

#[cfg(test)]
mod tests {
    fn eval_cases(cases: &[(&str, &str)]) {
        for (source, expected) in cases {
            assert_eq!(
                crate::eval_fresh(source).expect(source),
                *expected,
                "{source}"
            );
        }
    }

    #[test]
    fn array_length_define_own_converts_and_honours_writability() {
        eval_cases(&[
            (
                "(function(){var a=[1,2],c=0;var length={valueOf:function(){c++;if(c===2)Object.defineProperty(a,'length',{writable:false});return a.length}};var r=Reflect.defineProperty(a,'length',{value:length,writable:true});return r+'|'+c+'|'+a.length+'|'+Object.getOwnPropertyDescriptor(a,'length').writable})()",
                "false|2|2|false",
            ),
            (
                "(function(){var a=[];var c=0;var v={valueOf:function(){c++;return 2}};var r=Reflect.defineProperty(a,'length',{value:v});return r+'|'+a.length+'|'+c})()",
                "true|2|2",
            ),
            (
                "(function(){try{Reflect.defineProperty([],'length',{value:-1,configurable:true});return 'none'}catch(e){return e.name}})()",
                "RangeError",
            ),
            (
                "(function(){var c=0;try{Reflect.defineProperty([],'length',{value:{valueOf:function(){c++;return -1}},configurable:true});return 'none'}catch(e){return e.name+'|'+c}})()",
                "RangeError|2",
            ),
            (
                "Reflect.defineProperty([],'length',{get:function(){}})",
                "false",
            ),
            (
                "(function(){var a=[1,2];var r=Reflect.defineProperty(a,'length',{value:1,writable:false});var d=Object.getOwnPropertyDescriptor(a,'length');return [r,a.length,d.writable,d.configurable,a[0],1 in a].join('|')})()",
                "true|1|false|false|1|false",
            ),
            (
                "(function(){var a=[];Object.defineProperty(a,'length',{value:0,writable:false});var c=0;var v={valueOf:function(){c++;return 0}};var r=Reflect.defineProperty(a,'length',{value:v});return r+'|'+c+'|'+a.length})()",
                "true|2|0",
            ),
            (
                "(function(){var array=[1,2],valueOfCalls=0;var length={valueOf:function(){valueOfCalls+=1;if(valueOfCalls!==1){Object.defineProperty(array,'length',{writable:false})}return array.length}};var threw=false;try{Object.defineProperty(array,'length',{value:length,writable:true})}catch(e){threw=e instanceof TypeError}return threw+'|'+valueOfCalls})()",
                "true|2",
            ),
            (
                "(function(){try{Object.defineProperty([],'length',{value:NaN,enumerable:true});return 'none'}catch(e){return e.name}})()",
                "RangeError",
            ),
            (
                "(function(){var a=[1,2];Object.defineProperty(a,'length',{value:2});return [a.length,a.join(',')].join('|')})()",
                "2|1,2",
            ),
        ]);
    }
}
