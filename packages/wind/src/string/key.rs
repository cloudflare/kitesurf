// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Strings remember the atom they had as a property key. Scripts look up the same few strings
//! again and again, and finding an atom means reading the whole text twice.

use super::ascii::{JsStringData, NO_ATOM};
use super::StringArena;
use crate::atom::Atom;
use crate::value::{StringId, Value};

impl StringArena {
    /// Loads a static 1-byte or inline `AsciiShort` string into two `u64` words and its length.
    /// Callers handle `StringId::EMPTY` first so static ids always map to a single ASCII byte.
    #[inline(always)]
    fn short_ascii_words(&self, id: StringId) -> Option<(u64, u64, usize)> {
        if !id.is_gc_managed() {
            debug_assert!(id.0 != 0);
            return Some((u64::from((id.0 - 1) as u8), 0, 1));
        }
        let Some(JsStringData::AsciiShort { hi, bytes, .. }) = self.get(id) else {
            return None;
        };
        let w0 = u64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]);
        let w1 = u64::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11], 0, 0, 0, 0]);
        Some((w0, w1, usize::from(*hi >> 4)))
    }

    /// Joins empty, static 1-byte, or inline `AsciiShort` pairs with `u64` shifts or a fast rope,
    /// avoiding `u128` shadow-stack spills and `TextBuilder` fallbacks.
    #[inline(always)]
    pub(crate) fn concat_short_ascii(
        &mut self,
        left: StringId,
        right: StringId,
    ) -> Option<StringId> {
        if left == StringId::EMPTY {
            return Some(right);
        }
        if right == StringId::EMPTY {
            return Some(left);
        }
        let (a0, a1, la) = self.short_ascii_words(left)?;
        let (b0, b1, lb) = self.short_ascii_words(right)?;
        let total = la + lb;
        if total > super::ascii::SHORT {
            return Some(self.alloc_data(JsStringData::rope(
                left,
                right,
                total as u32,
                true,
                false,
            )));
        }
        let (w0, w1) = if la == 0 {
            (b0, b1)
        } else if la < 8 {
            let s = (la * 8) as u32;
            (a0 | (b0 << s), a1 | (b0 >> (64 - s)) | (b1 << s))
        } else {
            (a0, a1 | (b0 << ((la - 8) * 8)))
        };
        if (2..=super::short_cache::MAX_LEN).contains(&total) {
            let key = (w0 << 8) | (total as u64);
            return Some(self.intern_short_key(key));
        }
        let r0 = w0.to_le_bytes();
        let r1 = w1.to_le_bytes();
        let out = [
            r0[0], r0[1], r0[2], r0[3], r0[4], r0[5], r0[6], r0[7], r1[0], r1[1], r1[2], r1[3],
        ];
        Some(self.alloc_short_data(out, total as u8))
    }

    /// Returns the atom of a string that has been a key before.
    #[inline(always)]
    pub(crate) fn key_atom(&self, id: StringId) -> Option<Atom> {
        match Atom::of_static(id) {
            None => self.get(id)?.atom(),
            known => known,
        }
    }

    /// Compares two strings in one arena lookup, returning `(Some(eq), min_len)` when no
    /// long-string work check is due (`min_len <= 256` or static), or `(None, min_len)`.
    #[inline(always)]
    pub(crate) fn same_text_with_work(
        &self,
        left: StringId,
        right: StringId,
    ) -> (Option<bool>, u32) {
        if left == right {
            return (Some(true), 0);
        }
        if !left.is_gc_managed() && !right.is_gc_managed() {
            return (Some(false), 1);
        }
        if !left.is_gc_managed() || !right.is_gc_managed() {
            return (Some(self.same_text(left, right)), 1);
        }
        let (Some(a), Some(b)) = (self.get(left), self.get(right)) else {
            return (
                Some(self.get(left).is_none() && self.get(right).is_none()),
                0,
            );
        };
        if let (
            JsStringData::AsciiShort {
                hi: ah, bytes: ab, ..
            },
            JsStringData::AsciiShort {
                hi: bh, bytes: bb, ..
            },
        ) = (a, b)
        {
            let alen = u32::from(ah >> 4);
            let blen = u32::from(bh >> 4);
            return (
                Some(super::ascii::short_eq(*ah, ab, *bh, bb)),
                alen.min(blen),
            );
        }
        let packed = self.same_text_with_work_other(left, right, a, b);
        let min_len = (packed >> 2) as u32;
        match packed & 3 {
            0 => (Some(false), min_len),
            1 => (Some(true), min_len),
            _ => (None, min_len),
        }
    }

    /// Out-of-line comparison for non-`AsciiShort` GC strings packed into one `u64` register
    /// (`(min_len << 2) | tag`: 0 = false, 1 = true, 2 = long) to avoid shadow-stack sret.
    #[inline(never)]
    fn same_text_with_work_other(
        &self,
        left: StringId,
        right: StringId,
        a: &JsStringData,
        b: &JsStringData,
    ) -> u64 {
        let alen = a.len();
        let blen = b.len();
        let min_len = alen.min(blen);
        if min_len > 256 {
            return (u64::from(min_len) << 2) | 2;
        }
        if alen != blen {
            return u64::from(min_len) << 2;
        }
        let (ah, bh) = (a.stored_hash(), b.stored_hash());
        if ah != 0 && bh != 0 && ah != bh {
            return u64::from(min_len) << 2;
        }
        let eq = match (self.data_text(a), self.data_text(b)) {
            (Some(a), Some(b)) => a.eq_text(b),
            _ => self.code_units(left) == self.code_units(right),
        };
        (u64::from(min_len) << 2) | u64::from(eq)
    }

    /// Notes the atom that the text of `id` has in the table of this VM.
    pub(crate) fn remember_key(&mut self, id: StringId, atom: Atom) {
        if let Some(raw) = Self::raw(id)
            && atom.is_string()
            && atom.as_u32() < NO_ATOM
            && let Some(mut data) = self.dynamic.get_raw_mut_storing(raw, Value::UNDEFINED)
        {
            data.set_atom_raw(atom.as_u32());
        }
    }

    /// Resolves the property atom of a string and records it in place for flat `Ascii` text.
    /// Reusing one non-marking arena borrow avoids a second lookup and an unnecessary write mark.
    pub(crate) fn lookup_and_remember<T>(
        &mut self,
        id: StringId,
        resolve: impl FnOnce(&[u8]) -> (Option<Atom>, T),
    ) -> T {
        if let Some(raw) = Self::raw(id)
            && let Some(mut data) = self.dynamic.get_raw_mut_storing(raw, Value::UNDEFINED)
            && let Some(text) = data.ascii_bytes()
        {
            let (atom, result) = resolve(text);
            if let Some(atom) = atom
                && atom.is_string()
                && atom.as_u32() < NO_ATOM
            {
                data.set_atom_raw(atom.as_u32());
            }
            return result;
        }
        let (atom, result) = self.with_key_text(id, resolve);
        if let Some(atom) = atom {
            self.remember_key(id, atom);
        }
        result
    }

    /// Has to follow every pass that frees atoms, because the next new name takes the place of
    /// a freed one. Such passes are rare and visit every object anyway.
    pub(crate) fn forget_keys(&mut self) {
        for raw in 0..self.dynamic.slots_len() {
            if let Some(mut data) = self.dynamic.get_raw_mut_same_bytes(raw) {
                data.set_atom_raw(NO_ATOM);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::JsStringData;
    use super::*;

    #[test]
    fn short_ascii_slices_use_short_cache_and_preserve_boundaries() {
        let mut arena = StringArena::new();
        let word = arena.intern_str("alpha");
        assert_eq!(arena.slice(word, 0, 5), word);
        let tail1 = arena.slice(word, 1, 4);
        assert_eq!(arena.to_rust_string_lossy(tail1), "lpha");
        assert!(matches!(
            arena.get(tail1),
            Some(JsStringData::AsciiShort { .. })
        ));
        let before = arena.iter_dynamic().count();
        assert_eq!(arena.slice(word, 1, 4), tail1);
        assert_eq!(arena.iter_dynamic().count(), before);
        assert_eq!(arena.slice(word, 4, 10), StringId(u32::from(b'a') + 1));

        let twelve = arena.intern_str("0123456789ab");
        let cross1 = arena.slice(twelve, 6, 5);
        assert_eq!(arena.to_rust_string_lossy(cross1), "6789a");
        assert!(matches!(
            arena.get(cross1),
            Some(JsStringData::AsciiShort { .. })
        ));
        assert_eq!(arena.slice(twelve, 6, 5), cross1);
        assert_eq!(arena.slice(twelve, 11, 5), StringId(u32::from(b'b') + 1));
        let eight = arena.slice(twelve, 2, 8);
        assert_eq!(arena.to_rust_string_lossy(eight), "23456789");
        assert!(matches!(arena.get(eight), Some(JsStringData::Slice { .. })));

        let long = arena.intern_str("abcdefghijklmnopqrstuvwxyz");
        let lcut = arena.slice(long, 3, 6);
        assert_eq!(arena.to_rust_string_lossy(lcut), "defghi");
        assert!(matches!(
            arena.get(lcut),
            Some(JsStringData::AsciiShort { .. })
        ));
        assert_eq!(arena.slice(long, 3, 6), lcut);

        let nul = arena.intern_latin1(b"a\0bc\0");
        let ncut = arena.slice(nul, 1, 3);
        assert_eq!(arena.code_units(ncut), vec![0, 98, 99]);
        assert_eq!(arena.slice(nul, 1, 3), ncut);

        let lat = arena.intern_latin1(b"caf\xe9");
        let lsub = arena.slice(lat, 1, 3);
        assert_eq!(arena.code_units(lsub), vec![97, 102, 0xe9]);
    }

    #[test]
    fn remembering_a_key_takes_no_memory() {
        assert_eq!(size_of::<Option<JsStringData>>(), size_of::<JsStringData>());
        #[cfg(target_pointer_width = "32")]
        assert_eq!(size_of::<JsStringData>(), 16);
    }

    #[test]
    fn every_kind_of_string_remembers_its_atom() {
        let mut arena = StringArena::new();
        let flat = arena.intern_str("some longer text");
        let slice = arena.slice_view(flat, 5, 6);
        let rope = arena.rope(slice, flat);
        let latin = arena.intern_str("caf\u{e9}");
        let wide = arena.intern_str("\u{3b1}\u{3b2}");
        let ids = [flat, slice, rope, latin, wide];
        for (raw, id) in (500..).zip(ids) {
            let (ascii, bytes) = (arena.is_ascii(id), arena.live_bytes());
            assert_eq!(arena.key_atom(id), None);
            arena.remember_key(id, Atom(raw));
            assert_eq!(arena.key_atom(id), Some(Atom(raw)));
            assert_eq!(arena.is_ascii(id), ascii);
            assert_eq!(arena.live_bytes(), bytes);
        }
        arena.flatten(rope);
        assert_eq!(arena.key_atom(rope), Some(Atom(502)));
        assert!(arena.is_ascii(rope));
        arena.forget_keys();
        assert!(ids.iter().all(|&id| arena.key_atom(id).is_none()));
        assert!(arena.is_ascii(rope) && !arena.is_ascii(wide));
    }

    #[test]
    fn a_reused_slot_starts_without_an_atom() {
        let mut arena = StringArena::new();
        let first = arena.intern_str("first");
        arena.remember_key(first, Atom(700));
        arena.free_dynamic(first);
        let second = arena.intern_str("second");
        assert_eq!(first, second);
        assert_eq!(arena.key_atom(second), None);
    }

    #[test]
    fn only_string_atoms_are_remembered() {
        let mut arena = StringArena::new();
        let id = arena.intern_str("text");
        arena.remember_key(id, Atom::INVALID);
        arena.remember_key(id, Atom::from_symbol(crate::value::SymbolId(3)));
        assert_eq!(arena.key_atom(id), None);
        arena.remember_key(StringId::EMPTY, Atom(900));
        assert_eq!(
            arena.key_atom(StringId::EMPTY),
            Atom::of_static(StringId::EMPTY)
        );
    }

    #[test]
    fn lookup_and_remember_records_atoms_and_preserves_misses() {
        let mut arena = StringArena::new();
        let ascii = arena.intern_str("hello_key");
        let missed = arena.lookup_and_remember(ascii, |text| {
            assert_eq!(text, b"hello_key");
            (None, false)
        });
        assert!(!missed);
        assert_eq!(arena.key_atom(ascii), None);
        let recorded = arena.lookup_and_remember(ascii, |text| {
            assert_eq!(text, b"hello_key");
            (Some(Atom(777)), true)
        });
        assert!(recorded);
        assert_eq!(arena.key_atom(ascii), Some(Atom(777)));

        let rejected = arena.intern_str("rejected_atom");
        for atom in [Atom::INVALID, Atom::from_symbol(crate::value::SymbolId(5))] {
            arena.lookup_and_remember(rejected, |text| {
                assert_eq!(text, b"rejected_atom");
                (Some(atom), ())
            });
            assert_eq!(arena.key_atom(rejected), None);
        }

        let latin = arena.intern_str("caf\u{e9}");
        let latin_atom = arena.lookup_and_remember(latin, |text| {
            assert_eq!(text, "caf\u{e9}".as_bytes());
            (Some(Atom(778)), Atom(778))
        });
        assert_eq!(latin_atom, Atom(778));
        assert_eq!(arena.key_atom(latin), Some(Atom(778)));

        let wide = arena.intern_str("\u{3b1}\u{3b2}");
        arena.lookup_and_remember(wide, |text| {
            assert_eq!(text, "\u{3b1}\u{3b2}".as_bytes());
            (Some(Atom(779)), ())
        });
        assert_eq!(arena.key_atom(wide), Some(Atom(779)));

        let ab = arena.intern_str("ab");
        let cd = arena.intern_str("cd");
        let rope = arena.rope(ab, cd);
        arena.lookup_and_remember(rope, |text| {
            assert_eq!(text, b"abcd");
            (Some(Atom(780)), ())
        });
        assert_eq!(arena.key_atom(rope), Some(Atom(780)));
    }

    #[test]
    fn twenty_bit_atom_packing_preserves_flags_and_rejects_overflow() {
        let mut arena = StringArena::new();
        let short = arena.intern_str("hello_world!");
        let long = arena.intern_str("hello_world!x");
        let latin = arena.intern_str("caf\u{e9}");
        let slice = arena.slice_view(long, 1, 6);
        let wide_part = arena.intern_str("\u{3b1}\u{3b2}");
        let wide_rope = arena.rope(short, wide_part);
        let ids = [short, long, latin, slice, wide_rope];
        for atom in [Atom(0), Atom(0xFFFF), Atom(0x1_0000), Atom(NO_ATOM - 1)] {
            let before: Vec<_> = ids
                .iter()
                .map(|&id| {
                    (
                        arena.len(id),
                        arena.is_ascii(id),
                        arena.is_utf16(id),
                        arena.to_rust_string_lossy(id),
                    )
                })
                .collect();
            for &id in &ids {
                arena.remember_key(id, atom);
            }
            for (index, &id) in ids.iter().enumerate() {
                assert_eq!(arena.key_atom(id), Some(atom));
                assert_eq!(
                    (
                        arena.len(id),
                        arena.is_ascii(id),
                        arena.is_utf16(id),
                        arena.to_rust_string_lossy(id),
                    ),
                    before[index]
                );
            }
        }
        arena.forget_keys();
        arena.remember_key(short, Atom(NO_ATOM));
        arena.remember_key(short, Atom(NO_ATOM + 1));
        assert_eq!(arena.key_atom(short), None);
        assert_eq!(arena.len(short), 12);
    }

    #[test]
    fn atom_survives_share_eval_source_and_tail_append() {
        let mut arena = StringArena::new();
        let long = arena.intern_str("var x = 1234567890;");
        arena.remember_key(long, Atom(1234));
        let _ = arena.share_eval_source(long);
        assert!(arena.is_shared(long));
        assert_eq!(arena.key_atom(long), Some(Atom(1234)));
        let mut s = StringId::EMPTY;
        for _ in 0..15 {
            s = arena
                .append_local(s, StringId(1 + u32::from(b'a')))
                .expect("append");
        }
        assert_eq!(arena.len(s), 15);
        arena.remember_key(s, Atom(4321));
        let latin = arena.intern_latin1(b"\xe9");
        let s2 = arena.append_local(s, latin).expect("append");
        assert_eq!(s2, s);
        assert_eq!(arena.key_atom(s2), Some(Atom(4321)));
        assert!(!arena.is_ascii(s2));
        assert_eq!(arena.len(s2), 16);
        assert_eq!(arena.to_rust_string_lossy(s2), "aaaaaaaaaaaaaaa\u{e9}");
    }
}
