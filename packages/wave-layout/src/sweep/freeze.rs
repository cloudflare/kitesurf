// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Lossless column codec for chunks of `BlockRecord` and `ParagraphRecord`, and a chunk list
//! that holds live and frozen chunks.

use std::cell::RefCell;

use rustc_hash::FxHashSet;
use wave_dom::NodeId;

use super::record::{BlockRecord, ParagraphRecord};

/// What kind of values a column holds, which picks the transforms worth trying.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ColumnKind {
    Plain,
    Integer,
    Float,
}

pub(super) trait Pack: Copy {
    const CHUNK: usize;
    const COLUMNS: usize;
    fn kind(column: usize) -> ColumnKind;
    fn blank() -> Self;
    fn extract(record: &Self, columns: &mut [Vec<u32>]);
    fn write_column(records: &mut [Self], column: usize, values: &[u32]);
}

impl Pack for BlockRecord {
    const CHUNK: usize = 1024;
    const COLUMNS: usize = 16;

    fn kind(column: usize) -> ColumnKind {
        match column {
            0..=2 | 14 | 15 => ColumnKind::Integer,
            4..=13 => ColumnKind::Float,
            _ => ColumnKind::Plain,
        }
    }

    fn extract(record: &Self, columns: &mut [Vec<u32>]) {
        let values = [
            record.node.raw(),
            record.parent,
            record.end,
            record.flags,
            record.x.to_bits(),
            record.y.to_bits(),
            record.width.to_bits(),
            record.height.to_bits(),
            record.first_baseline.to_bits(),
            record.last_baseline.to_bits(),
            record.margin_top.to_bits(),
            record.margin_bottom.to_bits(),
            record.reach_top.to_bits(),
            record.reach_bottom.to_bits(),
            record.key[0],
            record.key[1],
        ];
        for (column, value) in columns.iter_mut().zip(values) {
            column.push(value);
        }
    }

    fn blank() -> Self {
        Self {
            node: NodeId::from_raw(1).expect("node id"),
            parent: 0,
            end: 0,
            flags: 0,
            x: 0.0,
            y: 0.0,
            width: 0.0,
            height: 0.0,
            first_baseline: 0.0,
            last_baseline: 0.0,
            margin_top: 0.0,
            margin_bottom: 0.0,
            reach_top: 0.0,
            reach_bottom: 0.0,
            key: [0, 0],
        }
    }

    fn write_column(records: &mut [Self], column: usize, values: &[u32]) {
        match column {
            0 => {
                for (record, &value) in records.iter_mut().zip(values) {
                    record.node = NodeId::from_raw(value).expect("node id");
                }
            }
            1 => {
                for (record, &value) in records.iter_mut().zip(values) {
                    record.parent = value;
                }
            }
            2 => {
                for (record, &value) in records.iter_mut().zip(values) {
                    record.end = value;
                }
            }
            3 => {
                for (record, &value) in records.iter_mut().zip(values) {
                    record.flags = value;
                }
            }
            4 => {
                for (record, &value) in records.iter_mut().zip(values) {
                    record.x = f32::from_bits(value);
                }
            }
            5 => {
                for (record, &value) in records.iter_mut().zip(values) {
                    record.y = f32::from_bits(value);
                }
            }
            6 => {
                for (record, &value) in records.iter_mut().zip(values) {
                    record.width = f32::from_bits(value);
                }
            }
            7 => {
                for (record, &value) in records.iter_mut().zip(values) {
                    record.height = f32::from_bits(value);
                }
            }
            8 => {
                for (record, &value) in records.iter_mut().zip(values) {
                    record.first_baseline = f32::from_bits(value);
                }
            }
            9 => {
                for (record, &value) in records.iter_mut().zip(values) {
                    record.last_baseline = f32::from_bits(value);
                }
            }
            10 => {
                for (record, &value) in records.iter_mut().zip(values) {
                    record.margin_top = f32::from_bits(value);
                }
            }
            11 => {
                for (record, &value) in records.iter_mut().zip(values) {
                    record.margin_bottom = f32::from_bits(value);
                }
            }
            12 => {
                for (record, &value) in records.iter_mut().zip(values) {
                    record.reach_top = f32::from_bits(value);
                }
            }
            13 => {
                for (record, &value) in records.iter_mut().zip(values) {
                    record.reach_bottom = f32::from_bits(value);
                }
            }
            14 => {
                for (record, &value) in records.iter_mut().zip(values) {
                    record.key[0] = value;
                }
            }
            _ => {
                for (record, &value) in records.iter_mut().zip(values) {
                    record.key[1] = value;
                }
            }
        }
    }
}

