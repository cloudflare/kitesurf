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
    Atom(enter_string_slow(vm, id) as u32)
}

/// Like `string_to_atom`, and tells whether the name is new. A name that is new belongs to no
/// object yet, which saves whoever adds the property all other lookups.
#[inline(always)]
pub(crate) fn enter_string(vm: &mut Vm, id: StringId) -> (Atom, bool) {
    match vm.heap.strings.key_atom(id) {
        Some(atom) => (atom, false),
        None => {
            let packed = enter_string_slow(vm, id);
            (Atom(packed as u32), packed >> 32 != 0)
        }
    }
}

/// Packs `(Atom, bool)` into one `u64` so this `#[inline(never)]` helper returns in a Wasm
/// register instead of forcing a shadow-stack return slot in every caller.
#[inline(never)]
fn enter_string_slow(vm: &mut Vm, id: StringId) -> u64 {
    let strings = &vm.heap.strings;
    let (atom, is_new) = strings.with_key_text(id, |text| vm.atoms.enter(text));
    vm.heap.strings.remember_key(id, atom);
    u64::from(atom.0) | (u64::from(is_new) << 32)
}

/// Like `string_to_atom`, but a name that nothing has stored yet stays that way.
/// Keeping the cached lookup inline avoids a call on every repeated computed-key read.
#[inline(always)]
pub(crate) fn find_string_atom(vm: &mut Vm, id: StringId) -> Option<Atom> {
    match vm.heap.strings.key_atom(id) {
        Some(atom) => Some(atom),
        None => {
            let atom = find_string_atom_slow(vm, id);
            (!atom.is_invalid()).then_some(atom)
        }
    }
}

/// Returns `Atom::INVALID` for `None` so this `#[inline(never)]` helper returns in one `i32`
/// Wasm register instead of forcing a shadow-stack return slot in every caller.
#[inline(never)]
fn find_string_atom_slow(vm: &mut Vm, id: StringId) -> Atom {
    let strings = &vm.heap.strings;
    let Some(atom) = strings.with_key_text(id, |text| vm.atoms.find_bytes(text)) else {
        return Atom::INVALID;
    };
    vm.heap.strings.remember_key(id, atom);
    atom
}
