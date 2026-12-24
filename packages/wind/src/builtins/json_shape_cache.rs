// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Fixed-size shape prediction cache for repeated objects during `JSON.parse`.
//! Matches raw unescaped ASCII key slices directly against `AtomTable` entries.

use crate::atom::{Atom, AtomTable};
use crate::heap::SlabClass;
use crate::value::{ShapeId, Value};

pub(super) const MAX_CACHED_PROPS: usize = 8;
const BUCKETS: usize = 16;
const SLOTS: usize = BUCKETS * 2;
pub(super) const NO_HINT: u8 = u8::MAX;

#[derive(Clone, Copy)]
pub(super) struct ShapeHint {
    pub(super) shape: ShapeId,
    pub(super) slot: u8,
}

impl ShapeHint {
    pub(super) const NONE: Self = Self {
        shape: ShapeId::EMPTY,
        slot: NO_HINT,
    };

    #[inline]
    pub(super) const fn new(shape: ShapeId, slot: u8) -> Self {
        Self { shape, slot }
    }
}

#[derive(Clone, Copy)]
struct CachedShape {
    shape: ShapeId,
    class: SlabClass,
    count: u8,
    atoms: [Atom; MAX_CACHED_PROPS],
}

pub(super) struct ShapeCache {
    slots: [Option<CachedShape>; SLOTS],
}

impl ShapeCache {
    pub(super) fn new() -> Self {
        Self {
            slots: [None; SLOTS],
        }
    }

    #[inline]
    pub(super) fn header_of(&self, slot_idx: u8, expected: ShapeId) -> Option<(usize, SlabClass)> {
        let entry = (*self.slots.get(usize::from(slot_idx))?)?;
        (entry.shape == expected && entry.shape.is_dynamic())
            .then_some((usize::from(entry.count), entry.class))
    }

    #[inline]
    pub(super) fn atom_at(&self, slot_idx: u8, expected: ShapeId, index: usize) -> Option<Atom> {
        let entry = (*self.slots.get(usize::from(slot_idx))?)?;
        (entry.shape == expected && entry.shape.is_dynamic() && index < usize::from(entry.count))
            .then_some(entry.atoms[index])
    }

    pub(super) fn lookup_after_first(
        &self,
        first: Atom,
        atoms: &AtomTable,
        bytes: &[u8],
        pos: usize,
    ) -> Option<(u8, ShapeId)> {
        let bucket = ((first.as_u32() as usize) & (BUCKETS - 1)) * 2;
        for offset in 0..2 {
            let slot_idx = bucket + offset;
            let Some(entry) = self.slots[slot_idx] else {
                continue;
            };
            if entry.count >= 2
                && entry.shape.is_dynamic()
                && entry.atoms[0] == first
                && key_matches_at(atoms, entry.atoms[1], bytes, pos).is_some()
            {
                return Some((slot_idx as u8, entry.shape));
            }
        }
        None
    }

    pub(super) fn record(
        &mut self,
        shape: ShapeId,
        class: SlabClass,
        entries: &[(Atom, Value)],
        atoms: &AtomTable,
    ) -> ShapeHint {
        let count = entries.len();
        if !shape.is_dynamic() || count == 0 || count > MAX_CACHED_PROPS {
            return ShapeHint::NONE;
        }
        let first = entries[0].0;
        let bucket = ((first.as_u32() as usize) & (BUCKETS - 1)) * 2;
        for offset in 0..2 {
            let slot_idx = bucket + offset;
            if self.slots[slot_idx].is_some_and(|entry| entry.shape == shape) {
                return ShapeHint::new(shape, slot_idx as u8);
            }
        }
        let mut cached_atoms = [Atom::INVALID; MAX_CACHED_PROPS];
        for (dst, &(atom, _)) in cached_atoms.iter_mut().zip(entries) {
            let Some(text) = atoms.resolve(atom) else {
                return ShapeHint::NONE;
            };
            if !is_plain_ascii_key(text) {
                return ShapeHint::NONE;
            }
            *dst = atom;
        }
        let entry = CachedShape {
            shape,
            class,
            count: count as u8,
            atoms: cached_atoms,
        };
        let slot_idx = if self.slots[bucket].is_none() {
            bucket
        } else if self.slots[bucket + 1].is_none() {
            bucket + 1
        } else {
            self.slots[bucket + 1] = self.slots[bucket];
            bucket
        };
        self.slots[slot_idx] = Some(entry);
        ShapeHint::new(shape, slot_idx as u8)
    }
}

/// Checks whether `bytes[pos..]` holds the exact unescaped JSON string literal for `atom`.
/// Cached shapes store printable ASCII keys without quotes or backslashes, so a match is exact.
#[inline]
pub(super) fn key_matches_at(
    atoms: &AtomTable,
    atom: Atom,
    bytes: &[u8],
    pos: usize,
) -> Option<usize> {
    let key = atoms.resolve(atom)?.as_bytes();
    let end = pos.checked_add(1).and_then(|n| n.checked_add(key.len()))?;
    if bytes.get(pos) != Some(&b'"')
        || bytes.get(end) != Some(&b'"')
        || bytes.get(pos + 1..end) != Some(key)
    {
        return None;
    }
    Some(end + 1)
}

fn is_plain_ascii_key(text: &str) -> bool {
    text.bytes()
        .all(|byte| (0x20..0x80).contains(&byte) && byte != b'"' && byte != b'\\')
}