impl Pack for ParagraphRecord {
    const CHUNK: usize = 1820;
    const COLUMNS: usize = 9;

    fn kind(column: usize) -> ColumnKind {
        match column {
            0 | 1 => ColumnKind::Integer,
            3..=8 => ColumnKind::Float,
            _ => ColumnKind::Plain,
        }
    }

    fn extract(record: &Self, columns: &mut [Vec<u32>]) {
        let values = [
            record.block,
            record.first.raw(),
            record.lines,
            record.y.to_bits(),
            record.height.to_bits(),
            record.first_baseline.to_bits(),
            record.last_baseline.to_bits(),
            record.widths[0].to_bits(),
            record.widths[1].to_bits(),
        ];
        for (column, value) in columns.iter_mut().zip(values) {
            column.push(value);
        }
    }

    fn blank() -> Self {
        Self {
            block: 0,
            first: NodeId::from_raw(1).expect("node id"),
            lines: 0,
            y: 0.0,
            height: 0.0,
            first_baseline: 0.0,
            last_baseline: 0.0,
            widths: [0.0, 0.0],
        }
    }

    fn write_column(records: &mut [Self], column: usize, values: &[u32]) {
        match column {
            0 => {
                for (record, &value) in records.iter_mut().zip(values) {
                    record.block = value;
                }
            }
            1 => {
                for (record, &value) in records.iter_mut().zip(values) {
                    record.first = NodeId::from_raw(value).expect("node id");
                }
            }
            2 => {
                for (record, &value) in records.iter_mut().zip(values) {
                    record.lines = value;
                }
            }
            3 => {
                for (record, &value) in records.iter_mut().zip(values) {
                    record.y = f32::from_bits(value);
                }
            }
            4 => {
                for (record, &value) in records.iter_mut().zip(values) {
                    record.height = f32::from_bits(value);
                }
            }
            5 => {
                for (record, &value) in records.iter_mut().zip(values) {
                    record.first_baseline = f32::from_bits(value);
                }
            }
            6 => {
                for (record, &value) in records.iter_mut().zip(values) {
                    record.last_baseline = f32::from_bits(value);
                }
            }
            7 => {
                for (record, &value) in records.iter_mut().zip(values) {
                    record.widths[0] = f32::from_bits(value);
                }
            }
            _ => {
                for (record, &value) in records.iter_mut().zip(values) {
                    record.widths[1] = f32::from_bits(value);
                }
            }
        }
    }
}

const NONE: u8 = 0;
const DELTA: u8 = 1;
const ORDERED: u8 = 2;

const CONST: u8 = 0;
const DICT: u8 = 1;
const BITPACK: u8 = 2;
const VARINT: u8 = 3;
const RAW: u8 = 4;

fn zigzag(value: u32) -> u32 {
    let signed = value as i32;
    ((signed << 1) ^ (signed >> 31)) as u32
}

fn unzigzag(value: u32) -> u32 {
    ((value >> 1) as i32 ^ -((value & 1) as i32)) as u32
}

fn to_ordered(bits: u32) -> u32 {
    if bits & 0x8000_0000 != 0 {
        !bits
    } else {
        bits ^ 0x8000_0000
    }
}

fn from_ordered(ordered: u32) -> u32 {
    if ordered & 0x8000_0000 != 0 {
        ordered ^ 0x8000_0000
    } else {
        !ordered
    }
}

fn varint_len(mut value: u32) -> usize {
    let mut len = 1;
    while value >= 0x80 {
        value >>= 7;
        len += 1;
    }
    len
}

fn put_varint(out: &mut Vec<u8>, mut value: u32) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            break;
        }
        out.push(byte | 0x80);
    }
}

