// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Inline cache slot allocation for function contexts, and the caches of private members.

use crate::atom::Atom;
use crate::compiler::bytecode::InlineCache;
use crate::compiler::emit::{FuncCtx, SMALL_MAP_LIMIT};
use crate::value::SymbolId;

/// Leaves slots for destructuring and class emitters, whose IC lookups have no uncached fallback.
/// Everything else that finds no cache below this limit has another way.
pub(crate) const OWNED_IC_SLOT_LIMIT: usize = 192;

impl InlineCache {
    /// Creates an empty cache for the private member at `place`. No property is ever called that,
    /// so a lookup by this name finds nothing.
    pub(crate) const fn private(place: u32) -> Self {
        Self::new(Atom::from_symbol(SymbolId(place | Self::PRIVATE_NAME)))
    }

    /// Empties the cache of a private member and leaves all others alone.
    pub(crate) fn forget_private(&mut self) {
        if let Some(place) = self.private_place() {
            *self = Self::private(place);
        }
    }
}

impl FuncCtx {
    // A literal transition may shadow an inherited setter. Assignment must never
    // borrow that cache, even after the byte-sized slot table fills up.
    pub(crate) fn literal_ic_slot(&mut self, atom: Atom) -> Option<u8> {
        let slot = u8::try_from(self.ic_atoms.len()).ok()?;
        self.ic_atoms.push(atom);
        self.literal_ics[usize::from(slot >> 6)] |= 1u64 << (slot & 63);
        Some(slot)
    }

    // Keeps write slots out of `shared_ic_slot` so later reads do not turn transition
    // caches polymorphic, while still sharing a read slot once all 256 slots are full.
    pub(crate) fn write_ic_slot(&mut self, atom: Atom) -> Option<u8> {
        if let Some(slot) = self.literal_ic_slot(atom) {
            return Some(slot);
        }
        self.shared_ic_slot(atom)
    }

    /// Returns the cache for a private member, which all equal uses in this function share.
    /// Without one, the instruction takes the key from a register.
    pub(crate) fn private_ic_slot(&mut self, place: u32) -> Option<u8> {
        let atom = InlineCache::private(place).atom;
        if let Some(slot) = self.shared_ic_slot(atom) {
            return Some(slot);
        }
        if self.ic_atoms.len() >= OWNED_IC_SLOT_LIMIT {
            return None;
        }
        Some(self.push_shared_ic(atom))
    }

    #[cold]
    #[inline(never)]
    fn build_ic_shared_map(&mut self) {
        self.ic_shared_map.reserve(self.ic_atoms.len());
        for (idx, &atom) in self.ic_atoms.iter().enumerate() {
            if (self.literal_ics[idx >> 6] & (1u64 << (idx & 63))) == 0 {
                self.ic_shared_map.entry(atom).or_insert(idx as u8);
            }
        }
    }

    #[inline]
    pub(crate) fn push_shared_ic(&mut self, atom: Atom) -> u8 {
        let idx = self.ic_atoms.len() as u8;
        self.ic_atoms.push(atom);
        self.ic_shared_mask |= 1u64 << (atom.0 & 63);
        if !self.ic_shared_map.is_empty() {
            self.ic_shared_map.entry(atom).or_insert(idx);
        } else if self.ic_atoms.len() > SMALL_MAP_LIMIT {
            self.build_ic_shared_map();
        }
        idx
    }

    pub(crate) fn shared_ic_slot(&self, atom: Atom) -> Option<u8> {
        if self.ic_shared_mask & (1u64 << (atom.0 & 63)) == 0 {
            return None;
        }
        if !self.ic_shared_map.is_empty() {
            return self.ic_shared_map.get(&atom).copied();
        }
        self.ic_atoms
            .iter()
            .enumerate()
            .position(|(idx, &candidate)| {
                candidate == atom && (self.literal_ics[idx >> 6] & (1u64 << (idx & 63))) == 0
            })
            .map(|idx| idx as u8)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_ic_slot_ignores_literal_slots_across_map_threshold() {
        let mut ctx = FuncCtx::new(None, false, false, Atom::INVALID);
        for i in 1..=10u32 {
            assert_eq!(ctx.literal_ic_slot(Atom(i)), Some((i - 1) as u8));
        }
        assert_eq!(ctx.shared_ic_slot(Atom(1)), None);
        assert_eq!(ctx.shared_ic_slot(Atom(10)), None);
        assert_eq!(ctx.push_shared_ic(Atom(1)), 10);
        assert_eq!(ctx.shared_ic_slot(Atom(1)), Some(10));
        assert_eq!(ctx.shared_ic_slot(Atom(2)), None);
        assert_eq!(ctx.push_shared_ic(Atom(1)), 11);
        assert_eq!(ctx.shared_ic_slot(Atom(1)), Some(10));
        assert_eq!(ctx.private_ic_slot(3), Some(12));
        assert_eq!(ctx.private_ic_slot(3), Some(12));
    }

    #[test]
    fn write_ic_slot_stays_out_of_shared_slots_until_full() {
        let mut ctx = FuncCtx::new(None, false, false, Atom::INVALID);
        assert_eq!(ctx.write_ic_slot(Atom(1)), Some(0));
        assert_eq!(ctx.shared_ic_slot(Atom(1)), None);
        assert_eq!(ctx.push_shared_ic(Atom(1)), 1);
        assert_eq!(ctx.shared_ic_slot(Atom(1)), Some(1));
        assert_eq!(ctx.write_ic_slot(Atom(1)), Some(2));
        assert_eq!(ctx.shared_ic_slot(Atom(1)), Some(1));
        assert_eq!(ctx.literal_ic_slot(Atom(2)), Some(3));
        assert_eq!(ctx.write_ic_slot(Atom(3)), Some(4));
        for i in 5..256u32 {
            assert_eq!(ctx.literal_ic_slot(Atom(100 + i)), Some(i as u8));
        }
        assert_eq!(ctx.write_ic_slot(Atom(1)), Some(1));
        assert_eq!(ctx.write_ic_slot(Atom(2)), None);
        assert_eq!(ctx.write_ic_slot(Atom(3)), None);
    }
}
