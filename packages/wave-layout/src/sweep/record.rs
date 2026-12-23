// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! What the sweep keeps of a page: plain records in document order, in chunks that never move.

use std::mem::size_of;

use wave_dom::NodeId;

use crate::geometry::PhysicalRect;
use crate::round_grid::{snap, LAYOUT_UNIT};

/// No first or last baseline.
pub(super) const NO_BASELINE: f32 = f32::NAN;
/// The parent of the root.
pub(super) const NO_RECORD: u32 = u32::MAX;

/// The size and the effects come from the old engine.
pub(super) const RECORD_ISLAND: u32 = 1;
/// A float decided the place, which comes from the old engine.
pub(super) const RECORD_FLOATED: u32 = 1 << 1;
/// The block ends with content that the sweep cannot lay out, so its height is the old one.
pub(super) const RECORD_CUT: u32 = 1 << 2;
/// The margins of the block collapsed through it.
pub(super) const RECORD_THROUGH: u32 = 1 << 3;
pub(super) const RECORD_DEAD: u32 = 1 << 4;
pub(super) const RECORD_ANONYMOUS: u32 = 1 << 5;
/// An atomic inline box whose place comes from the line breaker, not the block flow.
pub(super) const RECORD_ATOMIC: u32 = 1 << 6;
/// Out of flow: it stands behind the flow range of its containing block and flow readers skip it.
pub(super) const RECORD_POSITIONED: u32 = 1 << 7;
/// A float of its formatting context ended below its top, so floats shape its lines or width.
pub(super) const RECORD_FLOATS_IN: u32 = 1 << 8;

/// One block. Its position is relative to the border box of its parent and is not rounded.
#[derive(Clone, Copy, Debug)]
pub(super) struct BlockRecord {
    pub(super) node: NodeId,
    pub(super) parent: u32,
    /// The record after the last one inside of this block, so that a reader can skip all of them.
    pub(super) end: u32,
    pub(super) flags: u32,
    pub(super) x: f32,
    pub(super) y: f32,
    pub(super) width: f32,
    pub(super) height: f32,
    pub(super) first_baseline: f32,
    pub(super) last_baseline: f32,
    /// The margins that act on the siblings, with those of the children that collapsed into them.
    pub(super) margin_top: f32,
    pub(super) margin_bottom: f32,
    /// How far the border boxes in this block reach, from its own top.
    pub(super) reach_top: f32,
    pub(super) reach_bottom: f32,
    /// Style and constraints. The halves keep the record at an alignment of four bytes.
    pub(super) key: [u32; 2],
}

/// Lines of one block. The text starts at `first`, and ends at the next block or with the parent.
#[derive(Clone, Copy, Debug)]
pub(super) struct ParagraphRecord {
    pub(super) block: u32,
    pub(super) first: NodeId,
    pub(super) lines: u32,
    pub(super) y: f32,
    pub(super) height: f32,
    pub(super) first_baseline: f32,
    pub(super) last_baseline: f32,
    /// The lines stay the same in this range of widths.
    pub(super) widths: [f32; 2],
}

/// An out-of-flow box that a line holds. Its own layout waits for the containing block and for the
/// line and offset in the paragraph that `quick.rs` has to return.
#[derive(Clone, Copy, Debug)]
pub(super) struct PositionedRecord {
    pub(super) node: NodeId,
    /// The record of the containing block, or the root for the viewport.
    pub(super) block: u32,
    /// The paragraph that holds the line, or `NO_RECORD` when the box is not in a line.
    pub(super) paragraph: u32,
    /// The line in that paragraph and the offset along it, both from the line breaker.
    pub(super) line: u32,
    pub(super) offset: f32,
    /// A flow static position is logical and relative to `origin`; otherwise it is relative to
    /// the containing block's border box.
    pub(super) position: Option<crate::context::OofStaticPosition>,
    /// The record of the box that holds the flow position, or `NO_RECORD` when it is final.
    pub(super) origin: u32,
    /// The position is a logical flow point relative to `origin`, not a physical point.
    pub(super) logical: bool,
    pub(super) done: bool,
}