fn get_varint(src: &[u8], pos: &mut usize) -> Result<u32, &'static str> {
    let (mut value, mut shift) = (0u32, 0u32);
    loop {
        let byte = *src.get(*pos).ok_or("varint eof")?;
        *pos += 1;
        value |= u32::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Ok(value);
        }
        shift += 7;
        if shift >= 35 {
            return Err("varint too long");
        }
    }
}

fn get_u8(src: &[u8], pos: &mut usize) -> Result<u8, &'static str> {
    let byte = *src.get(*pos).ok_or("header eof")?;
    *pos += 1;
    Ok(byte)
}

fn get_u16(src: &[u8], pos: &mut usize) -> Result<u16, &'static str> {
    let bytes = src.get(*pos..*pos + 2).ok_or("header eof")?;
    *pos += 2;
    Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
}

fn get_u32(src: &[u8], pos: &mut usize) -> Result<u32, &'static str> {
    let bytes = src.get(*pos..*pos + 4).ok_or("header eof")?;
    *pos += 4;
    Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

struct BitWriter {
    out: Vec<u8>,
    acc: u64,
    bits: u32,
}

impl BitWriter {
    fn new(capacity: usize) -> Self {
        Self {
            out: Vec::with_capacity(capacity),
            acc: 0,
            bits: 0,
        }
    }

    fn put(&mut self, value: u32, width: u32) {
        self.acc |= u64::from(value) << self.bits;
        self.bits += width;
        while self.bits >= 8 {
            self.out.push(self.acc as u8);
            self.acc >>= 8;
            self.bits -= 8;
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.bits > 0 {
            self.out.push(self.acc as u8);
        }
        self.out
    }
}

struct BitReader<'a> {
    bytes: &'a [u8],
    pos: usize,
    acc: u64,
    bits: u32,
}

impl<'a> BitReader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            pos: 0,
            acc: 0,
            bits: 0,
        }
    }

    fn get(&mut self, width: u32) -> u32 {
        while self.bits < width {
            let byte = self.bytes.get(self.pos).copied().unwrap_or(0);
            self.pos += 1;
            self.acc |= u64::from(byte) << self.bits;
            self.bits += 8;
        }
        let value = (self.acc & ((1u64 << width) - 1)) as u32;
        self.acc >>= width;
        self.bits -= width;
        value
    }
}

fn bits_needed(count: usize) -> u32 {
    if count <= 1 {
        0
    } else {
        usize::BITS - (count - 1).leading_zeros()
    }
}

fn transform(values: &[u32], kind: u8) -> Vec<u32> {
    match kind {
        DELTA => {
            let mut prev = 0u32;
            values
                .iter()
                .map(|&value| {
                    let delta = value.wrapping_sub(prev);
                    prev = value;
                    zigzag(delta)
                })
                .collect()
        }
        ORDERED => {
            let mut prev = 0u32;
            values
                .iter()
                .map(|&value| {
                    let ordered = to_ordered(value);
                    let delta = ordered.wrapping_sub(prev);
                    prev = ordered;
                    zigzag(delta)
                })
                .collect()
        }
        _ => values.to_vec(),
    }
}

fn untransform(values: &mut [u32], kind: u8) {
    match kind {
        DELTA => {
            let mut prev = 0u32;
            for value in values.iter_mut() {
                prev = prev.wrapping_add(unzigzag(*value));
                *value = prev;
            }
        }
        ORDERED => {
            let mut prev = 0u32;
            for value in values.iter_mut() {
                prev = prev.wrapping_add(unzigzag(*value));
                *value = from_ordered(prev);
            }
        }
        _ => {}
    }
}

