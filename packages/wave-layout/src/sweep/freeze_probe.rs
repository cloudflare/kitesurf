// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Counts and checks for `freeze.rs`, run on the records of a finished sweep.

use std::fmt::Write as _;

use rustc_hash::FxHashSet;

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

struct FieldCount {
    eq_prev: u64,
    distinct: u64,
    max_distinct: u64,
    max_delta_bits: u32,
    values: FxHashSet<u32>,
}

impl Default for FieldCount {
    fn default() -> Self {
        Self {
            eq_prev: 0,
            distinct: 0,
            max_distinct: 0,
            max_delta_bits: 0,
            values: FxHashSet::default(),
        }
    }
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
        if total as usize % chunk == 0 {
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
    let block_chunk = std::mem::size_of::<BlockRecord>();
    let block_chunk = 64 * 1024 / block_chunk.max(1);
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

/// Entry point for the debug export. Mode 0 prints field counts.
pub fn probe(probe: &SweepProbe, mode: u32, _reps: u32) -> String {
    match mode {
        0 => counts(probe),
        _ => String::from("{}"),
    }
}
