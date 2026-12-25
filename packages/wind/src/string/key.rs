// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Strings remember the atom they had as a property key. Scripts look up the same few strings
//! again and again, and finding an atom means reading the whole text twice.

use super::ascii::NO_ATOM;
use super::StringArena;
use crate::atom::Atom;
use crate::value::{StringId, Value};

impl StringArena {
    /// Returns the atom of a string that has been a key before.
    #[inline]
    pub(crate) fn key_atom(&self, id: StringId) -> Option<Atom> {
        match Atom::of_static(id) {
            None => self.get(id)?.atom(),
            known => known,
        }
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
}