/// The smallest encoding of transformed values, as a method byte and its data.
fn encode_body(values: &[u32]) -> (u8, Vec<u8>) {
    let count = values.len();
    let mut or = 0u32;
    let mut varint_bytes = 0usize;
    let mut set = FxHashSet::default();
    let mut dict_ok = true;
    for &value in values {
        or |= value;
        varint_bytes += varint_len(value);
        if dict_ok {
            set.insert(value);
            if set.len() > 256 {
                dict_ok = false;
                set.clear();
            }
        }
    }
    if dict_ok && set.len() == 1 {
        let value = values.first().copied().unwrap_or(0);
        return (CONST, value.to_le_bytes().to_vec());
    }
    let width = u32::BITS - or.leading_zeros();
    let mut best = if width < 32 {
        let size = 1 + (count * width as usize).div_ceil(8);
        (BITPACK, size)
    } else {
        (RAW, 4 * count)
    };
    if varint_bytes < best.1 {
        best = (VARINT, varint_bytes);
    }
    let mut dict = Vec::new();
    if dict_ok {
        dict.extend(set.into_iter());
        dict.sort_unstable();
        let index_width = bits_needed(dict.len());
        let mut header = 1 + varint_len(dict[0]);
        for pair in dict.windows(2) {
            header += varint_len(pair[1].wrapping_sub(pair[0]));
        }
        let size = header + 1 + (count * index_width as usize).div_ceil(8);
        if size < best.1 {
            best = (DICT, size);
        }
    }
    let method = best.0;
    let data = match method {
        CONST => unreachable!(),
        DICT => {
            let mut out = Vec::with_capacity(best.1);
            let count_byte = if dict.len() == 256 {
                0
            } else {
                dict.len() as u8
            };
            out.push(count_byte);
            put_varint(&mut out, dict[0]);
            for pair in dict.windows(2) {
                put_varint(&mut out, pair[1].wrapping_sub(pair[0]));
            }
            let index_width = bits_needed(dict.len());
            out.push(index_width as u8);
            let mut bits = BitWriter::new(count * index_width as usize / 8 + 1);
            for &value in values {
                let index = dict
                    .binary_search(&value)
                    .expect("dictionary holds every value");
                bits.put(index as u32, index_width);
            }
            out.extend(bits.finish());
            out
        }
        BITPACK => {
            let mut out = Vec::with_capacity(best.1);
            out.push(width as u8);
            let mut bits = BitWriter::new(count * width as usize / 8 + 1);
            for &value in values {
                bits.put(value, width);
            }
            out.extend(bits.finish());
            out
        }
        VARINT => {
            let mut out = Vec::with_capacity(best.1);
            for &value in values {
                put_varint(&mut out, value);
            }
            out
        }
        _ => {
            let mut out = Vec::with_capacity(4 * count);
            for &value in values {
                out.extend_from_slice(&value.to_le_bytes());
            }
            out
        }
    };
    (method, data)
}

fn encode_column(values: &[u32], kind: ColumnKind) -> Vec<u8> {
    let transforms: &[u8] = match kind {
        ColumnKind::Plain => &[NONE],
        ColumnKind::Integer => &[NONE, DELTA],
        ColumnKind::Float => &[NONE, ORDERED],
    };
    let mut best: Option<(u8, u8, Vec<u8>)> = None;
    for &kind in transforms {
        let transformed = transform(values, kind);
        let (method, data) = encode_body(&transformed);
        let better = match &best {
            None => true,
            Some((_, best_method, best_data)) => {
                let size = data.len();
                size < best_data.len()
                    || (size == best_data.len() && method_rank(method) < method_rank(*best_method))
            }
        };
        if better {
            best = Some((kind, method, data));
        }
    }
    let (kind, method, data) = best.unwrap_or((NONE, CONST, Vec::new()));
    let mut out = Vec::with_capacity(2 + data.len());
    out.push(kind);
    out.push(method);
    out.extend_from_slice(&data);
    out
}

fn method_rank(method: u8) -> u8 {
    match method {
        CONST => 0,
        DICT => 1,
        BITPACK => 2,
        RAW => 3,
        _ => 4,
    }
}

/// Unpack `count` values of `width` bits (1..=8) from a two-byte window per value.
fn unpack_small(bytes: &[u8], count: usize, width: u32, out: &mut Vec<u32>) {
    out.reserve(count);
    let mask = (1u32 << width) - 1;
    let mut bit = 0usize;
    for _ in 0..count {
        let byte = bit >> 3;
        let shift = (bit & 7) as u32;
        let lo = u32::from(bytes[byte]);
        let hi = if byte + 1 < bytes.len() {
            u32::from(bytes[byte + 1])
        } else {
            0
        };
        out.push(((lo | (hi << 8)) >> shift) & mask);
        bit += width as usize;
    }
}

