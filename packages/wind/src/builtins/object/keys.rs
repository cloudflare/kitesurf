// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Own property key listing in specification order: indices, string names, then symbols.

use smallvec::SmallVec;

use crate::atom::Atom;
use crate::builtins::R;
use crate::cold_sort::cold_sort_u32;
use crate::heap::{ElementsKind, ObjHeader, ObjectKind};
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::Vm;

use super::imp::{KeyKind, complete, parse_index_string};

pub(crate) trait OwnKeyTarget {
    fn sink(&mut self) -> OwnKeySink<'_>;
}

impl OwnKeyTarget for Vec<Value> {
    #[inline]
    fn sink(&mut self) -> OwnKeySink<'_> {
        OwnKeySink::Values(self)
    }
}

impl OwnKeyTarget for Vec<KeyKind> {
    #[inline]
    fn sink(&mut self) -> OwnKeySink<'_> {
        OwnKeySink::Kinds(self)
    }
}

pub(crate) enum OwnKeySink<'a> {
    Values(&'a mut Vec<Value>),
    Kinds(&'a mut Vec<KeyKind>),
}

impl OwnKeySink<'_> {
    #[inline]
    fn push_index(&mut self, vm: &mut Vm, index: u32) {
        match self {
            Self::Values(out) => out.push(decimal_key(vm, index)),
            Self::Kinds(out) => out.push(KeyKind::Index(index)),
        }
    }
    #[inline]
    fn push_atom(&mut self, vm: &mut Vm, atom: Atom) {
        match self {
            Self::Values(out) => out.push(crate::vm::atom_key_value(vm, atom)),
            Self::Kinds(out) => out.push(KeyKind::Atom(atom)),
        }
    }
}

fn element_slots(vm: &Vm, header: ObjHeader) -> u64 {
    if header.cell_elem_tag() != 0 {
        return u64::from((header.payload >> 32) as u32);
    }
    let Some(elements) = header.elements else {
        return 0;
    };
    match vm.heap.elements.get(elements) {
        Some(ElementsKind::Sparse(map)) => map.len() as u64,
        Some(kind) => u64::from(kind.len()),
        None => 0,
    }
}

fn decimal_key(vm: &mut Vm, index: u32) -> Value {
    let mut digits = [0u8; 10];
    let mut start = digits.len();
    let mut rest = index;
    loop {
        start -= 1;
        digits[start] = b'0' + (rest % 10) as u8;
        rest /= 10;
        if rest == 0 {
            break;
        }
    }
    Value::from_string(vm.heap.strings.intern_latin1(&digits[start..]))
}

fn own_atoms(vm: &Vm, header: ObjHeader, enumerable: bool) -> SmallVec<[Atom; 8]> {
    let listed = |flags: PropertyFlags| !enumerable || flags.contains(PropertyFlags::ENUMERABLE);
    if header.shape == ShapeId::DICT {
        let Some(dict) = vm.heap.dicts.get_raw(header.aux) else {
            return SmallVec::new();
        };
        return dict
            .iter()
            .filter(|entry| listed(entry.flags))
            .map(|entry| entry.atom)
            .collect();
    }
    crate::vm::property_cold::shape_props(vm, header.shape)
        .into_iter()
        .filter(|&(_, _, flags)| listed(flags))
        .map(|(atom, _, _)| atom)
        .collect()
}

/// Adds the present element indices to `listed`, or returns the length of storage without
/// holes, which needs no list.
fn element_indices(vm: &Vm, header: ObjHeader, listed: &mut SmallVec<[u32; 8]>) -> u32 {
    if header.cell_elem_tag() != 0 {
        let len = (header.payload >> 32) as u32;
        if header.cell_elem_tag() != crate::heap::CELL_ELEM_VALUES {
            return len;
        }
        let holes = (0..len).any(|index| {
            vm.heap
                .get_cell_element(header, index)
                .is_some_and(|value| value.is_empty())
        });
        if !holes {
            return len;
        }
        for index in 0..len {
            if vm
                .heap
                .get_cell_element(header, index)
                .is_some_and(|value| !value.is_empty())
            {
                listed.push(index);
            }
        }
        return 0;
    }
    let Some(kind) = header
        .elements
        .and_then(|elements| vm.heap.elements.get(elements))
    else {
        return 0;
    };
    match kind {
        ElementsKind::PackedI32(data) => return data.len() as u32,
        ElementsKind::PackedF64(data) => return data.len() as u32,
        ElementsKind::InlineI32 { len, .. } => return u32::from(*len),
        ElementsKind::InlineValue(_) => return 1,
        ElementsKind::PackedValues(values) if !values.iter().any(|value| value.is_empty()) => {
            return values.len() as u32;
        }
        ElementsKind::PackedValues(values) => {
            let present = values
                .iter()
                .enumerate()
                .filter(|(_, value)| !value.is_empty());
            listed.extend(present.map(|(index, _)| index as u32));
        }
        ElementsKind::Sparse(map) => {
            let present = map.iter().filter(|(_, value)| !value.is_empty());
            listed.extend(present.map(|(index, _)| *index));
        }
        ElementsKind::Empty => {}
    }
    0
}

