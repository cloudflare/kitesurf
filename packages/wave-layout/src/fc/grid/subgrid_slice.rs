// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Slices of a parent grid's tracks that a subgrid inherits.

use crate::context::SubgridTracks;

pub(super) fn subgrid_slice(v: &[f32], start: usize, span: usize, gutter: f32) -> SubgridTracks {
    let end = start.saturating_add(span).min(v.len());
    SubgridTracks {
        track_sizes: v.get(start..end).unwrap_or(&[]).to_vec(),
        gutter,
    }
}
/// The gap between adjacent tracks after the parent distributed free space.
pub(super) fn slice_gutter(
    sizes: &[f32],
    positions: &[f32],
    start: usize,
    span: usize,
    gap: f32,
) -> f32 {
    if span > 1 && start + 1 < positions.len() && start < sizes.len() {
        (positions[start + 1] - positions[start] - sizes[start]).max(0.0)
    } else {
        gap
    }
}
pub(super) fn push_gap_entry(
    list: &mut Vec<(i32, usize, f32)>,
    start: i32,
    count: usize,
    delta: f32,
) {
    list.push((start, count, delta));
}
pub(super) fn gap_extra_at(list: &[(i32, usize, f32)], line: usize) -> f32 {
    if line == 0 {
        return 0.0;
    }
    let line = line as i32;
    list.iter()
        .filter(|&&(start, count, _)| start < line && line < start + count as i32)
        .map(|&(_, _, delta)| delta)
        .sum()
}
/// The tracks of a subgrid that starts or ends at a line where it leaves room for a gap.
pub(super) fn without_edge_gaps(mut slice: SubgridTracks, extra: [f32; 2]) -> SubgridTracks {
    if let Some(first) = slice.track_sizes.first_mut() {
        *first -= extra[0];
    }
    if let Some(last) = slice.track_sizes.last_mut() {
        *last -= extra[1];
    }
    slice
}
pub(super) fn reverse_subgrid(slice: SubgridTracks, reversed: bool) -> SubgridTracks {
    if reversed {
        SubgridTracks {
            track_sizes: slice.track_sizes.into_iter().rev().collect(),
            gutter: slice.gutter,
        }
    } else {
        slice
    }
}
