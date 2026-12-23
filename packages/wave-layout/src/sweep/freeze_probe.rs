// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Counts and checks for `freeze.rs`, run on the records of a finished sweep.

use std::fmt::Write as _;

use rustc_hash::FxHashSet;

use super::freeze::{freeze, thaw, FrozenChunks, Pack};
use super::probe::SweepProbe;
use super::record::{BlockRecord, Chunks, ParagraphRecord};

const BLOCK_NAMES: [&str; 16] = [
    "node",
    "parent",
    "end",
    "flags",
    "x",
    "y",
    "width",
    "height",
    "first_baseline",
    "last_baseline",
    "margin_top",
    "margin_bottom",
    "reach_top",
    "reach_bottom",
    "key0",
    "key1",
];

const PARAGRAPH_NAMES: [&str; 9] = [
    "block",
    "first",
    "lines",
    "y",
    "height",
    "first_baseline",
    "last_baseline",
    "widths0",
    "widths1",
];

fn block_fields(record: &BlockRecord) -> [u32; 16] {
    [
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
    ]
}

fn paragraph_fields(record: &ParagraphRecord) -> [u32; 9] {
    [
        record.block,
        record.first.raw(),
        record.lines,
        record.y.to_bits(),
        record.height.to_bits(),
        record.first_baseline.to_bits(),
        record.last_baseline.to_bits(),
        record.widths[0].to_bits(),
        record.widths[1].to_bits(),
    ]
}

fn same_block(a: &BlockRecord, b: &BlockRecord) -> bool {
    block_fields(a) == block_fields(b)
}

fn same_paragraph(a: &ParagraphRecord, b: &ParagraphRecord) -> bool {
    paragraph_fields(a) == paragraph_fields(b)
}

#[derive(Default)]
struct FieldCount {
    eq_prev: u64,
    distinct: u64,
    max_distinct: u64,
    max_delta_bits: u32,
    values: FxHashSet<u32>,
}

/// Counts per field of one list of records, in chunks of `chunk` records.
fn count<T: Copy>(
    names: &[&str],
    records: &Chunks<T>,
    chunk: usize,
    fields: impl Fn(&T) -> Vec<u32>,
) -> String {
    let mut counts: Vec<FieldCount> = names.iter().map(|_| FieldCount::default()).collect();
    let mut prev: Option<Vec<u32>> = None;
    let (mut total, mut chunks) = (0u64, 0u64);
    for record in records.iter() {
        let values = fields(record);
        if (total as usize).is_multiple_of(chunk) {
            for count in &mut counts {
                count.distinct += count.values.len() as u64;
                count.max_distinct = count.max_distinct.max(count.values.len() as u64);
                count.values.clear();
            }
            chunks += 1;
        }
        for (index, &value) in values.iter().enumerate() {
            let count = &mut counts[index];
            count.values.insert(value);
            if let Some(old) = prev.as_ref().and_then(|prev| prev.get(index)) {
                if *old == value {
                    count.eq_prev += 1;
                }
                let delta = value.wrapping_sub(*old) as i32;
                let zigzag = ((delta << 1) ^ (delta >> 31)) as u32;
                let bits = u32::BITS - zigzag.leading_zeros();
                count.max_delta_bits = count.max_delta_bits.max(bits);
            }
        }
        prev = Some(values);
        total += 1;
    }
    for count in &mut counts {
        count.distinct += count.values.len() as u64;
        count.max_distinct = count.max_distinct.max(count.values.len() as u64);
    }
    let chunks = chunks.max(1);
    let mut out = String::from("[");
    for (index, name) in names.iter().enumerate() {
        let count = &counts[index];
        if index > 0 {
            out.push(',');
        }
        let avg = count.distinct as f64 / chunks as f64;
        let _ = write!(
            out,
            "{{\"name\":\"{name}\",\"eqPrev\":{},\"avgDistinct\":{avg:.1},\
             \"maxDistinct\":{},\"maxDeltaBits\":{}}}",
            count.eq_prev, count.max_distinct, count.max_delta_bits
        );
    }
    out.push(']');
    out
}

