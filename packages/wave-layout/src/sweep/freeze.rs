// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0
//! Lossless column codec for chunks of block and paragraph records, and a live/frozen chunk list.
use std::cell::RefCell;
use wave_dom::NodeId;
use super::record::{BlockRecord, ParagraphRecord};
pub(super) const CHUNK: usize = 1024;
const PAD: usize = 8;
const HASH: u32 = 0x9E37_79B1;
#[derive(Clone, Copy, PartialEq, Eq)]
#[rustfmt::skip]
pub(super) enum ColumnKind { None, Delta, Float }
const N: ColumnKind = ColumnKind::None;
const D: ColumnKind = ColumnKind::Delta;
const F: ColumnKind = ColumnKind::Float;
pub(super) trait Pack: Copy {
    const COLUMNS: usize;
    const KINDS: &'static [ColumnKind];
    fn to_words(&self, out: &mut [u32]);
    fn from_words(words: &[u32]) -> Option<Self>;
}
macro_rules! pack {
    ($type:ty, $cols:expr, $kinds:expr, $s:ident, $w:ident, [$($get:expr),+], [$($field:ident: $set:expr),+]) => {
        impl Pack for $type {
            const COLUMNS: usize = $cols;
            const KINDS: &'static [ColumnKind] = $kinds;
            fn to_words(&self, out: &mut [u32]) {
                let $s = self;
                out[..$cols].copy_from_slice(&[$($get),+]);
            }
            fn from_words(w: &[u32]) -> Option<Self> {
                let $w = w;
                Some(Self { $($field: $set,)+ })
            }
        }
    };
}
#[rustfmt::skip]
pack!(BlockRecord, 16, &[D, D, D, N, N, F, N, N, N, N, N, N, N, N, N, N], s, w,
    [s.node.raw(), s.parent, s.end, s.flags, s.x.to_bits(), s.y.to_bits(), s.width.to_bits(), s.height.to_bits(), s.first_baseline.to_bits(), s.last_baseline.to_bits(), s.margin_top.to_bits(), s.margin_bottom.to_bits(), s.reach_top.to_bits(), s.reach_bottom.to_bits(), s.key[0], s.key[1]],
    [node: NodeId::from_raw(w[0])?, parent: w[1], end: w[2], flags: w[3], x: f32::from_bits(w[4]), y: f32::from_bits(w[5]), width: f32::from_bits(w[6]), height: f32::from_bits(w[7]), first_baseline: f32::from_bits(w[8]), last_baseline: f32::from_bits(w[9]), margin_top: f32::from_bits(w[10]), margin_bottom: f32::from_bits(w[11]), reach_top: f32::from_bits(w[12]), reach_bottom: f32::from_bits(w[13]), key: [w[14], w[15]]]);
#[rustfmt::skip]
pack!(ParagraphRecord, 9, &[D, D, N, N, N, N, N, F, F], s, w,
    [s.block, s.first.raw(), s.lines, s.y.to_bits(), s.height.to_bits(), s.first_baseline.to_bits(), s.last_baseline.to_bits(), s.widths[0].to_bits(), s.widths[1].to_bits()],
    [block: w[0], first: NodeId::from_raw(w[1])?, lines: w[2], y: f32::from_bits(w[3]), height: f32::from_bits(w[4]), first_baseline: f32::from_bits(w[5]), last_baseline: f32::from_bits(w[6]), widths: [f32::from_bits(w[7]), f32::from_bits(w[8])]]);
