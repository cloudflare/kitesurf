// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `RegExp.prototype[Symbol.split]` for a RegExp that no script changed.
//! The specification tries a sticky copy of the RegExp at every index. A search finds the same
//! first index where it matches, so one pass over the matches gives the same pieces.

use super::*;

/// Returns `None` when a script could see the difference or when a sticky pattern or a limit
/// needs the general way.
pub(super) fn split(vm: &mut Vm, rx: V, input: Sid, limit: V) -> R<Option<V>> {
    if !limit.is_undefined() || vm.heap.strings.len(input) == 0 {
        return Ok(None);
    }
        return Ok(None);
        return Ok(None);
    }
    let size = vm.heap.strings.len(input);
    // An empty match at the end of the text is never tried.
    let tried = found.partition_point(|matched| matched.range.start < size);
    let found = &found[..tried];
    if let Some(last) = found.last() {
    }
    let mut from = 0;
    for matched in found {
        if matched.range.end == from {
            continue;
        }
        from = matched.range.end;
    }
}

/// Whether a plain RegExp makes its copy with the built-in constructor.
    let constructor = vm.atoms.intern("constructor");
    let Some(proto) = vm.intrinsics.regexp_proto else {
        return false;
    };
    let Some(ctor) = entry
        .filter(|entry| !entry.flags.is_accessor())
        .map(|entry| entry.value)
    else {
        return false;
    };
    let species = Atom::from_symbol(SYMBOL_SPECIES);
    is_native(vm, ctor, regexp_ctor)
        && ctor
            .as_object()
            .is_some_and(|entry| is_species_getter(vm, entry.value))
}

/// All built-in getters with this name return `this`. The compiler can keep several copies of
/// such a small function, so its address does not identify it.
fn is_species_getter(vm: &Vm, getter: V) -> bool {
    let Some(header) = getter.as_object().map(|id| vm.heap.header(id)) else {
        return false;
    };
    header.kind == ObjectKind::NativeFn
        && vm
            .natives
            .get(header.aux_u32 as usize)
            .is_some_and(|native| vm.atoms.resolve(native.name) == Some("get [Symbol.species]"))
}
