// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Interned property-key and identifier atoms.

use hashbrown::HashMap;
use rustc_hash::FxBuildHasher;

/// Compact interned identifier or property key.
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub struct Atom(pub u32);

impl Atom {
    /// Sentinel for an absent atom.
    pub const INVALID: Self = Self(u32::MAX);

    /// Returns the raw numeric identifier.
    #[inline]
    pub const fn as_u32(self) -> u32 {
        self.0
    }
}

/// String interner shared by the parser, compiler, and VM.
#[derive(Default, Debug)]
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