/// Y predictors and NaN counts of the blocks and paragraphs.
fn extra(blocks: &Chunks<BlockRecord>, paragraphs: &Chunks<ParagraphRecord>) -> String {
    let (mut zero, mut prev_h, mut prev_hm, mut prev_hmm) = (0u64, 0u64, 0u64, 0u64);
    let (mut nan_first, mut nan_last) = (0u64, 0u64);
    let mut prev: Option<&BlockRecord> = None;
    for block in blocks.iter() {
        if block.y.to_bits() == 0 {
            zero += 1;
        }
        if block.first_baseline.is_nan() {
            nan_first += 1;
        }
        if block.last_baseline.is_nan() {
            nan_last += 1;
        }
        if let Some(old) = prev {
            let y = block.y.to_bits();
            if (old.y + old.height).to_bits() == y {
                prev_h += 1;
            }
            if (old.y + old.height + old.margin_bottom).to_bits() == y {
                prev_hm += 1;
            }
            if (old.y + old.height + old.margin_bottom + block.margin_top).to_bits() == y {
                prev_hmm += 1;
            }
        }
        prev = Some(block);
    }
    let mut para_prev: Option<&ParagraphRecord> = None;
    let (mut para_nan_first, mut para_nan_last, mut para_y_prev_h) = (0u64, 0u64, 0u64);
    for paragraph in paragraphs.iter() {
        if paragraph.first_baseline.is_nan() {
            para_nan_first += 1;
        }
        if paragraph.last_baseline.is_nan() {
            para_nan_last += 1;
        }
        if let Some(old) = para_prev {
            if (old.y + old.height).to_bits() == paragraph.y.to_bits() {
                para_y_prev_h += 1;
            }
        }
        para_prev = Some(paragraph);
    }
    format!(
        "{{\"yZero\":{zero},\"yPrevH\":{prev_h},\"yPrevHM\":{prev_hm},\"yPrevHMM\":{prev_hmm},\
         \"nanFirst\":{nan_first},\"nanLast\":{nan_last},\
         \"paraNanFirst\":{para_nan_first},\"paraNanLast\":{para_nan_last},\
         \"paraYPrevH\":{para_y_prev_h}}}"
    )
}

/// Field counts of the blocks and paragraphs of a finished sweep.
pub fn counts(probe: &SweepProbe) -> String {
    let records = probe.records();
    let block_chunk = 64 * 1024 / std::mem::size_of::<BlockRecord>().max(1);
    let paragraph_chunk = 64 * 1024 / std::mem::size_of::<ParagraphRecord>();
    let blocks = count(&BLOCK_NAMES, &records.blocks, block_chunk, |record| {
        block_fields(record).to_vec()
    });
    let paragraphs = count(
        &PARAGRAPH_NAMES,
        &records.paragraphs,
        paragraph_chunk,
        |record| paragraph_fields(record).to_vec(),
    );
    let extra = extra(&records.blocks, &records.paragraphs);
    format!(
        "{{\"blocks\":{},\"paragraphs\":{},\"blockChunk\":{block_chunk},\
         \"paragraphChunk\":{paragraph_chunk},\"blockFields\":{blocks},\
         \"paragraphFields\":{paragraphs},\"extra\":{extra}}}",
        records.blocks.len(),
        records.paragraphs.len(),
    )
}

fn block_records(probe: &SweepProbe) -> Vec<BlockRecord> {
    probe.records().blocks.iter().copied().collect()
}

fn paragraph_records(probe: &SweepProbe) -> Vec<ParagraphRecord> {
    probe.records().paragraphs.iter().copied().collect()
}

fn chunks_ok<T: Pack>(records: &[T], same: impl Fn(&T, &T) -> bool, bump: impl Fn(&mut T)) -> bool {
    let mut list: FrozenChunks<T> = FrozenChunks::default();
    for &record in records {
        list.push(record);
    }
    list.freeze_all();
    for (index, record) in records.iter().enumerate() {
        let Some(read) = list.get(index as u32) else {
            return false;
        };
        if !same(record, &read) {
            return false;
        }
    }
    let target = records.len() / 2;
    if target >= records.len() {
        return true;
    }
    let original = records[target];
    let Some(slot) = list.get_mut(target as u32) else {
        return false;
    };
    bump(slot);
    let changed = list
        .get(target as u32)
        .is_some_and(|read| !same(&original, &read));
    list.freeze_all();
    let still_changed = list
        .get(target as u32)
        .is_some_and(|read| !same(&original, &read));
    let mut others = true;
    for (index, record) in records.iter().enumerate() {
        if index != target
            && list
                .get(index as u32)
                .is_none_or(|read| !same(record, &read))
        {
            others = false;
        }
    }
    changed && still_changed && others && list.len() as usize == records.len()
}

