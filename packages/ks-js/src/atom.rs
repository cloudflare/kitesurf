// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Interned property-key and identifier atoms.

use hashbrown::HashMap;
use rustc_hash::FxBuildHasher;

use crate::value::SymbolId;

/// Compact interned identifier or property key.
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub struct Atom(pub u32);

impl Atom {
    /// Sentinel for an absent atom.
    pub const INVALID: Self = Self(u32::MAX);
    /// Bit marking a symbol-keyed atom; bit 31 clear means a string atom.
    pub const SYMBOL_BIT: u32 = 1 << 31;

    /// Returns the raw numeric identifier.
    #[inline]
    pub const fn as_u32(self) -> u32 {
        self.0
    }

    /// Returns `true` for an absent atom.
    #[inline]
    pub const fn is_invalid(self) -> bool {
        self.0 == Self::INVALID.0
    }

    /// Returns `true` when this atom keys a symbol property.
    #[inline]
    pub const fn is_symbol(self) -> bool {
        self.0 & Self::SYMBOL_BIT != 0
    }

    /// Returns `true` when this atom keys a string property.
    #[inline]
    pub const fn is_string(self) -> bool {
        !self.is_symbol() && !self.is_invalid()
    }

    /// Builds a symbol-keyed atom from a symbol handle.
    #[inline]
    pub const fn from_symbol(symbol: SymbolId) -> Self {
        Self(symbol.0 | Self::SYMBOL_BIT)
    }

    /// Extracts the symbol handle from a symbol-keyed atom.
    #[inline]
    pub const fn symbol_id(self) -> Option<SymbolId> {
        if self.is_symbol() {
            Some(SymbolId(self.0 & !Self::SYMBOL_BIT))
        } else {
            None
        }
    }
}

/// String interner shared by the parser, compiler, and VM.
#[derive(Clone, Default, Debug)]
pub struct AtomTable {
    entries: Vec<Box<str>>,
    lookup: HashMap<Box<str>, Atom, FxBuildHasher>,
}

impl AtomTable {
    /// Creates an empty interning table.
    pub fn new() -> Self {
        Self::default()
    }

    /// Interns a UTF-8 string and returns its stable `Atom`.
    pub fn intern(&mut self, s: &str) -> Atom {
        if let Some(&atom) = self.lookup.get(s) {
            return atom;
        }
        let id = Atom(self.entries.len() as u32);
        let boxed: Box<str> = s.into();
        self.entries.push(boxed.clone());
        self.lookup.insert(boxed, id);
        id
    }

    /// Resolves an `Atom` back to its UTF-8 text.
    #[inline]
    pub fn resolve(&self, atom: Atom) -> Option<&str> {
        if atom.is_symbol() || atom.is_invalid() {
            return None;
        }
        self.entries.get(atom.0 as usize).map(Box::as_ref)
    }

    /// Returns the number of interned atoms.
    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` when no atoms have been interned.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intern_resolve_and_dedup_roundtrip() {
        let mut table = AtomTable::new();
        assert!(table.is_empty());
        let length = table.intern("length");
        let same = table.intern("length");
        let other = table.intern("constructor");
        assert_eq!(length, same);
        assert_ne!(length, other);
        assert_eq!(table.len(), 2);
        assert_eq!(table.resolve(length), Some("length"));
        assert_eq!(table.resolve(other), Some("constructor"));
        assert_eq!(table.resolve(Atom::INVALID), None);
        assert_eq!(table.resolve(Atom(99)), None);
    }

    #[test]
    fn symbol_atoms_use_the_top_bit_and_never_resolve_as_strings() {
        let symbol_atom = Atom::from_symbol(SymbolId(7));
        assert!(symbol_atom.is_symbol());
        assert!(!symbol_atom.is_string());
        assert_eq!(symbol_atom.symbol_id(), Some(SymbolId(7)));
        assert_ne!(symbol_atom, Atom(7));
        let table = AtomTable::new();
        assert_eq!(table.resolve(symbol_atom), None);
        assert_eq!(Atom(3).symbol_id(), None);
        assert!(Atom::INVALID.is_invalid());
    }
}
