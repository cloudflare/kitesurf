// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Chunked byte storage for young Latin-1 strings.
//! Bump allocation avoids a heap block per short string and evacuates survivors in place.

use alloc::boxed::Box;
use alloc::vec::Vec;

use super::ascii::{JsStringData, SHORT};
use super::{DYNAMIC_ID_OFFSET, STATIC_LATIN1, STATIC_LAST_ID, StringArena};
use crate::heap::Arena;
use crate::value::StringId;

pub(crate) const NURSERY_PARENT: StringId = StringId(3);
pub(super) const MAX_LEN: usize = 256;
const CHUNK_SHIFT: u32 = 14;
const CHUNK_CAP: usize = 1 << CHUNK_SHIFT;
const CHUNK_MASK: u32 = (CHUNK_CAP as u32) - 1;
const MAX_CHUNKS: usize = 128;
const KEEP_CHUNKS: usize = 1;

#[derive(Clone, Debug, Default)]
pub(crate) struct StringNursery {
    chunks: Vec<Box<[u8]>>,
    active: usize,
    pos: usize,
    live: bool,
}

impl StringNursery {
    pub(super) fn is_live(&self) -> bool {
        self.live
    }

    pub(super) fn bytes(&self, start: u32, len: u32) -> Option<&[u8]> {
        let chunk = (start >> CHUNK_SHIFT) as usize;
        let off = (start & CHUNK_MASK) as usize;
        let end = off.checked_add(len as usize)?;
        self.chunks.get(chunk)?.get(off..end)
    }

    pub(super) fn reserve_mut(&mut self, need: usize) -> Option<(u32, &mut [u8])> {
        if need > CHUNK_CAP {
            return None;
        }
        if (self.active >= self.chunks.len() || self.pos + need > CHUNK_CAP)
            && !self.advance_chunk()
        {
            return None;
        }
        let start = ((self.active as u32) << CHUNK_SHIFT) | (self.pos as u32);
        let dst = &mut self.chunks[self.active][self.pos..self.pos + need];
        Some((start, dst))
    }

    #[cold]
    #[inline(never)]
    fn advance_chunk(&mut self) -> bool {
        let next = if self.active >= self.chunks.len() {
            self.chunks.len()
        } else {
            self.active + 1
        };
        if next >= MAX_CHUNKS {
            return false;
        }
        if next == self.chunks.len() {
            let mut chunk = Vec::new();
            if chunk.try_reserve_exact(CHUNK_CAP).is_err() {
                return false;
            }
            chunk.resize(CHUNK_CAP, 0);
            self.chunks.push(chunk.into_boxed_slice());
        }
        self.active = next;
        self.pos = 0;
        true
    }

    pub(super) fn commit(&mut self, written: usize) {
        self.pos += written;
        self.live = true;
    }

    pub(super) fn reset_young(&mut self) {
        self.chunks.truncate(KEEP_CHUNKS);
        self.active = 0;
        self.pos = 0;
        self.live = false;
    }
}

pub(crate) fn fill_repeated(dst: &mut [u8], pattern: &[u8]) {
    if dst.is_empty() || pattern.is_empty() {
        return;
    }
    if pattern.len() == 1 {
        dst.fill(pattern[0]);
        return;
    }
    if pattern.len() == 2 {
        let p2 = u16::from_ne_bytes([pattern[0], pattern[1]]);
        let p8 = (u64::from(p2) * 0x0001_0001_0001_0001).to_ne_bytes();
        let mut chunks = dst.chunks_exact_mut(8);
        for chunk in &mut chunks {
            chunk.copy_from_slice(&p8);
        }
        for (index, byte) in chunks.into_remainder().iter_mut().enumerate() {
            *byte = pattern[index & 1];
        }
        return;
    }
    let first = dst.len().min(pattern.len());
    dst[..first].copy_from_slice(&pattern[..first]);
    let mut filled = first;
    while filled < dst.len() {
        let take = filled.min(dst.len() - filled);
        dst.copy_within(..take, filled);
        filled += take;
    }
}

fn flat_dynamic_bytes(dynamic: &Arena<JsStringData>, id: StringId) -> Option<(&[u8], bool)> {
    if !id.is_gc_managed() {
        if id.0 == 0 {
            return Some((&[], true));
        }
        if id.0 <= STATIC_LAST_ID {
            let index = (id.0 - 1) as usize;
            return Some((&STATIC_LATIN1[index..=index], true));
        }
        return None;
    }
    let raw = id.0 - DYNAMIC_ID_OFFSET;
    let data = dynamic.get_raw(raw)?;
    match data {
        JsStringData::AsciiShort { hi, bytes, .. } => {
            let len = usize::from(*hi >> 4);
            Some((bytes.get(..len)?, true))
        }
        JsStringData::AsciiLong { text, .. } => Some((text.as_bytes(), true)),
        JsStringData::Latin1 { bytes, .. } => Some((bytes, data.is_ascii())),
        _ => None,
    }
}

