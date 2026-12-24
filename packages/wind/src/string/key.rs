// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Strings remember the atom they had as a property key. Scripts look up the same few strings
//! again and again, and finding an atom means reading the whole text twice.

use super::{JsStringData, StringArena, StringKind};
use crate::atom::Atom;
use crate::value::{StringId, Value};

/// Whether a string is all ASCII, whether a rope has UTF-16 parts, and the atom if it has been a
/// key. No page has so many atoms that the top bits are needed for them.
#[derive(Clone, Copy, Debug)]
pub(super) struct Traits(u32);

const ASCII: u32 = 1 << 31;
const WIDE: u32 = 1 << 30;
const NO_ATOM: u32 = WIDE - 1;

impl Traits {
    pub(super) fn new(ascii: bool) -> Self {
        Self(NO_ATOM | if ascii { ASCII } else { 0 })
    }

    pub(super) fn is_ascii(self) -> bool {
        self.0 & ASCII != 0
    }

    pub(super) fn with_ascii(self, ascii: bool) -> Self {
        Self((self.0 & !ASCII) | if ascii { ASCII } else { 0 })
    }

    pub(super) fn is_wide(self) -> bool {
        self.0 & WIDE != 0
    }

    pub(super) fn with_wide(self, wide: bool) -> Self {
        Self((self.0 & !WIDE) | if wide { WIDE } else { 0 })
    }

    fn atom(self) -> Option<Atom> {
        let raw = self.0 & NO_ATOM;
        (raw != NO_ATOM).then_some(Atom(raw))
    }

    fn set_atom(&mut self, raw: u32) {
        self.0 = (self.0 & !NO_ATOM) | raw;
    }
}

impl StringArena {
    /// Returns the atom of a string that has been a key before.
    #[inline]
    pub(crate) fn key_atom(&self, id: StringId) -> Option<Atom> {
        match Atom::of_static(id) {
            None => self.get(id)?.traits.atom(),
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
            data.traits.set_atom(atom.as_u32());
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
        {
            let JsStringData { kind, traits, .. } = &mut *data;
            if let StringKind::Ascii(text) = kind {
                let (atom, result) = resolve(text.as_bytes());
                if let Some(atom) = atom
                    && atom.is_string()
                    && atom.as_u32() < NO_ATOM
                {
                    traits.set_atom(atom.as_u32());
                }
                return result;
            }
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
                data.traits.set_atom(NO_ATOM);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{JsStringData, StringKind};
    use super::*;

    #[test]
    fn remembering_a_key_takes_no_memory() {
        let before = size_of::<(u32, StringKind, bool)>();
        assert_eq!(size_of::<JsStringData>(), before);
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
