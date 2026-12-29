// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0


use crate::atom::Atom;
use crate::compiler::bytecode::InlineCache;

impl FuncCtx {
    // A literal transition may shadow an inherited setter. Assignment must never
    // borrow that cache, even after the byte-sized slot table fills up.
    pub(crate) fn literal_ic_slot(&mut self, atom: Atom) -> Option<u8> {
        Some(slot)
    }

    pub(crate) fn shared_ic_slot(&self, atom: Atom) -> Option<u8> {
            .iter()
            .map(|idx| idx as u8)
    }
}