impl StringArena {
    pub(crate) fn nursery_bytes(&self, start: u32, len: u32) -> Option<&[u8]> {
        self.nursery.as_deref()?.bytes(start, len)
    }

    pub(super) fn nursery_slice(
        &self,
        start: u32,
        len: u32,
        begin: usize,
        end: usize,
    ) -> Option<JsStringData> {
        let bytes = self.nursery_bytes(start, len)?.get(begin..end)?;
        Some(super::build::latin1_kind(bytes.to_vec()))
    }

    pub(super) fn append_nursery(
        &self,
        out: &mut Vec<u16>,
        start: u32,
        len: u32,
        slice_start: u32,
        slice_len: u32,
    ) {
        if let Some(bytes) = self.nursery_bytes(start, len) {
            out.extend(
                super::clip(bytes, slice_start, slice_len)
                    .iter()
                    .map(|&b| u16::from(b)),
            );
        }
    }

    /// Allocates a `NURSERY_PARENT` slice slot without fallback or child checks.
    /// Callers guarantee `self.unswept.is_none()`, so direct arena insertion is safe.
    #[inline]
    pub(super) fn alloc_nursery_slice(&mut self, start: u32, len: u32, ascii: bool) -> StringId {
        debug_assert!(self.unswept.is_none());
        let data = JsStringData::slice(NURSERY_PARENT, start, len, ascii, false);
        let raw = self.dynamic.alloc_raw_with_bytes(data, len as usize);
        self.set_compound_bit(raw, false);
        if self.dynamic.has_grown() {
            self.call_limit = 0;
        }
        Self::id_from_raw(raw)
    }

    pub(super) fn alloc_nursery_or_latin1(&mut self, bytes: &[u8], ascii: bool) -> StringId {
        if self.unswept.is_none() && bytes.len() > SHORT && bytes.len() <= MAX_LEN {
            let placed = {
                let slot = self.nursery.get_or_insert_with(Box::default);
                if let Some((start, dst)) = slot.reserve_mut(bytes.len()) {
                    dst.copy_from_slice(bytes);
                    slot.commit(bytes.len());
                    Some(start)
                } else {
                    None
                }
            };
            if let Some(start) = placed {
                return self.alloc_nursery_slice(start, bytes.len() as u32, ascii);
            }
        }
        self.alloc_data(JsStringData::latin1(
            bytes.to_vec().into_boxed_slice(),
            ascii,
        ))
    }

    pub(crate) fn repeat_latin1_nursery(
        &mut self,
        id: StringId,
        total: usize,
        is_ascii: bool,
    ) -> Option<StringId> {
        if self.unswept.is_some() || total <= SHORT || total > MAX_LEN {
            return None;
        }
        let mut flat_start = None;
        {
            let Self {
                dynamic, nursery, ..
            } = self;
            if let Some((bytes, _)) = flat_dynamic_bytes(dynamic, id) {
                if bytes.is_empty() {
                    return None;
                }
                let slot = nursery.get_or_insert_with(Box::default);
                let (start, dst) = slot.reserve_mut(total)?;
                fill_repeated(dst, bytes);
                slot.commit(total);
                flat_start = Some(start);
            }
        }
        if let Some(start) = flat_start {
            return Some(self.alloc_nursery_slice(start, total as u32, is_ascii));
        }
        if !matches!(self.get(id), Some(JsStringData::Slice { .. })) {
            return None;
        }
        let Some(super::text::Text::Latin1(bytes)) = self.text(id) else {
            return None;
        };
        let pat_len = bytes.len();
        if pat_len == 0 || pat_len > MAX_LEN / 2 {
            return None;
        }
        let mut pat = [0u8; MAX_LEN / 2];
        pat[..pat_len].copy_from_slice(bytes);
        let start = {
            let slot = self.nursery.get_or_insert_with(Box::default);
            let (start, dst) = slot.reserve_mut(total)?;
            fill_repeated(dst, &pat[..pat_len]);
            slot.commit(total);
            start
        };
        Some(self.alloc_nursery_slice(start, total as u32, is_ascii))
    }

    pub(crate) fn pad_start_latin1_nursery(
        &mut self,
        id: StringId,
        fill_id: StringId,
        target: usize,
        both_ascii: bool,
    ) -> Option<StringId> {
        if self.unswept.is_some() || target <= SHORT || target > MAX_LEN {
            return None;
        }
        let start = {
            let Self {
                dynamic, nursery, ..
            } = self;
            let (text, _) = flat_dynamic_bytes(dynamic, id)?;
            let (fill, _) = flat_dynamic_bytes(dynamic, fill_id)?;
            if fill.is_empty() || text.len() > target {
                return None;
            }
            let need = target - text.len();
            let slot = nursery.get_or_insert_with(Box::default);
            let (start, dst) = slot.reserve_mut(target)?;
            fill_repeated(&mut dst[..need], fill);
            dst[need..target].copy_from_slice(text);
            slot.commit(target);
            start
        };
        Some(self.alloc_nursery_slice(start, target as u32, both_ascii))
    }

