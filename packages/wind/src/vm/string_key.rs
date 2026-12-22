// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Finds the name that a string stands for when it is used as a property key. The string
//! remembers the answer, so only its first use has to read the text.

use crate::atom::Atom;
use crate::value::StringId;

use super::Vm;

#[inline(always)]
pub(crate) fn string_to_atom(vm: &mut Vm, id: StringId) -> Atom {
    match vm.heap.strings.key_atom(id) {
        Some(atom) => atom,
        None => intern_string(vm, id),
    }
}

#[inline(never)]
fn intern_string(vm: &mut Vm, id: StringId) -> Atom {
    enter_string(vm, id).0
}

/// Like `string_to_atom`, and tells whether the name is new. A name that is new belongs to no
/// object yet, which saves whoever adds the property all other lookups.
pub(crate) fn enter_string(vm: &mut Vm, id: StringId) -> (Atom, bool) {
    if let Some(atom) = vm.heap.strings.key_atom(id) {
        return (atom, false);
    }
    let strings = &vm.heap.strings;
    let (atom, is_new) = strings.with_key_text(id, |text| vm.atoms.enter(text));
    vm.heap.strings.remember_key(id, atom);
    (atom, is_new)
}

/// Like `string_to_atom`, but a name that nothing has stored yet stays that way.
pub(crate) fn find_string_atom(vm: &mut Vm, id: StringId) -> Option<Atom> {
    if let Some(atom) = vm.heap.strings.key_atom(id) {
        return Some(atom);
    }
    let strings = &vm.heap.strings;
    let atom = strings.with_key_text(id, |text| vm.atoms.find_bytes(text))?;
    vm.heap.strings.remember_key(id, atom);
    Some(atom)
}
