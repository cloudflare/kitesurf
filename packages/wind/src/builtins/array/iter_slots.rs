// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Own-slot validation for Array Iterator instances.

use super::*;

pub(super) fn require_own_iterator_slots(vm: &mut Vm, receiver: Value) -> R<()> {
    let kind = hidden_iter_atom(vm, ITER_KIND_SLOT);
    let target = hidden_iter_atom(vm, ITER_TARGET_SLOT);
    let index = hidden_iter_atom(vm, ITER_INDEX_SLOT);
    let own = receiver.as_object().is_some_and(|id| {
        crate::builtins::object::own_entry(vm, id, kind).is_some()
            && crate::builtins::object::own_entry(vm, id, target).is_some()
            && crate::builtins::object::own_entry(vm, id, index).is_some()
    });
    if own {
        Ok(())
    } else {
        Err(err(
            ErrorKind::TypeError,
            "Array Iterator next called on incompatible receiver",
        ))
    }
}
