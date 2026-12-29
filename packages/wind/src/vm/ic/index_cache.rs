// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Tracks whether prototype chains lack integer-index properties so dense array writes skip
//! prototype walks. `Array.prototype` keeps its own clear epoch to avoid slot eviction.

use crate::atom::Atom;
use crate::builtins::number_ops::{INT_DIGITS, int_digits};
use crate::heap::{ObjHeader, ObjectKind};
use crate::value::{ElementsId, ObjectId, ShapeId};
use crate::vm::Vm;
use crate::vm::property::own_private;
use crate::vm::property_cold::atom_index;

use super::proto_cache::watch;
use crate::vm::prop_policy::computes_properties;

pub(super) const INDEX_CHAINS: usize = 16;

#[derive(Clone, Copy)]
pub(super) struct Indices {
    start: u32,
    epoch: u32,
    names: Names,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Names {
    Unknown,
    Clear,
    Some,
}

impl Indices {
    pub(super) const EMPTY: Self = Self {
        start: 0,
        epoch: 0,
        names: Names::Unknown,
    };
}

/// Whether no object from `start` up has an index of its own, so that adding any index to an
/// object that inherits from it needs no lookup. A setter or read-only index would interfere.
pub(crate) fn inherits_no_index(vm: &mut Vm, start: Option<ObjectId>) -> bool {
    start.is_none_or(|start| {
        fast_chain_clear(vm, start) || (!stores_indices(vm, start) && names_no_index(vm, start))
    })
}

/// The same for one index. This has an answer also right after a collection or a change of any
/// prototype, when reading all names again is not worth it yet, so appending never has to wait.
pub(crate) fn inherits_no_index_at(vm: &mut Vm, start: Option<ObjectId>, index: u32) -> bool {
    let Some(start) = start else {
        return true;
    };
    if fast_chain_clear(vm, start) {
        return true;
    }
    !stores_indices(vm, start) && (names_no_index(vm, start) || !names_index(vm, start, index))
}

#[inline(always)]
fn has_no_elements(vm: &Vm, id: ObjectId) -> bool {
    vm.heap
        .elements_of(id)
        .is_none_or(|elements| vm.heap.elements.len(elements) == 0)
}

/// Checks the cached plain-array prototype sentinel instead of re-reading prototype
/// element slots. Any element write or prototype mutation bumps the epoch and clears it.
#[inline(always)]
fn fast_chain_clear(vm: &Vm, start: ObjectId) -> bool {
    vm.heap.shapes.is_plain_array_proto(start)
}

/// Fast path for `push` that skips reading the array length when the prototype chain is known
/// clear of indices. Any prototype index or non-standard chain falls back to the indexed check.
#[inline(always)]
pub(crate) fn inherits_no_index_push(
    vm: &mut Vm,
    start: Option<ObjectId>,
    elements: ElementsId,
) -> bool {
    let Some(start) = start else {
        return true;
    };
    if fast_chain_clear(vm, start) {
        return true;
    }
    let length = vm.heap.elements.len(elements);
    inherits_no_index_at(vm, Some(start), length)
}

/// Built-ins write elements without bumping an epoch, so those are looked at every time.
/// Names that are indices always go through a definition, which does bump it.
#[inline]
fn stores_indices(vm: &Vm, start: ObjectId) -> bool {
    let mut current = Some(start);
    while let Some(id) = current {
        let header = vm.heap.header(id);
        let own = matches!(
            header.kind,
            ObjectKind::Arguments | ObjectKind::TypedArray | ObjectKind::BoxedString
        ) || header
            .elements
            .is_some_and(|elements| vm.heap.elements.len(elements) > 0);
        if own || computes_properties(header) {
            return true;
        }
        current = header.proto;
    }
    false
}

#[inline(never)]
fn names_index(vm: &Vm, start: ObjectId, index: u32) -> bool {
    let Ok(number) = i32::try_from(index) else {
        return true;
    };
    let mut buffer = [0; INT_DIGITS];
    let digits = int_digits(number, 10, &mut buffer);
    let Ok(text) = core::str::from_utf8(digits) else {
        return true;
    };
    // No object has a name that was never stored, and that is true of nearly every index.
    // Storing it here would keep one more name for each length that an array ever had.
    let Some(atom) = vm.atoms.find(text) else {
        return false;
    };
    let mut current = Some(start);
    while let Some(id) = current {
        if own_private(vm, id, atom).is_some() {
            return true;
        }
        current = vm.heap.proto_of(id);
    }
    false
}

fn names_no_index(vm: &mut Vm, start: ObjectId) -> bool {
    let shift = u32::BITS - INDEX_CHAINS.trailing_zeros();
    let base = ((start.raw().wrapping_mul(0x9E37_79B1) >> shift) as usize) & !1;
    let epoch = vm.heap.shapes.global_proto_epoch_u32();
    let raw = start.raw();
    let hit = {
        let indices = &vm.proto_cache.indices;
        [base, base + 1]
            .into_iter()
            .find(|&w| indices[w].start == raw && indices[w].epoch == epoch)
    };
    let Some(way) = hit else {
        let epoch = vm.fresh_global_proto_epoch_u32();
        debug_assert_ne!(epoch, u32::MAX);
        let indices = &mut vm.proto_cache.indices;
        if indices[base].epoch == epoch && indices[base].start != 0 {
            indices[base + 1] = indices[base];
        }
        indices[base].start = raw;
        indices[base].epoch = epoch;
        indices[base].names = Names::Unknown;
        return false;
    };
    let names = vm.proto_cache.indices[way].names;
    if way != base {
        vm.proto_cache.indices.swap(base, way);
    }
    if !matches!(names, Names::Unknown) {
        return matches!(names, Names::Clear);
    }
    // Reading every name costs more than one lookup, so it has to be worth it. Code that
    // changes prototypes between its writes never gets this far.
    let (names, plain) = read_names(vm, start);
    vm.proto_cache.indices[base].names = names;
    if plain {
        vm.heap.shapes.set_plain_array_word0(start);
    }
    matches!(names, Names::Clear)
}

fn read_names(vm: &mut Vm, start: ObjectId) -> (Names, bool) {
    watch(vm, start, None);
    let mut current = Some(start);
    while let Some(id) = current {
        let header = vm.heap.header(id);
        if own_names(vm, header).any(|atom| atom_index(vm, atom).is_some()) {
            return (Names::Some, false);
        }
        current = header.proto;
    }
    (Names::Clear, is_plain_array_chain(vm, start))
}

fn is_plain_array_chain(vm: &Vm, start: ObjectId) -> bool {
    if Some(start) != vm.intrinsics.array_proto {
        return false;
    }
    let Some(object_proto) = vm.intrinsics.object_proto else {
        return false;
    };
    let h1 = vm.heap.header(start);
    let Some(second) = h1.proto else {
        return false;
    };
    let h2 = vm.heap.header(second);
    second == object_proto
        && h2.proto.is_none()
        && h1.kind == ObjectKind::Array
        && h2.kind == ObjectKind::Ordinary
        && !computes_properties(h1)
        && !computes_properties(h2)
        && has_no_elements(vm, start)
        && has_no_elements(vm, second)
}

#[cfg(test)]
pub(super) fn cached_names(vm: &Vm, start: ObjectId) -> Option<Names> {
    let shift = u32::BITS - INDEX_CHAINS.trailing_zeros();
    let base = ((start.raw().wrapping_mul(0x9E37_79B1) >> shift) as usize) & !1;
    let epoch = vm.heap.shapes.global_proto_epoch_u32();
    let raw = start.raw();
    let indices = &vm.proto_cache.indices;
    [base, base + 1]
        .into_iter()
        .find(|&w| indices[w].start == raw && indices[w].epoch == epoch)
        .map(|w| indices[w].names)
}

fn own_names(vm: &Vm, header: ObjHeader) -> impl Iterator<Item = Atom> + '_ {
    let dict = (header.shape == ShapeId::DICT).then(|| vm.heap.dicts.get_raw(header.aux));
    let mut cursor = header.shape;
    let shape = core::iter::from_fn(move || {
        let data = cursor
            .is_dynamic()
            .then(|| vm.heap.shapes.shape(cursor))??;
        cursor = data.parent().unwrap_or(ShapeId::EMPTY);
        Some(data.last_atom())
    });
    dict.flatten()
        .into_iter()
        .flat_map(|dict| dict.iter().map(|entry| entry.atom))
        .chain(shape)
}