#[rustfmt::skip]
fn zigzag(value: u32) -> u32 { let s = value as i32; ((s << 1) ^ (s >> 31)) as u32 }
#[rustfmt::skip]
fn unzigzag(value: u32) -> u32 { ((value >> 1) as i32 ^ -((value & 1) as i32)) as u32 }
#[rustfmt::skip]
fn delta(values: &mut [u32], is_float: bool) {
    let mut prev = 0u32;
    for value in values {
        let b = *value;
        let m = 0u32.wrapping_sub(b >> 31);
        let cur = if is_float { b ^ (0x8000_0000 ^ (m & 0x7fff_ffff)) } else { b };
        *value = zigzag(cur.wrapping_sub(prev));
        prev = cur;
    }
}
#[rustfmt::skip]
fn undo(values: &mut [u32], is_float: bool) {
    let mut prev = 0u32;
    for value in values {
        prev = prev.wrapping_add(unzigzag(*value));
        let m = 0u32.wrapping_sub(prev >> 31);
        *value = if is_float { prev ^ (0xffff_ffff ^ (m & 0x7fff_ffff)) } else { prev };
    }
}
#[rustfmt::skip]
fn bits(diff: u32) -> u32 { u32::BITS - diff.leading_zeros() }
#[rustfmt::skip]
fn varint_len(mut v: u32) -> usize { let mut n = 1; while v >= 0x80 { v >>= 7; n += 1; } n }
#[rustfmt::skip]
fn put_varint(out: &mut Vec<u8>, mut v: u32) { loop { let b = (v & 0x7f) as u8; v >>= 7; if v == 0 { out.push(b); break; } out.push(b | 0x80); } }
#[rustfmt::skip]
fn get_varint(bytes: &[u8], pos: &mut usize) -> Result<u32, &'static str> {
    let (mut value, mut shift) = (0u32, 0u32);
    loop {
        let b = *bytes.get(*pos).ok_or("eof")?; *pos += 1; value |= u32::from(b & 0x7f) << shift;
        if b & 0x80 == 0 { return Ok(value); }
        shift += 7; if shift >= 35 { return Err("varint"); }
    }
}
#[rustfmt::skip]
fn pack_bits(values: &[u32], min: u32, width: u32, out: &mut Vec<u8>) {
    if width == 0 { return; }
    let (mut acc, mut rest) = (0u64, 0u32);
    for &value in values {
        acc |= u64::from(value.wrapping_sub(min)) << rest;
        rest += width;
        while rest >= 8 { out.push(acc as u8); acc >>= 8; rest -= 8; }
    }
    if rest > 0 { out.push(acc as u8); }
}

#[rustfmt::skip]
fn encode_column(values: &mut [u32], out: &mut Vec<u8>) {
    let count = values.len();
    let (mut min, mut max, mut varint_bytes) = (u32::MAX, 0u32, 0usize);
    for &value in values.iter() { min = min.min(value); max = max.max(value); varint_bytes += varint_len(value); }
    let width = bits(max - min);
    let mut keys = [0u32; 512];
    let mut slots = [u16::MAX; 512];
    let mut dict = [0u32; 256];
    let mut distinct = 0usize;
    for &value in values.iter() {
        if distinct > 256 { break; }
        let mut slot = (value.wrapping_mul(HASH) >> 23) as usize;
        while slots[slot] != u16::MAX && keys[slot] != value { slot = (slot + 1) & 511; }
        if slots[slot] == u16::MAX {
            if distinct == 256 { distinct = 257; break; }
            keys[slot] = value; slots[slot] = distinct as u16; dict[distinct] = value; distinct += 1;
        }
    }
    let packed = |w: u32| if w == 0 { 0 } else { (count * w as usize).div_ceil(8) };
    let (bit_size, raw_size) = (6 + packed(width), 1 + 4 * count);
    let index_width = bits(distinct.saturating_sub(1) as u32);
    let mut dict_varint_bytes = 0usize;
    if distinct <= 256 {
        dict[..distinct].sort_unstable();
        for i in 1..distinct { dict_varint_bytes += varint_len(dict[i].wrapping_sub(dict[i - 1])); }
    }
    let dict_size = 7 + dict_varint_bytes + packed(index_width);
    let (mut method, mut size) = if bit_size <= raw_size { (0u8, bit_size) } else { (2u8, raw_size) };
    if 1 + varint_bytes < size { method = 3; size = 1 + varint_bytes; }
    if distinct <= 256 && dict_size < size { method = 1; }
    match method {
        0 => {
            out.push(0); out.push(width as u8); out.extend_from_slice(&min.to_le_bytes());
            pack_bits(values, min, width, out);
        }
        1 => {
            out.push(1); out.push(if distinct == 256 { 0 } else { distinct as u8 });
            out.extend_from_slice(&dict[0].to_le_bytes());
            for i in 1..distinct { put_varint(out, dict[i].wrapping_sub(dict[i - 1])); }
            out.push(index_width as u8);
            for (index, &value) in dict[..distinct].iter().enumerate() {
                let mut slot = (value.wrapping_mul(HASH) >> 23) as usize;
                while keys[slot] != value { slot = (slot + 1) & 511; }
                slots[slot] = index as u16;
            }
            for value in values.iter_mut() {
                let mut slot = ((*value).wrapping_mul(HASH) >> 23) as usize;
                while keys[slot] != *value { slot = (slot + 1) & 511; }
                *value = u32::from(slots[slot]);
            }
            pack_bits(values, 0, index_width, out);
        }
        3 => { out.push(3); for &value in values.iter() { put_varint(out, value); } }
        _ => { out.push(2); for &value in values.iter() { out.extend_from_slice(&value.to_le_bytes()); } }
    }
}

