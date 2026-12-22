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
    let mut buffer = [0; 40];
    let atom = match vm.heap.strings.short_ascii(id, &mut buffer) {
        Some(text) => vm.atoms.intern(text),
        None => vm.atoms.intern(&vm.heap.strings.to_rust_string_lossy(id)),
    };
    vm.heap.strings.remember_key(id, atom);
    atom
}

/// Like `string_to_atom`, but a name that nothing has stored yet stays that way.
pub(crate) fn find_string_atom(vm: &mut Vm, id: StringId) -> Option<Atom> {
    if let Some(atom) = vm.heap.strings.key_atom(id) {
        return Some(atom);
    }
    let mut buffer = [0; 40];
    let atom = match vm.heap.strings.short_ascii(id, &mut buffer) {
        Some(text) => vm.atoms.find(text),
        None => vm.atoms.find(&vm.heap.strings.to_rust_string_lossy(id)),
    }?;
    vm.heap.strings.remember_key(id, atom);
    Some(atom)
}
