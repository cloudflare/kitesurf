// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Float exclusions of one block formatting context, indexed by where they end. Layout asks for
//! the space beside floats once per line and block, mostly below the floats that came first.
//! Running maxima find where the live floats start, and bounds over short runs skip the finished
//! ones that follow a tall float.

use super::{FloatBandSide, FloatExclusion};

const RUN: usize = 32;

/// Block extent that a run of [`RUN`] floats covers.
#[derive(Clone, Copy, Debug, PartialEq)]
struct RunBounds {
    start: f32,
    end: f32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct FloatIndex {
    floats: Vec<FloatExclusion>,
    /// Greatest block end of the left and right floats up to and including each index.
    ends: Vec<[f32; 2]>,
    runs: Vec<RunBounds>,
}

pub(super) fn block_end(exclusion: &FloatExclusion) -> f32 {
    exclusion.rect.origin.block + exclusion.rect.size.block
}

impl FloatIndex {
    pub(super) fn as_slice(&self) -> &[FloatExclusion] {
        &self.floats
    }
    pub(super) fn len(&self) -> usize {
        self.floats.len()
    }
    pub(super) fn push(&mut self, exclusion: FloatExclusion) {
        self.floats.push(exclusion);
        self.index_last(self.floats.len() - 1);
    }
    pub(super) fn truncate(&mut self, len: usize) {
        if len < self.floats.len() {
            self.floats.truncate(len);
            self.reindex(len);
        }
    }
    /// Move the floats from index `from` on by `delta` along the block axis.
    pub(super) fn shift(&mut self, from: usize, delta: f32) {
        if from == self.floats.len() || delta == 0.0 {
            return;
        }
        for exclusion in &mut self.floats[from..] {
            exclusion.rect.origin.block += delta;
        }
        self.reindex(from);
    }
    /// Greatest block end of the left and right floats among the first `len`.
    pub(super) fn ends_before(&self, len: usize) -> [f32; 2] {
        match len.min(self.ends.len()) {
            0 => [f32::NEG_INFINITY; 2],
            len => self.ends[len - 1],
        }
    }
    /// Smallest block start above `offset` among the floats in the index.
    pub(super) fn min_start_above(&self, offset: f32) -> f32 {
        let mut best = f32::INFINITY;
        for (index, run) in self.runs.iter().enumerate() {
            if run.end <= offset {
                continue;
            }
            if run.start > offset {
                best = best.min(run.start);
                continue;
            }
            let from = index * RUN;
            let to = (from + RUN).min(self.floats.len());
            for exclusion in &self.floats[from..to] {
                let start = exclusion.rect.origin.block;
                if start > offset {
                    best = best.min(start);
                }
            }
        }
        best
    }
    /// The floats that may end below `offset` and start above `limit`. Callers still test each.
    pub(super) fn candidates(
        &self,
        offset: f32,
        limit: f32,
    ) -> impl Iterator<Item = &FloatExclusion> {
        let first = self
            .ends
            .partition_point(|end| end[0].max(end[1]) <= offset);
        let run = first / RUN;
        self.runs[run.min(self.runs.len())..]
            .iter()
            .zip(self.floats[(run * RUN).min(self.floats.len())..].chunks(RUN))
            .filter(move |(bounds, _)| bounds.end > offset && bounds.start < limit)
            .flat_map(|(_, floats)| floats)
    }
    fn reindex(&mut self, from: usize) {
        let from = from / RUN * RUN;
        self.ends.truncate(from);
        self.runs.truncate(from / RUN);
        for index in from..self.floats.len() {
            self.index_last(index);
        }
    }
    /// Index the float at `index`, the first one that is not indexed yet.
    fn index_last(&mut self, index: usize) {
        let exclusion = &self.floats[index];
        let (start, end) = (exclusion.rect.origin.block, block_end(exclusion));
        let mut ends = self.ends_before(index);
        let side = match exclusion.side {
            FloatBandSide::Left => 0,
            FloatBandSide::Right => 1,
        };
        ends[side] = ends[side].max(end);
        self.ends.push(ends);
        if index.is_multiple_of(RUN) {
            self.runs.push(RunBounds { start, end });
        } else if let Some(run) = self.runs.last_mut() {
            run.start = run.start.min(start);
            run.end = run.end.max(end);
        }
    }
}
