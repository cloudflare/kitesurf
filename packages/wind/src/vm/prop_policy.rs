// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Single source of truth for the object-model guards that property and inline-cache fast paths
//! depend on: exotic receivers, the global binding mirror, kind-owned names, lazy metadata, and
//! which receivers may use a cached accessor or shape transition.

use crate::atom::Atom;
use crate::builtins::object::CLOSURE_META_FLAG;
use crate::heap::{FLAG_CLEAN, ObjHeader, ObjectKind};
use crate::value::{ObjectId, ShapeId};
use crate::vm::Vm;
use crate::vm::call_cold::is_private_atom;
use crate::vm::property_cold::atom_index;
/// Proxy shapes and host, proxy or free kinds compute properties outside the object's slots.
#[inline(always)]
pub(crate) fn is_exotic_raw(shape: ShapeId, kind: u8) -> bool {
    shape == ShapeId::PROXY
        || kind == ObjectKind::Host as u8
        || kind == ObjectKind::Proxy as u8
        || kind == ObjectKind::Free as u8
}

/// Whether a header whose shape is `DICT` may be answered from its dictionary. A Proxy, Host
/// object, TypedArray, Arguments or BoxedString answers for its own properties by kind, even
/// after a private field or named accessor installed a dictionary in its header.
#[inline(always)]
pub(crate) fn dict_cache_allows(kind: u8) -> bool {
    kind != ObjectKind::Proxy as u8
        && kind != ObjectKind::Host as u8
        && kind != ObjectKind::TypedArray as u8
        && kind != ObjectKind::Arguments as u8
        && kind != ObjectKind::BoxedString as u8
        && kind != ObjectKind::Free as u8
}

/// Host and proxy objects compute their properties, so their shape says nothing about them.
#[inline(always)]
pub(crate) fn computes_properties(header: ObjHeader) -> bool {
    matches!(header.kind, ObjectKind::Host | ObjectKind::Proxy) || header.shape == ShapeId::PROXY
}

/// The global object mirrors its bindings outside of itself, so only the slow path writes it.
#[inline(always)]
pub(crate) fn is_global(vm: &Vm, id: ObjectId) -> bool {
    vm.global_object == Some(id)
}

/// Names that elements or the number itself answer, never a property of the object.
fn is_numeric_name(name: &str) -> bool {
    matches!(name, "NaN" | "Infinity")
        || name.starts_with(|first: char| first == '-' || first.is_ascii_digit())
}

/// Arrays, strings and typed arrays take these names from their elements, and share shapes with
/// objects that inherit them. Private names resolve by brand, not by inheritance.
pub(crate) fn is_kind_computed_atom(vm: &Vm, atom: Atom) -> bool {
    is_private_atom(atom)
        || vm
            .atoms
            .resolve(atom)
            .is_some_and(|name| name == "length" || is_numeric_name(name))
}

/// What the addition cache can say about `atom`: `None` for a private name or one that elements
/// answer, otherwise whether it is `length`.
pub(crate) fn addition_name(vm: &Vm, atom: Atom) -> Option<bool> {
    if is_private_atom(atom) {
        return None;
    }
    let Some(name) = vm.atoms.resolve(atom) else {
        return Some(false);
    };
    if is_numeric_name(name) {
        return None;
    }
    Some(name == "length")
}

/// Until something looks for one of these names, the object only seems to lack it. An answer
/// cached for its shape would then come from a prototype instead.
#[inline(always)]
pub(crate) fn creates_on_first_use(vm: &Vm, header: ObjHeader, atom: Atom) -> bool {
    creates_on_first_use_flags(vm, header.kind, header.flags, atom)
}

/// The same check for a header whose kind and flags were read without a full `ObjHeader`.
#[inline(always)]
pub(crate) fn creates_on_first_use_flags(
    vm: &Vm,
    kind: ObjectKind,
    flags: u16,
    atom: Atom,
) -> bool {
    match kind {
        ObjectKind::Closure => {
            flags & CLOSURE_META_FLAG == 0
                && matches!(atom, Atom::LENGTH | Atom::NAME | Atom::PROTOTYPE)
        }
        ObjectKind::BoxedString => creates_boxed_string_index(vm, atom),
        _ => false,
    }
}

#[cold]
#[inline(never)]
fn creates_boxed_string_index(vm: &Vm, atom: Atom) -> bool {
    atom_index(vm, atom).is_some()
}

/// Allows ordinary receivers and closures for names a closure does not create on first use.
#[inline(always)]
pub(crate) fn allows_accessor_receiver(vm: &Vm, kind: u8, atom: Atom) -> bool {
    kind == ObjectKind::Ordinary as u8
        || (kind == ObjectKind::Closure as u8
            && atom != Atom::LENGTH
            && atom != Atom::NAME
            && atom != vm.atom_prototype)
}

/// Whether a cached shape transition may store `atom` on an object of this kind. Index atoms are
/// refused when transitions are recorded, so ordinary objects need only a kind check.
#[inline(always)]
pub(crate) fn allows_fast_transition(vm: &Vm, kind: ObjectKind, flags: u16, atom: Atom) -> bool {
    debug_assert!(atom_index(vm, atom).is_none());
    kind == ObjectKind::Ordinary || transition_suited(vm, kind, flags, atom)
}

/// The same check for a header word, which carries the kind and flags without an `ObjHeader`.
#[inline(always)]
pub(crate) fn allows_fast_transition_raw(vm: &Vm, word3: u64, atom: Atom) -> bool {
    let kind = ObjectKind::from_u8(((word3 >> 16) & 0xFF) as u8);
    let flags = (word3 as u16) & !FLAG_CLEAN;
    transition_suited(vm, kind, flags, atom)
}

#[inline(never)]
fn transition_suited(vm: &Vm, kind: ObjectKind, flags: u16, atom: Atom) -> bool {
    let suited = match kind {
        ObjectKind::Array => atom != Atom::LENGTH && flags & crate::heap::FLAG_INLINE_ELEMENTS == 0,
        ObjectKind::Closure | ObjectKind::NativeFn => true,
        _ => false,
    };
    suited && !creates_on_first_use_flags(vm, kind, flags, atom)
}