fn decode_body(
    src: &[u8],
    pos: &mut usize,
    count: usize,
    method: u8,
    out: &mut Vec<u32>,
) -> Result<(), &'static str> {
    out.clear();
    match method {
        CONST => {
            let value = get_u32(src, pos)?;
            out.resize(count, value);
        }
        DICT => {
            let stored = get_u8(src, pos)?;
            let entries = if stored == 0 { 256 } else { stored as usize };
            let mut dict = [0u32; 256];
            let mut prev = 0u32;
            for (index, slot) in dict.iter_mut().enumerate().take(entries) {
                let delta = get_varint(src, pos)?;
                prev = if index == 0 {
                    delta
                } else {
                    prev.wrapping_add(delta)
                };
                *slot = prev;
            }
            let width = u32::from(get_u8(src, pos)?);
            let needed = (count * width as usize).div_ceil(8);
            let bytes = src.get(*pos..*pos + needed).ok_or("dictionary bits eof")?;
            *pos += needed;
            if width == 0 {
                out.resize(count, dict[0]);
            } else if width <= 8 {
                unpack_small(bytes, count, width, out);
                for value in out.iter_mut() {
                    *value = dict[*value as usize];
                }
            } else {
                let mut reader = BitReader::new(bytes);
                out.reserve(count);
                for _ in 0..count {
                    let index = reader.get(width) as usize;
                    out.push(dict[index]);
                }
            }
        }
        BITPACK => {
            let width = u32::from(get_u8(src, pos)?);
            let needed = (count * width as usize).div_ceil(8);
            let bytes = src.get(*pos..*pos + needed).ok_or("bitpack eof")?;
            *pos += needed;
            if width == 0 {
                out.resize(count, 0);
            } else if width <= 8 {
                unpack_small(bytes, count, width, out);
            } else {
                let mut reader = BitReader::new(bytes);
                out.reserve(count);
                for _ in 0..count {
                    out.push(reader.get(width));
                }
            }
        }
        VARINT => {
            out.reserve(count);
            for _ in 0..count {
                out.push(get_varint(src, pos)?);
            }
        }
        RAW => {
            let bytes = src.get(*pos..*pos + 4 * count).ok_or("raw eof")?;
            *pos += 4 * count;
            out.reserve(count);
            for word in bytes.chunks_exact(4) {
                out.push(u32::from_le_bytes([word[0], word[1], word[2], word[3]]));
            }
        }
        _ => return Err("unknown method"),
    }
    Ok(())
}

/// Freeze records into one buffer, in chunks of `T::CHUNK` records.
pub(super) fn freeze<T: Pack>(records: &[T]) -> Box<[u8]> {
    let mut out = Vec::new();
    out.extend_from_slice(&(records.len() as u32).to_le_bytes());
    let mut columns: Vec<Vec<u32>> = (0..T::COLUMNS)
        .map(|_| Vec::with_capacity(T::CHUNK))
        .collect();
    for chunk in records.chunks(T::CHUNK) {
        out.extend_from_slice(&(chunk.len() as u16).to_le_bytes());
        for column in &mut columns {
            column.clear();
        }
        for record in chunk {
            T::extract(record, &mut columns);
        }
        for (index, column) in columns.iter().enumerate() {
            let encoded = encode_column(column, T::kind(index));
            out.extend_from_slice(&encoded);
        }
    }
    out.into_boxed_slice()
}

/// Thaw a buffer from `freeze` into `out`, replacing its contents.
pub(super) fn thaw<T: Pack>(bytes: &[u8], out: &mut Vec<T>) -> Result<(), &'static str> {
    out.clear();
    let mut pos = 0usize;
    let total = get_u32(bytes, &mut pos)? as usize;
    out.reserve(total);
    let mut column: Vec<u32> = Vec::with_capacity(T::CHUNK);
    let mut read = 0usize;
    while read < total {
        let count = usize::from(get_u16(bytes, &mut pos)?);
        if count == 0 || read + count > total {
            return Err("bad chunk length");
        }
        let start = out.len();
        out.resize(start + count, T::blank());
        for column_index in 0..T::COLUMNS {
            let kind = get_u8(bytes, &mut pos)?;
            let method = get_u8(bytes, &mut pos)?;
            decode_body(bytes, &mut pos, count, method, &mut column)?;
            if kind != NONE {
                if kind != DELTA && kind != ORDERED {
                    return Err("unknown transform");
                }
                untransform(&mut column, kind);
            }
            T::write_column(&mut out[start..start + count], column_index, &column);
        }
        read += count;
    }
    if pos != bytes.len() {
        return Err("trailing bytes");
    }
    Ok(())
}

