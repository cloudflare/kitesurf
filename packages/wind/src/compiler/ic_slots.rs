// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Inline cache slot allocation for function contexts.

use crate::atom::Atom;
use crate::compiler::bytecode::InlineCache;
use crate::compiler::emit::FuncCtx;

impl FuncCtx {
    // A literal transition may shadow an inherited setter. Assignment must never
    // borrow that cache, even after the byte-sized slot table fills up.
    pub(crate) fn literal_ic_slot(&mut self, atom: Atom) -> Option<u8> {
        let slot = u8::try_from(self.ics.len()).ok()?;
        self.ics.push(InlineCache {
            slot_or_pic: u32::MAX,
            ..InlineCache::new(atom)
        });
        Some(slot)
    }

    pub(crate) fn shared_ic_slot(&self, atom: Atom) -> Option<u8> {
        self.ics
            .iter()
            .position(|ic| ic.atom == atom && ic.slot_or_pic != u32::MAX)
            .map(|idx| idx as u8)
    }
}
