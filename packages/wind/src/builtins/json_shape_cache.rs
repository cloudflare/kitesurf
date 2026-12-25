// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Fixed-size shape prediction cache for repeated objects during `JSON.parse`.
//! Matches raw unescaped ASCII key slices directly against `AtomTable` entries.

use crate::atom::{Atom, AtomTable};
use crate::heap::SlabClass;
use crate::value::{ShapeId, Value};

pub(crate) const MAX_CACHED_PROPS: usize = 8;
const BUCKETS: usize = 32;
const SLOTS: usize = BUCKETS * 2;
pub(crate) const NO_HINT: u8 = u8::MAX;
const MAX_KEY_BYTES: usize = 128;

#[derive(Clone, Copy)]
pub(crate) struct ShapeHint {
    pub(crate) shape: ShapeId,
    pub(crate) slot: u8,
}

impl ShapeHint {
    pub(crate) const NONE: Self = Self {
        shape: ShapeId::EMPTY,
        slot: NO_HINT,
    };

    #[inline]
    pub(crate) const fn new(shape: ShapeId, slot: u8) -> Self {
        Self { shape, slot }
    }
}

#[derive(Clone)]
pub(super) struct CachedShape {
    pub(super) shape: ShapeId,
    pub(super) class: SlabClass,
    pub(super) count: u8,
    pub(super) has_proto: bool,
    extended: ShapeHint,
    ident_mask: u8,
    pub(super) first_atom: Atom,
    offsets: [(u8, u8); MAX_CACHED_PROPS],
    pub(super) child_hints: [ShapeHint; MAX_CACHED_PROPS],
    key_bytes: [u8; MAX_KEY_BYTES],
}

#[derive(Clone)]
pub(crate) struct ShapeCache {
    slots: [Option<CachedShape>; SLOTS],
    pub(crate) last_root: ShapeHint,
}

impl ShapeCache {
    pub(crate) fn new() -> Self {
        Self {
            slots: core::array::from_fn(|_| None),
            last_root: ShapeHint::NONE,
        }
    }

    #[inline]
    pub(crate) fn header_meta(
        &self,
        slot_idx: u8,
        expected: ShapeId,
    ) -> Option<(usize, SlabClass, bool)> {
        let entry = self.slots.get(usize::from(slot_idx))?.as_ref()?;
        (entry.shape == expected && entry.shape.is_dynamic()).then_some((
            usize::from(entry.count),
            entry.class,
            entry.has_proto,
        ))
    }

    #[inline]
    pub(crate) fn extended_hint(&self, slot_idx: u8, expected: ShapeId) -> ShapeHint {
        self.slots
            .get(usize::from(slot_idx))
            .and_then(|slot| slot.as_ref())
            .filter(|entry| entry.shape == expected && entry.shape.is_dynamic())
            .map_or(ShapeHint::NONE, |entry| entry.extended)
    }

    pub(crate) fn set_extended_hint(&mut self, slot_idx: u8, expected: ShapeId, hint: ShapeHint) {
        if let Some(Some(entry)) = self.slots.get_mut(usize::from(slot_idx))
            && entry.shape == expected
            && entry.shape.is_dynamic()
        {
            entry.extended = hint;
        }
    }

    #[inline]
    pub(crate) fn child_hint(&self, slot_idx: u8, expected: ShapeId, index: usize) -> ShapeHint {
        self.slots
            .get(usize::from(slot_idx))
            .and_then(|slot| slot.as_ref())
            .filter(|entry| {
                entry.shape == expected
                    && entry.shape.is_dynamic()
                    && index < usize::from(entry.count)
            })
            .map_or(ShapeHint::NONE, |entry| entry.child_hints[index])
    }

    pub(crate) fn set_child_hint(
        &mut self,
        slot_idx: u8,
        expected: ShapeId,
        index: usize,
        hint: ShapeHint,
    ) {
        if let Some(Some(entry)) = self.slots.get_mut(usize::from(slot_idx))
            && entry.shape == expected
            && entry.shape.is_dynamic()
            && index < usize::from(entry.count)
        {
            entry.child_hints[index] = hint;
        }
    }

