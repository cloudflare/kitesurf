// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The strings of the source code. Equal literals share one string, so when a script compares a
//! property with a constant, equal texts mostly have equal ids and nobody has to read them.

use super::{StringArena, Text, hash_latin1_seeded, hash_units_seeded};
#[cfg(test)]
use super::hash_units;
use crate::value::StringId;

/// Longer texts are messages more often than names. Nothing compares those, so hashing them
/// while compiling would not pay off.
const LONGEST: usize = 64;

impl StringArena {
    /// Returns the string of a literal, which is the same one for every literal with this text.
    /// It also has its hash from the start, which a `switch` and a comparison look at first.
    pub(crate) fn literal(&mut self, units: &[u16]) -> StringId {
        if units.len() < 2 || units.len() > LONGEST {
            return self.intern_utf16(units);
        }
        let hash = hash_units_seeded(self.seed, units);
        if let Some(&id) = self.literals.get(&hash)
            && self.has_units(id, units)
        {
            return id;
        }
        let id = self.intern_utf16(units);
        if let Some(raw) = Self::raw(id)
            && let Some(mut data) = self.dynamic.get_raw_mut_same_bytes(raw)
        {
            data.set_hash(hash);
        }
        self.literals.insert(hash, id);
        id
    }

    /// Reuses or interns an ASCII string in the literal cache so repeated tags like
    /// `[object Object]` share one `StringId` with script literals without reallocating.
    pub(crate) fn literal_ascii(&mut self, bytes: &[u8]) -> StringId {
        if bytes.len() < 2 || bytes.len() > LONGEST {
            return self.intern_ascii(bytes);
        }
        let hash = hash_latin1_seeded(self.seed, bytes);
        if let Some(&id) = self.literals.get(&hash)
            && let Some(Text::Latin1(stored)) = self.text(id)
            && stored == bytes
        {
            return id;
        }
        let id = self.intern_ascii(bytes);
        if let Some(raw) = Self::raw(id)
            && let Some(mut data) = self.dynamic.get_raw_mut_same_bytes(raw)
        {
            data.set_hash(hash);
        }
        self.literals.insert(hash, id);
        id
    }

    fn has_units(&self, id: StringId, units: &[u16]) -> bool {
        match self.text(id) {
            Some(Text::Latin1(bytes)) => bytes
                .iter()
                .map(|&byte| u16::from(byte))
                .eq(units.iter().copied()),
            Some(Text::Utf16(text)) => text == units,
            Some(Text::Wide(wide)) => wide.len() == units.len() && wide.eq_utf16(0, units),
            None => false,
        }
    }

    pub(super) fn forget_dead_literals(&mut self) {
        let dynamic = &self.dynamic;
        let seed = self.seed;
        self.literals.retain(|&hash, &mut id| {
            Self::raw(id).is_some_and(|r| {
                dynamic.is_clean(r)
                    && dynamic
                        .get_raw(r)
                        .is_some_and(|d| d.known_hash_with_seed(seed) == hash)
            })
        });
    }
    /// Only keeps the table from growing for ever, as nothing trusts an old id. So it is enough
    /// after a full collection, while the frequent small ones would visit every literal.
    pub(super) fn forget_freed_literals(&mut self) {
        let dynamic = &self.dynamic;
        let seed = self.seed;
        self.literals.retain(|&hash, &mut id| {
            Self::raw(id)
                .and_then(|raw| dynamic.get_raw(raw))
                .is_some_and(|data| data.known_hash_with_seed(seed) == hash)
        });
    }

    /// The hash of a string if it is known, or 0. The strings of single characters never need
    /// one, because their ids are fixed, so those stand in for it.
    #[inline(always)]
    pub(crate) fn known_hash(&self, id: StringId) -> u32 {
        self.get(id)
            .map_or(id.0, |data| data.known_hash_with_seed(self.seed))
    }

    /// The hash a `switch` table laid out with `seed` used for `id`, recomputed when the
    /// arena has since been re-keyed so preinit tables keep working after `Vm::rekey`.
    pub(crate) fn known_hash_for_seed(&self, id: StringId, seed: u64) -> u32 {
        if seed == self.seed || !id.is_gc_managed() {
            return self.known_hash(id);
        }
        if let Some(data) = self.get(id)
            && let Some((hash, _)) = self.flat_hash(seed, data)
        {
            return hash;
        }
        self.stream_hash_seeded(seed, id)
    }