const _: () = assert!(size_of::<BlockRecord>() == 64);
const _: () = assert!(size_of::<ParagraphRecord>() == 36);

const CHUNK_BYTES: usize = 64 * 1024;

/// A list that grows by whole chunks, so that growing copies nothing and leaves no hole behind.
#[derive(Debug)]
pub(super) struct Chunks<T> {
    chunks: Vec<Vec<T>>,
    len: usize,
}

impl<T> Default for Chunks<T> {
    fn default() -> Self {
        Self {
            chunks: Vec::new(),
            len: 0,
        }
    }
}

impl<T> Chunks<T> {
    const PER_CHUNK: usize = CHUNK_BYTES / size_of::<T>();

    pub(super) fn push(&mut self, value: T) -> u32 {
        let index = self.len;
        if index.is_multiple_of(Self::PER_CHUNK) {
            self.chunks.push(Vec::with_capacity(Self::PER_CHUNK));
        }
        if let Some(chunk) = self.chunks.last_mut() {
            chunk.push(value);
        }
        self.len += 1;
        index as u32
    }

    pub(super) fn get(&self, index: u32) -> Option<&T> {
        let index = index as usize;
        self.chunks
            .get(index / Self::PER_CHUNK)?
            .get(index % Self::PER_CHUNK)
    }

    pub(super) fn get_mut(&mut self, index: u32) -> Option<&mut T> {
        let index = index as usize;
        self.chunks
            .get_mut(index / Self::PER_CHUNK)?
            .get_mut(index % Self::PER_CHUNK)
    }

    pub(super) fn truncate(&mut self, len: u32) {
        let len = len as usize;
        self.chunks.truncate(len.div_ceil(Self::PER_CHUNK));
        if let Some(last) = self.chunks.last_mut() {
            last.truncate((len - 1) % Self::PER_CHUNK + 1);
        }
        self.len = len;
    }

    pub(super) fn len(&self) -> u32 {
        self.len as u32
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = &T> {
        self.chunks.iter().flatten()
    }

    pub(super) fn bytes(&self) -> usize {
        self.chunks.len() * Self::PER_CHUNK * size_of::<T>()
            + self.chunks.capacity() * size_of::<Vec<T>>()
    }
}

impl Chunks<BlockRecord> {
    pub(super) fn live(&self) -> impl Iterator<Item = (u32, &BlockRecord)> {
        let mut next = 0;
        std::iter::from_fn(move || loop {
            let index = next;
            let record = self.get(index)?;
            if record.flags & RECORD_DEAD == 0 {
                next += 1;
                return Some((index, record));
            }
            next = record.end;
        })
    }
}

/// Where a block is on the page, before and after rounding. Its children need both.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Origin {
    pub(super) exact: (f32, f32),
    pub(super) rounded: (f32, f32),
}

impl BlockRecord {
    pub(super) fn rect(&self) -> PhysicalRect {
        PhysicalRect {
            x: self.x,
            y: self.y,
            width: self.width,
            height: self.height,
        }
    }

    /// The rect that `round_grid` gives the fragment of this block, relative to its parent.
    pub(super) fn rounded(&self, parent: Origin) -> (PhysicalRect, Origin) {
        let round = |(x, y): (f32, f32)| (snap(x, LAYOUT_UNIT.0), snap(y, LAYOUT_UNIT.1));
        let exact = (parent.exact.0 + self.x, parent.exact.1 + self.y);
        let far = round((exact.0 + self.width, exact.1 + self.height));
        let rounded = round(exact);
        let rect = PhysicalRect {
            x: rounded.0 - parent.rounded.0,
            y: rounded.1 - parent.rounded.1,
            width: (far.0 - rounded.0).max(0.0),
            height: (far.1 - rounded.1).max(0.0),
        };
        (rect, Origin { exact, rounded })
    }
}