    #[inline]
    pub(super) fn match_key_at(
        &self,
        slot_idx: u8,
        expected: ShapeId,
        index: usize,
        bytes: &[u8],
        pos: usize,
    ) -> KeyMatch {
        let Some(entry) = self
            .slots
            .get(usize::from(slot_idx))
            .and_then(|slot| slot.as_ref())
        else {
            return KeyMatch::Miss;
        };
        if entry.shape != expected || index >= usize::from(entry.count) {
            return KeyMatch::Miss;
        }
        let key_colon = key_colon(entry, index);
        let len = key_colon.len();
        if let Some(slice) = bytes.get(pos..pos + len)
            && fast_bytes_eq(slice, key_colon)
        {
            return KeyMatch::Colon(pos + len);
        }
        if let Some(slice) = bytes.get(pos..pos + len - 1)
            && fast_bytes_eq(slice, &key_colon[..len - 1])
        {
            return KeyMatch::KeyOnly(pos + len - 1);
        }
        KeyMatch::Miss
    }

    pub(crate) fn match_js_key_at(
        &self,
        slot_idx: u8,
        expected: ShapeId,
        index: usize,
        bytes: &[u8],
        pos: usize,
    ) -> KeyMatch {
        let Some(entry) = self
            .slots
            .get(usize::from(slot_idx))
            .and_then(|slot| slot.as_ref())
        else {
            return KeyMatch::Miss;
        };
        if entry.shape != expected || index >= usize::from(entry.count) {
            return KeyMatch::Miss;
        }
        let key_colon = key_colon(entry, index);
        let len = key_colon.len();
        let raw = &key_colon[1..len - 2];
        match bytes.get(pos) {
            Some(&b'"') => {
                if let Some(slice) = bytes.get(pos..pos + len)
                    && fast_bytes_eq(slice, key_colon)
                {
                    return KeyMatch::Colon(pos + len);
                }
                if let Some(slice) = bytes.get(pos..pos + len - 1)
                    && fast_bytes_eq(slice, &key_colon[..len - 1])
                {
                    return KeyMatch::KeyOnly(pos + len - 1);
                }
                KeyMatch::Miss
            }
            Some(&b'\'') => {
                let start = pos + 1;
                if bytes.get(start..start + raw.len()) != Some(raw) {
                    return KeyMatch::Miss;
                }
                let after_raw = start + raw.len();
                if bytes.get(after_raw) != Some(&b'\'') {
                    return KeyMatch::Miss;
                }
                let after = after_raw + 1;
                if bytes.get(after) == Some(&b':') {
                    return KeyMatch::Colon(after + 1);
                }
                KeyMatch::KeyOnly(after)
            }
            _ => {
                if (entry.ident_mask & (1u8 << index)) == 0 {
                    return KeyMatch::Miss;
                }
                let Some(slice) = bytes.get(pos..pos + raw.len()) else {
                    return KeyMatch::Miss;
                };
                if !fast_bytes_eq(slice, raw) {
                    return KeyMatch::Miss;
                }
                let after = pos + raw.len();
                match bytes.get(after) {
                    Some(&b':') => KeyMatch::Colon(after + 1),
                    Some(&n)
                        if n < 0x80
                            && !(n.is_ascii_alphanumeric()
                                || n == b'_'
                                || n == b'$'
                                || n == b'\\') =>
                    {
                        KeyMatch::KeyOnly(after)
                    }
                    _ => KeyMatch::Miss,
                }
            }
        }
    }

    pub(super) fn lookup_after_first(
        &self,
        first: Atom,
        bytes: &[u8],
        pos: usize,
    ) -> Option<(u8, ShapeId)> {
        let bucket = ((first.as_u32() as usize) & (BUCKETS - 1)) * 2;
        for offset in 0..2 {
            let slot_idx = bucket + offset;
            let Some(entry) = self.slots[slot_idx].as_ref() else {
                continue;
            };
            if entry.count < 2 || !entry.shape.is_dynamic() || entry.first_atom != first {
                continue;
            }
            let key_colon = key_colon(entry, 1);
            let len = key_colon.len();
            let matched = bytes
                .get(pos..pos + len)
                .is_some_and(|slice| fast_bytes_eq(slice, key_colon));
            if matched {
                return Some((slot_idx as u8, entry.shape));
            }
        }
        None
    }