/// Writes every own key of an object that is neither a proxy nor a host object into `out`.
#[inline]
pub(crate) fn own_keys_into<S: OwnKeyTarget>(
    vm: &mut Vm,
    id: ObjectId,
    enumerable: bool,
    charge: bool,
    out: &mut S,
) -> R<()> {
    let mut sink = out.sink();
    own_keys_into_sink(vm, id, enumerable, charge, &mut sink)
}

fn own_keys_into_sink(
    vm: &mut Vm,
    id: ObjectId,
    enumerable: bool,
    charge: bool,
    out: &mut OwnKeySink<'_>,
) -> R<()> {
    if !enumerable {
        complete(vm, id);
    } else if vm.heap.kind_of(id) == ObjectKind::BoxedString {
        crate::builtins::boxed_string::store_characters(vm, id);
    }
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Host {
        return Ok(());
    }
    let mut names = own_atoms(vm, header, enumerable);
    let typed_count = crate::builtins::reflect::own_index_count(vm, id);
    if charge {
        let slots = typed_count.map_or_else(|| element_slots(vm, header), u64::from);
        vm.charge_work((slots + names.len() as u64) * crate::vm::ELEMENT_ACCESS_WORK)?;
    }

    let mut symbols: SmallVec<[Atom; 4]> = SmallVec::new();
    let mut listed: SmallVec<[u32; 8]> = SmallVec::new();
    names.retain(|&mut atom| {
        if crate::vm::is_private_atom(atom) {
            return false;
        }
        if atom.is_symbol() {
            symbols.push(atom);
            return false;
        }
        if let Some(index) = vm.atoms.resolve(atom).and_then(parse_index_string) {
            listed.push(index);
            return false;
        }
        header.kind != ObjectKind::Array || atom != Atom::LENGTH
    });
    let mut dense = typed_count.unwrap_or_else(|| element_indices(vm, header, &mut listed));
    if header.kind == ObjectKind::Arguments {
        listed.extend(crate::vm::arguments::mapped_indices(vm, id));
    }
    if !listed.is_empty() {
        listed.extend(0..std::mem::take(&mut dense));
        if !listed.is_sorted_by(|left, right| left < right) {
            cold_sort_u32(&mut listed, &mut |left, right| left.cmp(&right));
            listed.dedup();
        }
    }
    if enumerable && header.kind == ObjectKind::Arguments {
        listed.retain(|&mut index| {
            crate::vm::arguments::mapped_props(vm, id, index)
                .is_none_or(|(flags, _)| flags.contains(PropertyFlags::ENUMERABLE))
        });
    }
    for index in (0..dense).chain(listed) {
        out.push_index(vm, index);
    }
    if !enumerable {
        push_leading_names(vm, header.kind, &mut names, out);
        names.append(&mut symbols);
    }
    for atom in names {
        out.push_atom(vm, atom);
    }
    Ok(())
}

/// Built-in names come first even when they were stored after the properties a script added.
fn push_leading_names(
    vm: &mut Vm,
    kind: ObjectKind,
    names: &mut SmallVec<[Atom; 8]>,
    out: &mut OwnKeySink<'_>,
) {
    let leading: &[&str] = match kind {
        ObjectKind::Array => &["length"],
        ObjectKind::RegExp => &["lastIndex"],
        ObjectKind::Closure | ObjectKind::NativeFn | ObjectKind::BoundFn => &["length", "name"],
        _ => return,
    };
    let always = matches!(kind, ObjectKind::Array | ObjectKind::RegExp);
    for name in leading {
        let atom = vm.atoms.intern(name);
        let stored = names.iter().position(|&name| name == atom);
        if let Some(position) = stored {
            names.remove(position);
        }
        if always || stored.is_some() {
            out.push_atom(vm, atom);
        }
    }
}

/// Returns all own keys in specification order.
pub(crate) fn own_keys(vm: &mut Vm, id: ObjectId) -> Vec<KeyKind> {
    let mut keys = Vec::new();
    let _ = own_keys_into(vm, id, false, false, &mut keys);
    keys
}
