// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Own-slot validation for Array Iterator instances.

use super::*;

pub(super) fn require_own_iterator_slots(vm: &Vm, receiver: Value) -> R<()> {
    let slots = [
        Atom::ARRAY_ITER_KIND,
        Atom::ARRAY_ITER_TARGET,
        Atom::ARRAY_ITER_INDEX,
    ];
    let own = receiver.as_object().is_some_and(|id| {
        slots
            .iter()
            .all(|&slot| crate::builtins::object::own_entry(vm, id, slot).is_some())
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