enum Chunk<T> {
    Live(Vec<T>),
    Frozen(Box<[u8]>),
}

/// A list like `Chunks`, but a chunk can be frozen. Reading a frozen chunk thaws it into one
/// scratch buffer; writing thaws the chunk in place.
pub(super) struct FrozenChunks<T: Pack> {
    chunks: Vec<Chunk<T>>,
    len: usize,
    scratch: RefCell<Scratch<T>>,
}

struct Scratch<T> {
    index: Option<usize>,
    values: Vec<T>,
}

impl<T: Pack> Default for FrozenChunks<T> {
    fn default() -> Self {
        Self {
            chunks: Vec::new(),
            len: 0,
            scratch: RefCell::new(Scratch {
                index: None,
                values: Vec::new(),
            }),
        }
    }
}

impl<T: Pack> FrozenChunks<T> {
    pub(super) fn push(&mut self, value: T) -> u32 {
        let index = self.len;
        if index.is_multiple_of(T::CHUNK) {
            self.chunks.push(Chunk::Live(Vec::with_capacity(T::CHUNK)));
        }
        if let Some(Chunk::Live(chunk)) = self.chunks.last_mut() {
            chunk.push(value);
        }
        self.len += 1;
        index as u32
    }

    pub(super) fn get(&self, index: u32) -> Option<T> {
        let index = index as usize;
        let chunk = index / T::CHUNK;
        let offset = index % T::CHUNK;
        match self.chunks.get(chunk)? {
            Chunk::Live(values) => values.get(offset).copied(),
            Chunk::Frozen(bytes) => {
                let mut scratch = self.scratch.borrow_mut();
                if scratch.index != Some(chunk) {
                    thaw(bytes, &mut scratch.values).ok()?;
                    scratch.index = Some(chunk);
                }
                scratch.values.get(offset).copied()
            }
        }
    }

    fn thaw_chunk(&mut self, chunk: usize) -> bool {
        match self.chunks.get(chunk) {
            Some(Chunk::Live(_)) => return true,
            Some(Chunk::Frozen(_)) => {}
            None => return false,
        }
        let Chunk::Frozen(bytes) =
            std::mem::replace(&mut self.chunks[chunk], Chunk::Live(Vec::new()))
        else {
            return false;
        };
        let mut values = Vec::with_capacity(T::CHUNK);
        if thaw(&bytes, &mut values).is_err() {
            self.chunks[chunk] = Chunk::Frozen(bytes);
            return false;
        }
        self.chunks[chunk] = Chunk::Live(values);
        true
    }

    pub(super) fn get_mut(&mut self, index: u32) -> Option<&mut T> {
        let index = index as usize;
        let chunk = index / T::CHUNK;
        if !self.thaw_chunk(chunk) {
            return None;
        }
        match self.chunks.get_mut(chunk)? {
            Chunk::Live(values) => values.get_mut(index % T::CHUNK),
            Chunk::Frozen(_) => None,
        }
    }

    pub(super) fn freeze_chunk(&mut self, chunk: usize) -> bool {
        let Some(Chunk::Live(values)) = self.chunks.get_mut(chunk) else {
            return self.chunks.get(chunk).is_some();
        };
        let bytes = freeze(values);
        self.scratch.borrow_mut().index = None;
        self.chunks[chunk] = Chunk::Frozen(bytes);
        true
    }

    pub(super) fn freeze_all(&mut self) {
        for chunk in 0..self.chunks.len() {
            self.freeze_chunk(chunk);
        }
    }

    pub(super) fn len(&self) -> u32 {
        self.len as u32
    }

    pub(super) fn bytes(&self) -> usize {
        self.chunks
            .iter()
            .map(|chunk| match chunk {
                Chunk::Live(values) => values.capacity() * std::mem::size_of::<T>(),
                Chunk::Frozen(bytes) => bytes.len(),
            })
            .sum::<usize>()
            + self.chunks.capacity() * std::mem::size_of::<Chunk<T>>()
    }
}