    pub(crate) fn record(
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
            if self.slots[slot_idx]
                .as_ref()
                .is_some_and(|entry| entry.shape == shape)
            {
                return ShapeHint::new(shape, slot_idx as u8);
            }
        }
        let mut cached = CachedShape {
            shape,
            class,
            count: count as u8,
            has_proto: false,
            extended: ShapeHint::NONE,
            ident_mask: 0,
            first_atom: first,
            offsets: [(0, 0); MAX_CACHED_PROPS],
            child_hints: [ShapeHint::NONE; MAX_CACHED_PROPS],
            key_bytes: [0; MAX_KEY_BYTES],
        };
        let mut used = 0usize;
        for (index, &(atom, _)) in entries.iter().enumerate() {
            let Some(text) = atoms.resolve(atom) else {
                return ShapeHint::NONE;
            };
            if !is_plain_ascii_key(text) {
                return ShapeHint::NONE;
            }
            let len = text.len() + 3;
            if used + len > MAX_KEY_BYTES {
                return ShapeHint::NONE;
            }
            cached.key_bytes[used] = b'"';
            let text_end = used + 1 + text.len();
            cached.key_bytes[used + 1..text_end].copy_from_slice(text.as_bytes());
            cached.key_bytes[text_end] = b'"';
            cached.key_bytes[text_end + 1] = b':';
            cached.offsets[index] = (used as u8, len as u8);
            cached.has_proto |= text == "__proto__";
            cached.ident_mask |= (is_ascii_ident(text.as_bytes()) as u8) << index;
            used += len;
        }
        let slot_idx = if self.slots[bucket].is_none() {
            bucket
        } else if self.slots[bucket + 1].is_none() {
            bucket + 1
        } else {
            self.slots.swap(bucket, bucket + 1);
            bucket
        };
        self.slots[slot_idx] = Some(cached);
        ShapeHint::new(shape, slot_idx as u8)
    }
}

pub(crate) enum KeyMatch {
    Colon(usize),
    KeyOnly(usize),
    Miss,
}

pub(super) enum CacheSlot<'b> {
    Owned(Option<Box<ShapeCache>>),
    Borrowed(&'b mut ShapeCache),
}

impl<'b> CacheSlot<'b> {
    pub(super) fn as_deref(&self) -> Option<&ShapeCache> {
        match self {
            Self::Owned(cache) => cache.as_deref(),
            Self::Borrowed(cache) => Some(&**cache),
        }
    }

    pub(super) fn as_deref_mut(&mut self) -> Option<&mut ShapeCache> {
        match self {
            Self::Owned(cache) => cache.as_deref_mut(),
            Self::Borrowed(cache) => Some(cache),
        }
    }

    pub(super) fn get_or_init(&mut self) -> &mut ShapeCache {
        match self {
            Self::Owned(cache) => &mut *cache.get_or_insert_with(|| Box::new(ShapeCache::new())),
            Self::Borrowed(cache) => cache,
        }
    }

    pub(super) fn is_persistent(&self) -> bool {
        matches!(self, Self::Borrowed(_))
    }
}

#[inline]
fn key_colon(entry: &CachedShape, index: usize) -> &[u8] {
    let (start, len) = entry.offsets[index];
    let start = usize::from(start);
    &entry.key_bytes[start..start + usize::from(len)]
}

#[inline]
fn fast_bytes_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    match a.len() {
        0..4 => a.iter().eq(b),
        4 => a.first_chunk::<4>() == b.first_chunk::<4>(),
        5..=8 => {
            a.first_chunk::<4>() == b.first_chunk::<4>()
                && a.last_chunk::<4>() == b.last_chunk::<4>()
        }
        9..=16 => {
            a.first_chunk::<8>() == b.first_chunk::<8>()
                && a.last_chunk::<8>() == b.last_chunk::<8>()
        }
        _ => {
            let (aw, _) = a.as_chunks::<8>();
            let (bw, _) = b.as_chunks::<8>();
            aw.iter().zip(bw).all(|(x, y)| x == y) && a.last_chunk::<8>() == b.last_chunk::<8>()
        }
    }
}

fn is_plain_ascii_key(text: &str) -> bool {
    text.bytes()
        .all(|byte| (0x20..0x80).contains(&byte) && byte != b'"' && byte != b'\\')
}

fn is_ascii_ident(bytes: &[u8]) -> bool {
    !bytes.is_empty()
        && (bytes[0].is_ascii_alphabetic() || bytes[0] == b'_' || bytes[0] == b'$')
        && bytes[1..]
            .iter()
            .all(|&c| c.is_ascii_alphanumeric() || c == b'_' || c == b'$')
}