/// Freeze records in chunks of `CHUNK` records. `scratch` is reused across calls.
#[rustfmt::skip]
pub(super) fn freeze<T: Pack>(records: &[T], scratch: &mut Vec<u32>) -> Box<[u8]> {
    let mut out = Vec::new();
    out.extend_from_slice(&(records.len() as u32).to_le_bytes());
    let mut words = [0u32; 16];
    let mut temp = Vec::with_capacity(CHUNK);
    for chunk in records.chunks(CHUNK) {
        let count = chunk.len();
        scratch.clear(); scratch.resize(T::COLUMNS * count, 0);
        for (index, record) in chunk.iter().enumerate() {
            record.to_words(&mut words[..T::COLUMNS]);
            for col in 0..T::COLUMNS { scratch[col * count + index] = words[col]; }
        }
        let start = out.len(); out.extend_from_slice(&[0u8; 4]);
        for col in 0..T::COLUMNS {
            let values = &mut scratch[col * count..(col + 1) * count];
            match T::KINDS[col] {
                ColumnKind::None => { out.push(0); encode_column(values, &mut out); }
                ColumnKind::Delta => { delta(values, false); out.push(1); encode_column(values, &mut out); }
                ColumnKind::Float => {
                    temp.clear(); temp.extend_from_slice(values); delta(&mut temp, true);
                    let mark = out.len(); out.push(0); encode_column(values, &mut out);
                    let none_end = out.len();
                    let ordered = out.len(); out.push(2); encode_column(&mut temp, &mut out); let end = out.len();
                    if end - ordered < none_end - mark {
                        out.copy_within(ordered..end, mark); out.truncate(mark + end - ordered);
                    } else { out.truncate(none_end); }
                }
            }
        }
        out.extend_from_slice(&[0u8; PAD]);
        let len = (out.len() - start - 4) as u32;
        out[start..start + 4].copy_from_slice(&len.to_le_bytes());
    }
    out.into_boxed_slice()
}

#[rustfmt::skip]
fn read_u8(bytes: &[u8], pos: &mut usize) -> Result<u8, &'static str> {
    let value = *bytes.get(*pos).ok_or("eof")?; *pos += 1; Ok(value)
}
#[rustfmt::skip]
fn read_u32(bytes: &[u8], pos: &mut usize) -> Result<u32, &'static str> {
    let b = bytes.get(*pos..*pos + 4).ok_or("eof")?; *pos += 4;
    Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}
#[rustfmt::skip]
fn unpack(payload: &[u8], start: usize, count: usize, width: u32, min: u32, out: &mut [u32]) -> Result<(), &'static str> {
    let end = start.checked_add((count * width as usize).div_ceil(8)).ok_or("eof")?;
    if end > payload.len().saturating_sub(PAD) { return Err("bits eof"); }
    let mask = (1u64 << width) - 1;
    let mut bit = 0usize;
    for slot in out.iter_mut() {
        let at = start + (bit >> 3);
        let word = u64::from_le_bytes(payload[at..at + 8].try_into().unwrap_or_default());
        *slot = (((word >> (bit & 7)) & mask) as u32).wrapping_add(min);
        bit += width as usize;
    }
    Ok(())
}

#[rustfmt::skip]
fn decode_column(payload: &[u8], cursor: &mut usize, out: &mut [u32]) -> Result<(), &'static str> {
    let count = out.len();
    let mut pos = *cursor;
    match read_u8(payload, &mut pos)? {
        0 => {
            let (width, min) = (u32::from(read_u8(payload, &mut pos)?), read_u32(payload, &mut pos)?);
            if width == 0 { out.fill(min); }
            else { unpack(payload, pos, count, width, min, out)?; pos += (count * width as usize).div_ceil(8); }
        }
        1 => {
            let stored = read_u8(payload, &mut pos)?;
            let entries = if stored == 0 { 256 } else { usize::from(stored) };
            let mut dict = [0u32; 256];
            let first = read_u32(payload, &mut pos)?; dict[0] = first;
            for i in 1..entries { dict[i] = dict[i - 1].wrapping_add(get_varint(payload, &mut pos)?); }
            let width = u32::from(read_u8(payload, &mut pos)?);
            if width == 0 { out.fill(first); }
            else {
                unpack(payload, pos, count, width, 0, out)?;
                for value in out.iter_mut() { *value = dict[(*value as usize) & 255]; }
                pos += (count * width as usize).div_ceil(8);
            }
        }
        2 => {
            let bytes = payload.get(pos..pos + 4 * count).ok_or("raw eof")?;
            for (slot, word) in out.iter_mut().zip(bytes.chunks_exact(4)) { *slot = u32::from_le_bytes([word[0], word[1], word[2], word[3]]); }
            pos += 4 * count;
        }
        3 => { for slot in out.iter_mut() { *slot = get_varint(payload, &mut pos)?; } }
        _ => return Err("method"),
    }
    *cursor = pos;
    Ok(())
}

