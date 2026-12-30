// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0
use alloc::borrow::Cow;
use core::cmp::Ordering;
use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use memchr::{memchr, memrchr};
use super::{JsStringData, MAX_STRING_UNITS, StringArena, invalid_string_length};
use crate::error::JsError;
use crate::value::StringId;
pub(crate) const WIDE_PARENT: StringId = StringId(2);
const BLOCK_SHIFT: u32 = 11;
const BLOCK_SIZE: usize = 1 << BLOCK_SHIFT;
const BLOCK_MASK: u32 = (BLOCK_SIZE as u32) - 1;
const WIDE_MIN_LEN: usize = BLOCK_SIZE * 2;
const WIDE_BIT: u32 = 1 << 31;
const MAX_WIDE_UNITS: usize = 1 << 30;
const HIGH_BITS: u64 = 0x8080_8080_8080_8080;
#[derive(Clone, Debug, Default)]
pub(crate) struct WideStore {
    pub(super) blocks: Vec<Option<WideBlocks>>,
    pub(super) free: Vec<u32>,
}
#[derive(Clone, Debug)]
pub(crate) struct WideBlocks {
    len: u32,
    blocks: Box<[u32]>,
    narrow: Box<[u8]>,
    wide: Box<[u16]>,
}
#[derive(Clone, Copy)]
pub(crate) enum WideChunk<'a> {
    Latin1(&'a [u8]),
    Utf16(&'a [u16]),
}
#[derive(Clone, Copy)]
pub(crate) struct WideSlice<'a> {
    blocks: &'a WideBlocks,
    start: u32,
    len: u32,
}
enum UnitsBuild {
    Latin1(Vec<u8>),
    Wide(WideBlocks),
    Utf16(Box<[u16]>),
}
fn chunk_is_latin1(chunk: &[u16]) -> bool {
    chunk.iter().fold(0u16, |acc, &unit| acc | unit) <= 0xFF
}
fn compact(len: usize, narrow_len: usize, wide_len: usize, num_blocks: usize) -> bool {
    let bytes = (narrow_len as u64)
        .saturating_add((wide_len as u64).saturating_mul(2))
        .saturating_add((num_blocks as u64).saturating_mul(4));
    bytes.saturating_mul(4) <= (len as u64).saturating_mul(6)
}
fn ascii_prefix_len(bytes: &[u8]) -> usize {
    let mut offset = 0usize;
    while offset + 8 <= bytes.len() {
        let word = u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap_or([0; 8]));
        if word & HIGH_BITS != 0 {
            break;
        }
        offset += 8;
    }
    bytes[offset..]
        .iter()
        .position(|&byte| byte >= 0x80)
        .map_or(bytes.len(), |index| offset + index)
}
struct StreamState {
    blocks: Vec<u32>,
    narrow: Vec<u8>,
    wide: Vec<u16>,
    start: usize,
    units: usize,
    wide_block: bool,
}
impl StreamState {
    fn close(&mut self) {
        let entry = if self.wide_block {
            WIDE_BIT | self.start as u32
        } else {
            self.start as u32
        };
        self.blocks.push(entry);
        self.units = 0;
        self.wide_block = false;
        self.start = self.narrow.len();
    }
    fn advance(&mut self, units: usize) {
        self.units += units;
        if self.units == BLOCK_SIZE {
            self.close();
        }
    }
    fn push_ascii(&mut self, bytes: &[u8]) {
        if self.wide_block {
            self.wide.extend(bytes.iter().map(|&byte| u16::from(byte)));
        } else {
            self.narrow.extend_from_slice(bytes);
        }
        self.advance(bytes.len());
    }
    fn push_unit(&mut self, unit: u16, promote: bool) {
        if promote && !self.wide_block {
            let wstart = self.wide.len();
            let promoted = &self.narrow[self.start..];
            self.wide
                .extend(promoted.iter().map(|&byte| u16::from(byte)));
            self.narrow.truncate(self.start);
            self.start = wstart;
            self.wide_block = true;
        }
        if self.wide_block {
            self.wide.push(unit);
        } else {
            self.narrow.push(unit as u8);
        }
        self.advance(1);
    }
}
#[cold]
#[inline(never)]
#[optimize(size)]
fn from_str_stream(text: &str) -> UnitsBuild {
    let bytes = text.as_bytes();
    let mut state = StreamState {
        blocks: Vec::with_capacity(text.len().div_ceil(BLOCK_SIZE)),
        narrow: Vec::with_capacity(text.len()),
        wide: Vec::new(),
        start: 0,
        units: 0,
        wide_block: false,
    };
    let mut pos = 0usize;
    while pos < bytes.len() {
        let end = (pos + BLOCK_SIZE - state.units).min(bytes.len());
        let run = ascii_prefix_len(&bytes[pos..end]);
        if run > 0 {
            state.push_ascii(&bytes[pos..pos + run]);
            pos += run;
            continue;
        }
        let Some(ch) = text[pos..].chars().next() else {
            break;
        };
        pos += ch.len_utf8();
        if ch as u32 <= 0xFF {
            state.push_unit(ch as u16, false);
            continue;
        }
        let mut pair = [0u16; 2];
        for unit in ch.encode_utf16(&mut pair).iter().copied() {
            state.push_unit(unit, true);
        }
    }
    if state.units > 0 {
        state.close();
    }
    finish_stream(state)
}
fn decode_utf8_at(bytes: &[u8], pos: usize) -> Option<(char, usize)> {
    let first = *bytes.get(pos)?;
    let width = match first {
        0x00..=0x7F => 1,
        0xC0..=0xDF => 2,
        0xE0..=0xEF => 3,
        _ => 4,
    };
    let slice = bytes.get(pos..pos + width)?;
    let ch = core::str::from_utf8(slice).ok()?.chars().next()?;
    Some((ch, width))
}
struct InPlaceState {
    blocks: Vec<u32>,
    buf: Vec<u8>,
    wide: Vec<u16>,
    write: usize,
    start: usize,
    units: usize,
    wide_block: bool,
}
impl InPlaceState {
    fn close(&mut self) {
        let entry = if self.wide_block {
            WIDE_BIT | self.start as u32
        } else {
            self.start as u32
        };
        self.blocks.push(entry);
        self.units = 0;
        self.wide_block = false;
        self.start = self.write;
    }
    fn advance(&mut self, units: usize) {
        self.units += units;
        if self.units == BLOCK_SIZE {
            self.close();
        }
    }
    fn push_ascii(&mut self, read_pos: usize, run: usize) {
        if self.wide_block {
            let src = &self.buf[read_pos..read_pos + run];
            self.wide.extend(src.iter().map(|&byte| u16::from(byte)));
        } else {
            if self.write != read_pos {
                self.buf.copy_within(read_pos..read_pos + run, self.write);
            }
            self.write += run;
        }
        self.advance(run);
    }
    fn push_unit(&mut self, unit: u16, promote: bool) {
        if promote && !self.wide_block {
            let wstart = self.wide.len();
            let promoted = &self.buf[self.start..self.write];
            self.wide
                .extend(promoted.iter().map(|&byte| u16::from(byte)));
            self.write = self.start;
            self.start = wstart;
            self.wide_block = true;
        }
        if self.wide_block {
            self.wide.push(unit);
        } else {
            self.buf[self.write] = unit as u8;
            self.write += 1;
        }
        self.advance(1);
    }
}
#[cold]
#[inline(never)]
#[optimize(size)]
fn from_string_stream(mut text: String) -> UnitsBuild {
    text.shrink_to_fit();
    let len = text.len();
    let mut state = InPlaceState {
        blocks: Vec::with_capacity(len.div_ceil(BLOCK_SIZE)),
        buf: text.into_bytes(),
        wide: Vec::new(),
        write: 0,
        start: 0,
        units: 0,
        wide_block: false,
    };
    let mut read_pos = 0usize;
    while read_pos < len {
        let end = (read_pos + BLOCK_SIZE - state.units).min(len);
        let run = ascii_prefix_len(&state.buf[read_pos..end]);
        if run > 0 {
            state.push_ascii(read_pos, run);
            read_pos += run;
            continue;
        }
        let Some((ch, width)) = decode_utf8_at(&state.buf, read_pos) else {
            break;
        };
        read_pos += width;
        if ch as u32 <= 0xFF {
            state.push_unit(ch as u16, false);
            continue;
        }
        let mut pair = [0u16; 2];
        for unit in ch.encode_utf16(&mut pair).iter().copied() {
            state.push_unit(unit, true);
        }
    }
    if state.units > 0 {
        state.close();
    }
    state.buf.truncate(state.write);
    finish_stream(StreamState {
        blocks: state.blocks,
        narrow: state.buf,
        wide: state.wide,
        start: state.start,
        units: state.units,
        wide_block: state.wide_block,
    })
}
#[cold]
#[inline(never)]
#[optimize(size)]
fn finish_stream(state: StreamState) -> UnitsBuild {
    let StreamState {
        blocks,
        narrow,
        wide,
        ..
    } = state;
    if wide.is_empty() {
        return UnitsBuild::Latin1(narrow);
    }
    let total = narrow.len() + wide.len();
    let fits = (WIDE_MIN_LEN..=MAX_WIDE_UNITS).contains(&total)
        && compact(total, narrow.len(), wide.len(), blocks.len());
    if !fits && narrow.is_empty() {
        return UnitsBuild::Utf16(wide.into_boxed_slice());
    }
    let wb = WideBlocks {
        len: total as u32,
        blocks: blocks.into_boxed_slice(),
        narrow: narrow.into_boxed_slice(),
        wide: wide.into_boxed_slice(),
    };
    if fits {
        return UnitsBuild::Wide(wb);
    }
    UnitsBuild::Utf16(wb.slice(0, total as u32).to_vec().into_boxed_slice())
}
fn try_narrow_latin1(units: &[u16]) -> Result<Vec<u8>, JsError> {
    Ok(units.iter().map(|&unit| unit as u8).collect())
}
fn try_into_boxed_u16(units: Cow<'_, [u16]>) -> Result<Box<[u16]>, JsError> {
    match units {
        Cow::Owned(vec) => Ok(vec.into_boxed_slice()),
        Cow::Borrowed(slice) => Ok(slice.to_vec().into_boxed_slice()),
    }
}
#[cold]
#[inline(never)]
#[optimize(size)]
fn try_classify_units(units: Cow<'_, [u16]>) -> Result<UnitsBuild, JsError> {
    if units.len() > MAX_STRING_UNITS as usize {
        return Err(invalid_string_length());
    }
    if !(WIDE_MIN_LEN..=MAX_WIDE_UNITS).contains(&units.len()) {
        return if units.iter().all(|&unit| unit <= 0xFF) {
            Ok(UnitsBuild::Latin1(try_narrow_latin1(&units)?))
        } else {
            Ok(UnitsBuild::Utf16(try_into_boxed_u16(units)?))
        };
    }
    let mut counts = (0usize, 0usize, 0usize);
    for chunk in units.chunks(BLOCK_SIZE) {
        counts.2 += 1;
        if chunk_is_latin1(chunk) {
            counts.0 += chunk.len();
        } else {
            counts.1 += chunk.len();
        }
    }
    let (narrow_len, wide_len, num_blocks) = counts;
    if wide_len == 0 {
        return Ok(UnitsBuild::Latin1(try_narrow_latin1(&units)?));
    }
    if compact(units.len(), narrow_len, wide_len, num_blocks) {
        return Ok(UnitsBuild::Wide(WideBlocks::try_pack(
            &units, narrow_len, wide_len, num_blocks,
        )?));
    }
    Ok(UnitsBuild::Utf16(try_into_boxed_u16(units)?))
}
impl WideBlocks {
    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn try_pack(
        units: &[u16],
        narrow_len: usize,
        wide_len: usize,
        num_blocks: usize,
    ) -> Result<Self, JsError> {
        let mut blocks = Vec::with_capacity(num_blocks);
        let mut narrow = Vec::with_capacity(narrow_len);
        let mut wide = Vec::with_capacity(wide_len);
        for chunk in units.chunks(BLOCK_SIZE) {
            if chunk_is_latin1(chunk) {
                blocks.push(narrow.len() as u32);
                narrow.extend(chunk.iter().map(|&unit| unit as u8));
            } else {
                blocks.push(WIDE_BIT | wide.len() as u32);
                wide.extend_from_slice(chunk);
            }
        }
        Ok(Self {
            len: units.len() as u32,
            blocks: blocks.into_boxed_slice(),
            narrow: narrow.into_boxed_slice(),
            wide: wide.into_boxed_slice(),
        })
    }
    #[inline]
    pub(crate) fn unit_at(&self, index: u32) -> Option<u16> {
        if index >= self.len {
            return None;
        }
        let entry = *self.blocks.get((index >> BLOCK_SHIFT) as usize)?;
        let off = (index & BLOCK_MASK) as usize;
        if entry & WIDE_BIT != 0 {
            let start = (entry & !WIDE_BIT) as usize;
            self.wide.get(start + off).copied()
        } else {
            self.narrow
                .get(entry as usize + off)
                .copied()
                .map(u16::from)
        }
    }
    pub(crate) fn slice(&self, start: u32, len: u32) -> WideSlice<'_> {
        let begin = start.min(self.len);
        WideSlice {
            blocks: self,
            start: begin,
            len: len.min(self.len - begin),
        }
    }
    #[cold]
    #[inline(never)]
    #[optimize(size)]
    pub(crate) fn slice_kind(&self, start: u32, len: u32) -> JsStringData {
        let start = start.min(self.len);
        let len = len.min(self.len - start);
        if len == 0 {
            return JsStringData::from_ascii("");
        }
        let first_block = start >> BLOCK_SHIFT;
        if first_block == (start + len - 1) >> BLOCK_SHIFT
            && let Some(&entry) = self.blocks.get(first_block as usize)
            && entry & WIDE_BIT == 0
        {
            let base = entry as usize + (start & BLOCK_MASK) as usize;
            if let Some(bytes) = self.narrow.get(base..base + len as usize) {
                return super::build::latin1_kind(bytes.to_vec());
            }
        }
        let mut units = Vec::with_capacity(len as usize);
        self.slice(start, len).append_to(&mut units);
        if units.iter().all(|&unit| unit <= 0xFF) {
            return super::build::latin1_kind(units.iter().map(|&unit| unit as u8).collect());
        }
        JsStringData::utf16(units.into_boxed_slice())
    }
    #[cold]
    #[inline(never)]
    #[optimize(size)]
    pub(crate) fn hash_seeded(&self, seed: u64) -> u32 {
        let key = seed ^ crate::hash::STRING_HASH_DOMAIN;
        let units = self.slice(0, self.len).iter();
        crate::hash::fold_u64_nonzero(crate::hash::hash_u16_iter(key, self.len as usize, units))
    }
}
fn chunk_len(chunk: WideChunk<'_>) -> usize {
    match chunk {
        WideChunk::Latin1(bytes) => bytes.len(),
        WideChunk::Utf16(units) => units.len(),
    }
}
fn slice_chunk<'a>(
    blocks: &'a WideBlocks,
    entry: u32,
    start: usize,
    len: usize,
) -> Option<WideChunk<'a>> {
    if entry & WIDE_BIT != 0 {
        let base = (entry & !WIDE_BIT) as usize + start;
        blocks.wide.get(base..base + len).map(WideChunk::Utf16)
    } else {
        let base = entry as usize + start;
        blocks.narrow.get(base..base + len).map(WideChunk::Latin1)
    }
}
struct WideChunks<'a> {
    blocks: &'a WideBlocks,
    pos: u32,
    remaining: u32,
}
impl<'a> Iterator for WideChunks<'a> {
    type Item = WideChunk<'a>;
    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return None;
        }
        let entry = *self.blocks.blocks.get((self.pos >> BLOCK_SHIFT) as usize)?;
        let off = self.pos & BLOCK_MASK;
        let take = (BLOCK_SIZE as u32 - off).min(self.remaining);
        self.pos += take;
        self.remaining -= take;
        slice_chunk(self.blocks, entry, off as usize, take as usize)
    }
}
struct Units<'a> {
    chunks: WideChunks<'a>,
    current: Option<WideChunk<'a>>,
    index: usize,
}
impl Iterator for Units<'_> {
    type Item = u16;
    fn next(&mut self) -> Option<u16> {
        loop {
            let unit = self.current.and_then(|chunk| match chunk {
                WideChunk::Latin1(bytes) => bytes.get(self.index).copied().map(u16::from),
                WideChunk::Utf16(units) => units.get(self.index).copied(),
            });
            if let Some(unit) = unit {
                self.index += 1;
                return Some(unit);
            }
            self.current = self.chunks.next();
            self.index = 0;
            self.current?;
        }
    }
}
impl<'a> WideSlice<'a> {
    pub(crate) fn len(self) -> usize {
        self.len as usize
    }
    pub(crate) fn part(self, start: u32, len: u32) -> Self {
        let begin = start.min(self.len);
        Self {
            blocks: self.blocks,
            start: self.start + begin,
            len: len.min(self.len - begin),
        }
    }
    pub(crate) fn unit_at(self, index: u32) -> Option<u16> {
        (index < self.len).then(|| self.blocks.unit_at(self.start + index))?
    }
    pub(crate) fn append_to(self, out: &mut Vec<u16>) {
        for chunk in self.chunks() {
            match chunk {
                WideChunk::Latin1(bytes) => {
                    out.extend(bytes.iter().map(|&byte| u16::from(byte)));
                }
                WideChunk::Utf16(units) => out.extend_from_slice(units),
            }
        }
    }
    #[cold]
    #[inline(never)]
    #[optimize(size)]
    pub(crate) fn to_vec(self) -> Vec<u16> {
        let mut out = Vec::with_capacity(self.len());
        self.append_to(&mut out);
        out
    }
    pub(crate) fn try_to_vec(self) -> Result<Vec<u16>, JsError> {
        Ok(self.to_vec())
    }
    pub(crate) fn iter(self) -> impl Iterator<Item = u16> + 'a {
        self.units()
    }
    pub(crate) fn eq_latin1(self, offset: usize, pat: &[u8]) -> bool {
        offset <= self.len()
            && pat.len() <= self.len() - offset
            && self
                .part(offset as u32, pat.len() as u32)
                .units()
                .eq(pat.iter().map(|&byte| u16::from(byte)))
    }
    pub(crate) fn eq_utf16(self, offset: usize, pat: &[u16]) -> bool {
        offset <= self.len()
            && pat.len() <= self.len() - offset
            && self
                .part(offset as u32, pat.len() as u32)
                .units()
                .eq(pat.iter().copied())
    }
    #[cold]
    #[inline(never)]
    #[optimize(size)]
    pub(crate) fn eq_wide(self, other: WideSlice<'_>) -> bool {
        self.len == other.len && self.units().eq(other.units())
    }
    #[cold]
    #[inline(never)]
    #[optimize(size)]
    pub(crate) fn cmp_latin1(self, other: &[u8]) -> Ordering {
        self.units().cmp(other.iter().map(|&byte| u16::from(byte)))
    }
    #[cold]
    #[inline(never)]
    #[optimize(size)]
    pub(crate) fn cmp_utf16(self, other: &[u16]) -> Ordering {
        self.units().cmp(other.iter().copied())
    }
    #[cold]
    #[inline(never)]
    #[optimize(size)]
    pub(crate) fn cmp_wide(self, other: WideSlice<'_>) -> Ordering {
        self.units().cmp(other.units())
    }
    #[cold]
    #[inline(never)]
    #[optimize(size)]
    pub(crate) fn find_latin1(self, start: usize, pat: &[u8]) -> Option<Option<usize>> {
        if pat.is_empty() {
            return Some(Some(start.min(self.len())));
        }
        if start > self.len() || pat.len() > self.len() - start {
            return Some(None);
        }
        let (first, end) = (pat[0], self.len() - pat.len() + 1);
        let (mut pos, mut checks) = (start, 0usize);
        while pos < end {
            let Some(candidate) = self.find_byte_from(pos, end - pos, first) else {
                return Some(None);
            };
            if pat.len() == 1 {
                return Some(Some(candidate));
            }
            checks += 1;
            if checks > 64
                && (checks as u64).saturating_mul(pat.len() as u64) > (self.len() as u64) * 4
            {
                return None;
            }
            if self.eq_latin1(candidate, pat) {
                return Some(Some(candidate));
            }
            pos = candidate + 1;
        }
        Some(None)
    }
    #[cold]
    #[inline(never)]
    #[optimize(size)]
    pub(crate) fn rfind_latin1(self, prefix: usize, pat: &[u8]) -> Option<Option<usize>> {
        let prefix = prefix.min(self.len());
        if pat.is_empty() {
            return Some(Some(prefix));
        }
        if pat.len() > prefix {
            return Some(None);
        }
        let (first, mut limit, mut checks) = (pat[0], prefix - pat.len() + 1, 0usize);
        while limit > 0 {
            let Some(candidate) = self.rfind_byte_before(limit, first) else {
                return Some(None);
            };
            if pat.len() == 1 {
                return Some(Some(candidate));
            }
            checks += 1;
            if checks > 64
                && (checks as u64).saturating_mul(pat.len() as u64) > (self.len() as u64) * 4
            {
                return None;
            }
            if self.eq_latin1(candidate, pat) {
                return Some(Some(candidate));
            }
            limit = candidate;
        }
        Some(None)
    }
    #[cold]
    #[inline(never)]
    #[optimize(size)]
    pub(crate) fn trim_bounds(
        self,
        head: bool,
        tail: bool,
        is_ws: impl Fn(u16) -> bool,
    ) -> Option<(u32, u32)> {
        let len = self.len;
        let (mut start, mut end) = (0u32, len);
        while head && start < end && self.unit_at(start).is_some_and(&is_ws) {
            start += 1;
        }
        while tail && end > start && self.unit_at(end - 1).is_some_and(&is_ws) {
            end -= 1;
        }
        (start != 0 || end != len).then_some((start, end))
    }
    fn chunks(self) -> WideChunks<'a> {
        WideChunks {
            blocks: self.blocks,
            pos: self.start,
            remaining: self.len,
        }
    }
    fn units(self) -> Units<'a> {
        Units {
            chunks: self.chunks(),
            current: None,
            index: 0,
        }
    }
    fn find_byte_from(self, pos: usize, len: usize, byte: u8) -> Option<usize> {
        let pos = pos.min(self.len());
        let len = len.min(self.len() - pos);
        let mut offset = pos;
        for chunk in self.part(pos as u32, len as u32).chunks() {
            let hit = match chunk {
                WideChunk::Latin1(bytes) => memchr(byte, bytes),
                WideChunk::Utf16(units) => units.iter().position(|&unit| unit == u16::from(byte)),
            };
            if let Some(index) = hit {
                return Some(offset + index);
            }
            offset += chunk_len(chunk);
        }
        None
    }
    fn rfind_byte_before(self, limit: usize, byte: u8) -> Option<usize> {
        let mut end = self.start + limit.min(self.len()) as u32;
        while end > self.start {
            let last = end - 1;
            let entry = *self.blocks.blocks.get((last >> BLOCK_SHIFT) as usize)?;
            let base = (last >> BLOCK_SHIFT) << BLOCK_SHIFT;
            let low = self.start.max(base);
            let chunk = slice_chunk(
                self.blocks,
                entry,
                (low - base) as usize,
                (last - low) as usize + 1,
            )?;
            let hit = match chunk {
                WideChunk::Latin1(bytes) => memrchr(byte, bytes),
                WideChunk::Utf16(units) => units.iter().rposition(|&unit| unit == u16::from(byte)),
            };
            if let Some(index) = hit {
                return Some((low - self.start) as usize + index);
            }
            end = low;
        }
        None
    }
}
pub(super) fn alloc_wide_slot(store: &mut Option<Box<WideStore>>, blocks: WideBlocks) -> u32 {
    let store = store.get_or_insert_with(Box::default);
    if let Some(slot) = store.free.pop() {
        store.blocks[slot as usize] = Some(blocks);
        return slot;
    }
    let slot = store.blocks.len() as u32;
    store.blocks.push(Some(blocks));
    slot
}
#[cold]
#[inline(never)]
#[optimize(size)]
pub(super) fn free_wide_blocks(store: &mut Option<Box<WideStore>>, slot: u32) {
    let Some(inner) = store.as_deref_mut() else {
        return;
    };
    if let Some(entry) = inner.blocks.get_mut(slot as usize)
        && entry.is_some()
    {
        *entry = None;
        inner.free.push(slot);
        if inner.free.len() == inner.blocks.len() {
            *store = None;
        }
    }
}
fn latin1_from_str(text: &str) -> Option<Vec<u8>> {
    text.chars()
        .map(|ch| u8::try_from(ch as u32).ok())
        .collect()
}
// Dense non-Latin-1 text would make every block wide and fall back to UTF-16 anyway.
// Counting bytes above 0xC3 in the first 4 KiB skips streaming it character by character.
fn mostly_wide(text: &str) -> bool {
    let bytes = text.as_bytes();
    let head = &bytes[..bytes.len().min(4096)];
    let high = head.iter().filter(|&&byte| byte > 0xC3).count();
    high * 5 >= head.len()
}
impl StringArena {
    pub fn intern_utf16(&mut self, units: &[u16]) -> StringId {
        if units.len() >= WIDE_MIN_LEN {
            return self
                .try_intern_long_utf16(Cow::Borrowed(units))
                .unwrap_or(StringId::EMPTY);
        }
        self.intern_short_utf16(units)
    }
    /// Interns a two-unit surrogate pair directly because both units exceed Latin-1
    /// and two units are always below `WIDE_MIN_LEN` and `MAX_STRING_UNITS`.
    #[inline]
    pub(crate) fn intern_surrogate_pair(&mut self, pair: [u16; 2]) -> StringId {
        self.alloc_data(JsStringData::utf16(Box::new(pair)))
    }
    pub fn try_intern_utf16(&mut self, units: &[u16]) -> Result<StringId, JsError> {
        if units.len() >= WIDE_MIN_LEN {
            return self.try_intern_long_utf16(Cow::Borrowed(units));
        }
        Ok(self.intern_short_utf16(units))
    }
    pub fn try_adopt_utf16(&mut self, units: Vec<u16>) -> Result<StringId, JsError> {
        if units.len() >= WIDE_MIN_LEN {
            return self.try_intern_long_utf16(Cow::Owned(units));
        }
        if units.is_empty() {
            return Ok(StringId::EMPTY);
        }
        if units.len() == 1 && units[0] < 128 {
            return Ok(StringId(u32::from(units[0]) + 1));
        }
        if units.iter().all(|&unit| unit <= 0xFF) {
            return Ok(self.alloc_latin1(units.iter().map(|&unit| unit as u8).collect()));
        }
        Ok(self.alloc_data(JsStringData::utf16(units.into_boxed_slice())))
    }
    fn intern_short_utf16(&mut self, units: &[u16]) -> StringId {
        if units.is_empty() {
            return StringId::EMPTY;
        }
        if units.len() == 1 && units[0] < 128 {
            return StringId(u32::from(units[0]) + 1);
        }
        if units.iter().all(|&unit| unit <= 0xFF) {
            return self.alloc_latin1(units.iter().map(|&unit| unit as u8).collect());
        }
        self.alloc_data(JsStringData::utf16(units.to_vec().into_boxed_slice()))
    }
    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn try_intern_long_utf16(&mut self, units: Cow<'_, [u16]>) -> Result<StringId, JsError> {
        let build = try_classify_units(units)?;
        Ok(self.finish_units(build))
    }
    fn finish_units(&mut self, build: UnitsBuild) -> StringId {
        match build {
            UnitsBuild::Latin1(bytes) => self.alloc_latin1(bytes),
            UnitsBuild::Wide(wb) => self.alloc_wide_blocks(wb),
            UnitsBuild::Utf16(units) => self.alloc_data(JsStringData::utf16(units)),
        }
    }
    pub fn intern_str(&mut self, text: &str) -> StringId {
        if text.is_empty() {
            return StringId::EMPTY;
        }
        if text.is_ascii() {
            return self.intern_ascii_str(text);
        }
        if text.len() >= WIDE_MIN_LEN {
            let build = from_str_stream(text);
            return self.finish_units(build);
        }
        if let Some(bytes) = latin1_from_str(text) {
            return self.intern_latin1(&bytes);
        }
        let units: Vec<u16> = text.encode_utf16().collect();
        self.alloc_data(JsStringData::utf16(units.into_boxed_slice()))
    }
    /// Takes ownership of `text` so buffers of 4 KiB or more stay in place instead of allocating
    /// a second multi-MiB buffer that could pin the heap top; shorter inputs use `intern_str`.
    pub fn intern_owned_string(&mut self, text: String) -> StringId {
        if text.len() < WIDE_MIN_LEN {
            return self.intern_str(&text);
        }
        if text.is_ascii() {
            return self.alloc_data(JsStringData::from_long_str(text));
        }
        if mostly_wide(&text) {
            let units: Vec<u16> = text.encode_utf16().collect();
            drop(text);
            return self.try_adopt_utf16(units).unwrap_or(StringId::EMPTY);
        }
        let build = from_string_stream(text);
        self.finish_units(build)
    }
    fn alloc_wide_blocks(&mut self, wb: WideBlocks) -> StringId {
        let len = wb.len;
        let slot = alloc_wide_slot(&mut self.wide, wb);
        let data = JsStringData::slice(WIDE_PARENT, slot, len, false, true);
        self.alloc_data(data)
    }
    #[cold]
    #[inline(never)]
    #[optimize(size)]
    pub(super) fn try_flat_wide_or_utf16(
        &mut self,
        units: Vec<u16>,
    ) -> Result<JsStringData, JsError> {
        Ok(match try_classify_units(Cow::Owned(units))? {
            UnitsBuild::Latin1(bytes) => super::build::latin1_kind(bytes),
            UnitsBuild::Wide(wb) => {
                let len = wb.len;
                let slot = alloc_wide_slot(&mut self.wide, wb);
                JsStringData::slice(WIDE_PARENT, slot, len, false, true)
            }
            UnitsBuild::Utf16(units) => JsStringData::utf16(units),
        })
    }
    pub(super) fn wide_blocks(&self, slot: u32) -> Option<&WideBlocks> {
        self.wide.as_deref()?.blocks.get(slot as usize)?.as_ref()
    }
    pub(super) fn wide_slice_view(&self, slot: u32, start: u32, len: u32) -> Option<WideSlice<'_>> {
        Some(self.wide_blocks(slot)?.slice(start, len))
    }
    pub(super) fn wide_unit(&self, slot: u32, index: u32) -> Option<u16> {
        self.wide_blocks(slot)?.unit_at(index)
    }
    pub(super) fn wide_slice(&self, slot: u32, begin: usize, end: usize) -> Option<JsStringData> {
        let wb = self.wide_blocks(slot)?;
        let start = u32::try_from(begin).ok()?;
        let len = u32::try_from(end.saturating_sub(begin)).ok()?;
        Some(wb.slice_kind(start, len))
    }
    pub(super) fn append_wide(&self, out: &mut Vec<u16>, slot: u32, start: u32, len: u32) {
        if let Some(wb) = self.wide_blocks(slot) {
            wb.slice(start, len).append_to(out);
        }
    }
    pub(super) fn wide_hash_seeded(&self, seed: u64, slot: u32) -> u32 {
        match self.wide_blocks(slot) {
            Some(wb) => wb.hash_seeded(seed),
            None => super::hash_static_seeded(seed, StringId::EMPTY),
        }
    }
}
#[cfg(test)]
#[path = "wide_tests.rs"]
mod tests;