    pub(crate) fn concat3_flat(
        &mut self,
        a: StringId,
        b: StringId,
        c: StringId,
    ) -> Option<StringId> {
        let flat = {
            let dynamic = &self.dynamic;
            match (
                flat_dynamic_bytes(dynamic, a),
                flat_dynamic_bytes(dynamic, b),
                flat_dynamic_bytes(dynamic, c),
            ) {
                (Some((ab, aa)), Some((bb, ba)), Some((cb, ca))) => {
                    let total = ab.len().checked_add(bb.len())?.checked_add(cb.len())?;
                    Some((total, aa && ba && ca))
                }
                _ => None,
            }
        };
        if let Some((total, ascii)) = flat {
            if total > self.max_string_units() as usize {
                return None;
            }
            if total <= SHORT {
                if total == 0 {
                    return Some(StringId::EMPTY);
                }
                if total == 1 {
                    let byte = {
                        let dynamic = &self.dynamic;
                        let (ab, _) = flat_dynamic_bytes(dynamic, a)?;
                        let (bb, _) = flat_dynamic_bytes(dynamic, b)?;
                        let (cb, _) = flat_dynamic_bytes(dynamic, c)?;
                        if let Some(&byte) = ab.first() {
                            byte
                        } else if let Some(&byte) = bb.first() {
                            byte
                        } else {
                            *cb.first()?
                        }
                    };
                    return Some(if byte < 128 {
                        StringId(u32::from(byte) + 1)
                    } else {
                        self.intern_latin1(&[byte])
                    });
                }
                if !ascii {
                    return None;
                }
                let mut buf = [0u8; SHORT];
                {
                    let dynamic = &self.dynamic;
                    let (ab, _) = flat_dynamic_bytes(dynamic, a)?;
                    let (bb, _) = flat_dynamic_bytes(dynamic, b)?;
                    let (cb, _) = flat_dynamic_bytes(dynamic, c)?;
                    let mut pos = 0;
                    for bytes in [ab, bb, cb] {
                        let end = pos + bytes.len();
                        buf[pos..end].copy_from_slice(bytes);
                        pos = end;
                    }
                }
                return Some(self.finish_short_buf(&buf, total));
            }
        }
        if b.is_gc_managed() || b == StringId::EMPTY || c.is_gc_managed() || c == StringId::EMPTY {
            return None;
        }
        let a_len = self.len(a);
        if a_len == 0 {
            return None;
        }
        let total = a_len.checked_add(2)?;
        if total > self.max_string_units() || total <= SHORT as u32 {
            return None;
        }
        let tail = self.intern_pair_bytes((b.0 - 1) as u8, (c.0 - 1) as u8);
        let a_ascii = self.is_ascii(a);
        let a_wide = self.is_utf16(a);
        let data = JsStringData::rope(a, tail, total, a_ascii, a_wide);
        Some(self.alloc_data(data))
    }

    #[inline]
    pub(super) fn promote_nursery_with_hash(&mut self, id: StringId, seed: u64) -> Option<u32> {
        let raw = Self::raw(id)?;
        let (hi, lo, start, len) = match self.dynamic.get_raw(raw)? {
            JsStringData::Slice {
                hi,
                lo,
                parent,
                start,
                len,
            } if *parent == NURSERY_PARENT => (*hi, *lo, *start, *len),
            _ => return None,
        };
        let bytes = self.nursery_bytes(start, len)?;
        let hash = super::hash_latin1_seeded(seed, bytes);
        let owned = bytes.to_vec().into_boxed_slice();
        let slot = self.dynamic.slot_mut(raw)?;
        *slot = JsStringData::latin1_with_header(hi, lo, owned);
        slot.set_hash(hash);
        Some(hash)
    }

    #[cold]
    #[inline(never)]
    pub(super) fn evacuate_nursery(&mut self, full: bool) {
        if !self.nursery.as_deref().is_some_and(StringNursery::is_live) {
            if full {
                self.nursery = None;
            }
            return;
        }
        let Some(nursery) = self.nursery.take() else {
            return;
        };
        self.dynamic.evacuate_live_candidates(full, |data| {
            let slice = match &*data {
                JsStringData::Slice {
                    hi,
                    lo,
                    parent,
                    start,
                    len,
                } if *parent == NURSERY_PARENT => Some((*hi, *lo, *start, *len)),
                _ => None,
            };
            if let Some((hi, lo, start, len)) = slice {
                let bytes = nursery.bytes(start, len).unwrap_or(&[]);
                *data = JsStringData::latin1_with_header(hi, lo, bytes.to_vec().into_boxed_slice());
            }
        });
        if !full {
            let mut nursery = nursery;
            nursery.reset_young();
            self.nursery = Some(nursery);
        }
    }
}