/// Thaw a buffer from `freeze` into `out`, replacing its contents.
#[rustfmt::skip]
pub(super) fn thaw<T: Pack>(bytes: &[u8], out: &mut Vec<T>, scratch: &mut Vec<u32>) -> Result<(), &'static str> {
    out.clear();
    let mut pos = 0usize;
    let total = read_u32(bytes, &mut pos)? as usize;
    out.reserve(total);
    let (mut read, mut words) = (0usize, [0u32; 16]);
    while read < total {
        let count = CHUNK.min(total - read);
        let len = read_u32(bytes, &mut pos)? as usize;
        let end = pos.checked_add(len).ok_or("eof")?;
        let payload = bytes.get(pos..end).ok_or("chunk eof")?;
        pos = end;
        scratch.clear(); scratch.resize(T::COLUMNS * count, 0);
        let mut cursor = 0usize;
        for col in 0..T::COLUMNS {
            let values = &mut scratch[col * count..(col + 1) * count];
            let transform = read_u8(payload, &mut cursor)?;
            decode_column(payload, &mut cursor, values)?;
            match transform { 0 => {} 1 => undo(values, false), 2 => undo(values, true), _ => return Err("transform") }
        }
        for index in 0..count {
            for col in 0..T::COLUMNS { words[col] = scratch[col * count + index]; }
            out.push(T::from_words(&words[..T::COLUMNS]).ok_or("invalid node id")?);
        }
        read += count;
    }
    if pos != bytes.len() { return Err("trailing bytes"); }
    Ok(())
}

#[rustfmt::skip]
enum Chunk<T> { Live(Vec<T>), Frozen(Box<[u8]>) }

/// A list like `Chunks` that can freeze chunks; reads use one scratch buffer, writes thaw.
#[rustfmt::skip]
pub(super) struct FrozenChunks<T: Pack> {
    chunks: Vec<Chunk<T>>, len: usize, scratch: RefCell<(Option<usize>, Vec<T>, Vec<u32>)>,
}

#[rustfmt::skip]
impl<T: Pack> FrozenChunks<T> {
    pub(super) fn new() -> Self { Self { chunks: Vec::new(), len: 0, scratch: RefCell::new((None, Vec::new(), Vec::new())) } }
    pub(super) fn push(&mut self, value: T) -> u32 {
        let index = self.len;
        if index.is_multiple_of(CHUNK) { self.chunks.push(Chunk::Live(Vec::with_capacity(CHUNK))); }
        if let Some(Chunk::Live(chunk)) = self.chunks.last_mut() { chunk.push(value); }
        self.len += 1; index as u32
    }

    pub(super) fn get(&self, index: u32) -> Option<T> {
        let (chunk, offset) = (index as usize / CHUNK, index as usize % CHUNK);
        match self.chunks.get(chunk)? {
            Chunk::Live(values) => values.get(offset).copied(),
            Chunk::Frozen(bytes) => {
                let mut guard = self.scratch.borrow_mut();
                let (cached, values, columns) = &mut *guard;
                if *cached != Some(chunk) { thaw(bytes, values, columns).ok()?; *cached = Some(chunk); }
                values.get(offset).copied()
            }
        }
    }
    pub(super) fn get_mut(&mut self, index: u32) -> Option<&mut T> {
        let (chunk, offset) = (index as usize / CHUNK, index as usize % CHUNK);
        if matches!(self.chunks.get(chunk), Some(Chunk::Frozen(_))) {
            let Chunk::Frozen(bytes) = std::mem::replace(&mut self.chunks[chunk], Chunk::Live(Vec::new())) else { return None; };
            let mut guard = self.scratch.borrow_mut(); let (cached, _, columns) = &mut *guard;
            let mut live = Vec::with_capacity(CHUNK); let ok = thaw(&bytes, &mut live, columns).is_ok();
            *cached = None; drop(guard);
            if !ok { self.chunks[chunk] = Chunk::Frozen(bytes); return None; }
            self.chunks[chunk] = Chunk::Live(live);
        }
        match self.chunks.get_mut(chunk)? { Chunk::Live(values) => values.get_mut(offset), Chunk::Frozen(_) => None }
    }
    pub(super) fn freeze_all(&mut self) {
        let (chunks, scratch) = (&mut self.chunks, &mut self.scratch);
        for chunk in 0..chunks.len() {
            if let Some(Chunk::Live(values)) = chunks.get_mut(chunk) {
                let mut guard = scratch.borrow_mut(); let (cached, _, columns) = &mut *guard;
                let bytes = freeze(values, columns); *cached = None; drop(guard); chunks[chunk] = Chunk::Frozen(bytes);
            }
        }
    }
}