/// Round trip check and sizes of the frozen blocks and paragraphs.
pub fn check(probe: &SweepProbe) -> String {
    let blocks = block_records(probe);
    let paragraphs = paragraph_records(probe);
    let block_bytes = blocks.len() * std::mem::size_of::<BlockRecord>();
    let paragraph_bytes = paragraphs.len() * std::mem::size_of::<ParagraphRecord>();
    let frozen_blocks = freeze(&blocks);
    let mut out_blocks = Vec::new();
    let block_ok = thaw(&frozen_blocks, &mut out_blocks).is_ok()
        && out_blocks.len() == blocks.len()
        && out_blocks
            .iter()
            .zip(&blocks)
            .all(|(a, b)| same_block(a, b));
    let frozen_paragraphs = freeze(&paragraphs);
    let mut out_paragraphs = Vec::new();
    let paragraph_ok = thaw(&frozen_paragraphs, &mut out_paragraphs).is_ok()
        && out_paragraphs.len() == paragraphs.len()
        && out_paragraphs
            .iter()
            .zip(&paragraphs)
            .all(|(a, b)| same_paragraph(a, b));
    let block_chunks_ok = chunks_ok(&blocks, same_block, |record| record.flags ^= 1);
    let paragraph_chunks_ok = chunks_ok(&paragraphs, same_paragraph, |record| record.lines ^= 1);
    let ratio = |frozen: usize, raw: usize| {
        if raw == 0 {
            0.0
        } else {
            raw as f64 / frozen.max(1) as f64
        }
    };
    format!(
        "{{\"blocks\":{{\"records\":{},\"bytes\":{block_bytes},\"frozen\":{},\
         \"ratio\":{:.2},\"ok\":{block_ok}}},\"paragraphs\":{{\"records\":{},\"bytes\":{paragraph_bytes},\
         \"frozen\":{},\"ratio\":{:.2},\"ok\":{paragraph_ok}}},\
         \"chunks\":{{\"blocksOk\":{block_chunks_ok},\"paragraphsOk\":{paragraph_chunks_ok}}}}}",
        blocks.len(),
        frozen_blocks.len(),
        ratio(frozen_blocks.len(), block_bytes),
        paragraphs.len(),
        frozen_paragraphs.len(),
        ratio(frozen_paragraphs.len(), paragraph_bytes),
    )
}

/// Timed loops. `reps` iterations run inside one call; the script divides the time by `reps`.
pub fn timed(probe: &SweepProbe, mode: u32, reps: u32) -> String {
    let reps = reps.max(1) as usize;
    let mut checksum = 0u64;
    match mode {
        2 => {
            let blocks = block_records(probe);
            for _ in 0..reps {
                checksum ^= freeze(&blocks).len() as u64;
            }
        }
        3 => {
            let blocks = block_records(probe);
            let frozen = freeze(&blocks);
            let mut out: Vec<BlockRecord> = Vec::new();
            for _ in 0..reps {
                if thaw(&frozen, &mut out).is_err() {
                    return String::from("{\"ok\":false}");
                }
                if let Some(last) = out.last() {
                    checksum ^= u64::from(last.flags);
                }
            }
        }
        4 => {
            let paragraphs = paragraph_records(probe);
            for _ in 0..reps {
                checksum ^= freeze(&paragraphs).len() as u64;
            }
        }
        5 => {
            let paragraphs = paragraph_records(probe);
            let frozen = freeze(&paragraphs);
            let mut out: Vec<ParagraphRecord> = Vec::new();
            for _ in 0..reps {
                if thaw(&frozen, &mut out).is_err() {
                    return String::from("{\"ok\":false}");
                }
                if let Some(last) = out.last() {
                    checksum ^= u64::from(last.lines);
                }
            }
        }
        6 => {
            let blocks: Vec<BlockRecord> = probe
                .records()
                .blocks
                .iter()
                .take(BlockRecord::CHUNK)
                .copied()
                .collect();
            for _ in 0..reps {
                checksum ^= freeze(&blocks).len() as u64;
            }
        }
        7 => {
            let blocks: Vec<BlockRecord> = probe
                .records()
                .blocks
                .iter()
                .take(BlockRecord::CHUNK)
                .copied()
                .collect();
            let frozen = freeze(&blocks);
            let mut out: Vec<BlockRecord> = Vec::new();
            for _ in 0..reps {
                if thaw(&frozen, &mut out).is_err() {
                    return String::from("{\"ok\":false}");
                }
                if let Some(last) = out.last() {
                    checksum ^= u64::from(last.flags);
                }
            }
        }
        8 => {
            let paragraphs: Vec<ParagraphRecord> = probe
                .records()
                .paragraphs
                .iter()
                .take(ParagraphRecord::CHUNK)
                .copied()
                .collect();
            for _ in 0..reps {
                checksum ^= freeze(&paragraphs).len() as u64;
            }
        }
        9 => {
            let paragraphs: Vec<ParagraphRecord> = probe
                .records()
                .paragraphs
                .iter()
                .take(ParagraphRecord::CHUNK)
                .copied()
                .collect();
            let frozen = freeze(&paragraphs);
            let mut out: Vec<ParagraphRecord> = Vec::new();
            for _ in 0..reps {
                if thaw(&frozen, &mut out).is_err() {
                    return String::from("{\"ok\":false}");
                }
                if let Some(last) = out.last() {
                    checksum ^= u64::from(last.lines);
                }
            }
        }
        _ => {}
    }
    format!("{{\"ok\":true,\"checksum\":\"{checksum:016x}\"}}")
}

/// Entry point for the debug export: 0 counts, 1 check and sizes, 2..9 timed loops.
pub fn probe(probe: &SweepProbe, mode: u32, reps: u32) -> String {
    match mode {
        0 => counts(probe),
        1 => check(probe),
        mode => timed(probe, mode, reps),
    }
}
