// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Interned property-key and identifier atoms.

use hashbrown::HashTable;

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

const FX_K: u64 = 0x517c_c1b7_2722_0a95;

#[inline]
fn mix_word(hash: u64, word: u64) -> u64 {
    (hash.rotate_left(5) ^ word).wrapping_mul(FX_K)
}

#[inline]
fn hash_bytes(bytes: &[u8]) -> u64 {
    let len = bytes.len();
    let mut hash = len as u64;
    let mut i = 0usize;
    while i + 8 <= len {
        let Ok(chunk) = <[u8; 8]>::try_from(&bytes[i..i + 8]) else {
            break;
        };
        hash = mix_word(hash, u64::from_le_bytes(chunk));
        i += 8;
    }
    let tail = match &bytes[i..] {
        [] => 0u64,
        [a] => u64::from(*a),
        [a, b] => u64::from(*a) | (u64::from(*b) << 8),
        [a, b, c] => u64::from(*a) | (u64::from(*b) << 8) | (u64::from(*c) << 16),
        [a, b, c, d] => {
            u64::from(*a) | (u64::from(*b) << 8) | (u64::from(*c) << 16) | (u64::from(*d) << 24)
        }
        [a, b, c, d, e] => {
            u64::from(*a)
                | (u64::from(*b) << 8)
                | (u64::from(*c) << 16)
                | (u64::from(*d) << 24)
                | (u64::from(*e) << 32)
        }
        [a, b, c, d, e, f] => {
            u64::from(*a)
                | (u64::from(*b) << 8)
                | (u64::from(*c) << 16)
                | (u64::from(*d) << 24)
                | (u64::from(*e) << 32)
                | (u64::from(*f) << 40)
        }
        [a, b, c, d, e, f, g] => {
            u64::from(*a)
                | (u64::from(*b) << 8)
                | (u64::from(*c) << 16)
                | (u64::from(*d) << 24)
                | (u64::from(*e) << 32)
                | (u64::from(*f) << 40)
                | (u64::from(*g) << 48)
        }
        [a, b, c, d, e, f, g, h] => u64::from_le_bytes([*a, *b, *c, *d, *e, *f, *g, *h]),
        _ => 0,
    };
    if !bytes[i..].is_empty() {
        hash = mix_word(hash, tail);
    }
    hash ^ (hash >> 32)
}

#[inline]
fn bytes_equal(a: &[u8], b: &[u8]) -> bool {
    a == b
}

#[inline]
fn entry_bytes<'a>(buf: &'a str, offsets: &[(u32, u32)], id: u32) -> &'a [u8] {
    let (offset, len) = offsets[id as usize];
    let start = offset as usize;
    &buf.as_bytes()[start..start + len as usize]
}

#[inline]
fn hash_entry(buf: &str, offsets: &[(u32, u32)], id: u32) -> u64 {
    hash_bytes(entry_bytes(buf, offsets, id))
}

/// String interner shared by the parser, compiler, and VM.
#[derive(Clone, Default, Debug)]
pub struct AtomTable {
    buf: String,
    offsets: Vec<(u32, u32)>,
    table: HashTable<u32>,
}

impl AtomTable {
    /// Creates an empty interning table.
    pub fn new() -> Self {
        Self::default()
    }

    /// Reserves room for roughly `additional` more atoms before parsing.
    pub(crate) fn reserve(&mut self, additional: usize) {
        let extra = additional.min(4096);
        if extra == 0 {
            return;
        }
        let Self {
            buf,
            offsets,
            table,
        } = self;
        offsets.reserve(extra);
        buf.reserve(extra.saturating_mul(8));
        table.reserve(extra, |&id| hash_entry(buf, offsets, id));
    }

    /// Interns a UTF-8 string and returns its stable `Atom`.
    pub fn intern(&mut self, s: &str) -> Atom {
        let bytes = s.as_bytes();
        let hash = hash_bytes(bytes);
        let Self {
            buf,
            offsets,
            table,
        } = self;
        if let Some(&id) = table.find(hash, |&id| {
            let (offset, len) = offsets[id as usize];
            let start = offset as usize;
            bytes_equal(&buf.as_bytes()[start..start + len as usize], bytes)
        }) {
            return Atom(id);
        }
        let id = offsets.len() as u32;
        let offset = buf.len() as u32;
        buf.push_str(s);
        offsets.push((offset, bytes.len() as u32));
        table.insert_unique(hash, id, |&existing| hash_entry(buf, offsets, existing));
        Atom(id)
    }

    /// Resolves an `Atom` back to its UTF-8 text.
    #[inline]
    pub fn resolve(&self, atom: Atom) -> Option<&str> {
        if atom.is_symbol() || atom.is_invalid() {
            return None;
        }
        let (offset, len) = *self.offsets.get(atom.0 as usize)?;
        let start = offset as usize;
        self.buf.get(start..start + len as usize)
    }

    /// Returns the number of interned atoms.
    #[inline]
    pub fn len(&self) -> usize {
        self.offsets.len()
    }

    /// Returns `true` when no atoms have been interned.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.offsets.is_empty()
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
    fn intern_handles_empty_unicode_and_long_keys() {
        let mut table = AtomTable::new();
        let empty = table.intern("");
        let unicode = table.intern("λ取值");
        let long = table.intern(&"ident".repeat(64));
        assert_ne!(empty, unicode);
        assert_ne!(unicode, long);
        assert_eq!(table.resolve(empty), Some(""));
        assert_eq!(table.resolve(unicode), Some("λ取值"));
        assert_eq!(table.resolve(long), Some("ident".repeat(64).as_str()));
        assert_eq!(table.intern("λ取值"), unicode);
        assert_eq!(table.intern(""), empty);
        assert_eq!(table.len(), 3);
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