    /// Whether two dynamic strings are known to differ without reading them. Names of the same
    /// length are common, and each comparison of their texts leaves the compiled code.
    #[cfg(test)]
    #[inline]
    pub(super) fn hashes_differ(&self, left: StringId, right: StringId) -> bool {
        let hash = |id| self.get(id).map_or(0, |data| data.stored_hash());
        let (left, right) = (hash(left), hash(right));
        left != right && left != 0 && right != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;
    use alloc::vec::Vec;

    fn units(text: &str) -> Vec<u16> {
        text.encode_utf16().collect()
    }

    #[test]
    fn equal_literals_share_a_string_with_a_hash() {
        let mut arena = StringArena::new();
        for text in ["Identifier", "caf\u{e9}", "\u{3b1}\u{3b2}"] {
            let first = arena.literal(&units(text));
            assert_eq!(arena.literal(&units(text)), first);
            assert_ne!(arena.intern_str(text), first);
            let known = arena.known_hash(first);
            assert_ne!(known, 0);
            let copy = arena.intern_str(text);
            let expected = if text.is_ascii() && text.len() <= crate::string::SHORT_ASCII {
                known
            } else {
                0
            };
            assert_eq!(arena.known_hash(copy), expected);
            assert_eq!(arena.hash_of(copy), known);
        }
        let long = arena.literal(&units("IdentifierLonger"));
        let long_copy = arena.intern_str("IdentifierLonger");
        assert_ne!(arena.known_hash(long), 0);
        assert_eq!(arena.known_hash(long_copy), 0);
        assert_eq!(arena.hash_of(long_copy), arena.known_hash(long));
    }

    #[test]
    fn short_and_long_literals_are_ordinary_strings() {
        let mut arena = StringArena::new();
        assert_eq!(arena.literal(&[]), StringId::EMPTY);
        assert_eq!(arena.literal(&units("a")), arena.intern_str("a"));
        let long = units(&"x".repeat(LONGEST + 1));
        assert_ne!(arena.literal(&long), arena.literal(&long));
        assert!(arena.literals.is_empty());
    }

    #[test]
    fn a_freed_literal_leaves_the_table() {
        let mut arena = StringArena::new();
        let first = arena.literal(&units("first"));
        arena.free_dynamic(first);
        let second = arena.literal(&units("second"));
        assert_eq!(second, first, "the arena reuses the slot");
        arena.forget_freed_literals();
        assert_eq!(arena.literals.len(), 1);
        let again = arena.literal(&units("first"));
        assert_ne!(again, second);
        assert_eq!(arena.to_rust_string_lossy(again), "first");
    }

    #[test]
    fn a_text_with_the_hash_of_another_gets_its_own_string() {
        let mut arena = StringArena::new();
        let taken = arena.literal(&units("taken"));
        let hash = hash_units(&units("other"));
        arena.literals.insert(hash, taken);
        let other = arena.literal(&units("other"));
        assert_ne!(other, taken);
        assert_eq!(arena.to_rust_string_lossy(other), "other");
        assert_eq!(arena.literal(&units("other")), other);
    }

    #[test]
    fn hashes_only_decide_when_both_are_known() {
        let mut arena = StringArena::new();
        let left = arena.literal(&units("left_side_text"));
        let same = arena.intern_str("left_side_text");
        let other = arena.literal(&units("lift_side_text"));
        assert!(arena.hashes_differ(left, other));
        assert!(!arena.hashes_differ(left, same));
        assert!(arena.same_text(left, same) && !arena.same_text(same, other));
        arena.hash_of(same);
        assert!(arena.same_text(left, same) && !arena.same_text(same, other));
    }

    #[test]
    fn ascii_literals_share_ids_with_utf16_literals() {
        let mut arena = StringArena::new();
        let tag = b"[object Object]";
        let first = arena.literal_ascii(tag);
        assert_eq!(arena.literal(&units("[object Object]")), first);
        assert_eq!(arena.literal_ascii(tag), first);
        assert_eq!(arena.literal_ascii(b""), StringId::EMPTY);
        let long = vec![b'x'; LONGEST + 1];
        assert_ne!(arena.literal_ascii(&long), arena.literal_ascii(&long));
        arena.free_dynamic(first);
        arena.forget_freed_literals();
        let fresh = arena.literal_ascii(tag);
        assert_eq!(arena.to_rust_string_lossy(fresh), "[object Object]");
    }
}
