// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Expanding grid track lists and repeating track counts.

use crate::context::SubgridTracks;
use crate::geometry::{Direction, WritingMode};
use crate::style_extract::{layout_length, percent_of, BoxStyle, DisplayMode, GridTrackList, TrackSize};

use super::{add, logical, logical_margins, Axis, MAX_GRID_LINE};

pub(crate) fn auto_tracks<'a>(style: &'a BoxStyle, axis: Axis) -> &'a [TrackSize] {
    let single = match axis {
        Axis::Columns => style.grid_auto_columns(),
        Axis::Rows => style.grid_auto_rows(),
    };
    let list = style.grid_rare().map(|grid| match axis {
        Axis::Columns => grid.auto_columns.as_slice(),
        Axis::Rows => grid.auto_rows.as_slice(),
    });
    match list {
        Some(list) if !list.is_empty() => list,
        _ => std::slice::from_ref(single),
    }
}

pub(crate) fn area_extent(style: &BoxStyle, axis: Axis) -> usize {
    style.grid_rare().map_or(0, |grid| match axis {
        Axis::Columns => usize::from(grid.area_extent.0),
        Axis::Rows => usize::from(grid.area_extent.1),
    })
}

pub(crate) fn auto_repeat_iterations(style: &BoxStyle, axis: Axis, expanded_len: usize) -> usize {
    let list = match axis {
        Axis::Columns => style.grid_template_columns(),
        Axis::Rows => style.grid_template_rows(),
    };
    match list {
        GridTrackList::AutoRepeat {
            before,
            repeated,
            after,
            ..
        } if !repeated.is_empty() => {
            expanded_len.saturating_sub(before.len() + after.len()) / repeated.len()
        }
        _ => 0,
    }
}

pub(super) fn percent_length(basis: f32, pct: f32) -> f32 {
    layout_length(percent_of(basis, pct))
}

pub(super) fn fixed_track_px(track: &TrackSize, basis: Option<f32>) -> Option<f32> {
    match track {
        TrackSize::Px(px) => Some(*px),
        TrackSize::Percent(pct) => basis.map(|basis| percent_length(basis, *pct).max(0.0)),
        TrackSize::Calc { px, pct } if *pct == 0.0 || basis.is_some() => {
            Some(layout_length(px + basis.unwrap_or(0.0) * pct).max(0.0))
        }
        TrackSize::Math(math) => basis.map(|basis| math.resolve(basis).max(0.0)),
        TrackSize::MinMax(min, _) => fixed_track_px(min, basis),
        _ => None,
    }
}
fn auto_repeat_px(track: &TrackSize, basis: f32) -> Option<f32> {
    match track {
        TrackSize::Px(px) => Some((*px).max(0.0)),
        TrackSize::Percent(pct) => Some(percent_length(basis, *pct).max(0.0)),
        TrackSize::Calc { px, pct } => Some(layout_length(px + basis * pct).max(0.0)),
        TrackSize::Math(math) => Some(math.resolve(basis).max(0.0)),
        TrackSize::MinMax(min, max) => {
            let min_px = auto_repeat_px(min, basis);
            match auto_repeat_px(max, basis) {
                Some(max_px) => Some(max_px.max(min_px.unwrap_or(0.0))),
                None => min_px,
            }
        }
        _ => None,
    }
}

fn auto_repeat_count(
    repeated: &[TrackSize],
    before: &[TrackSize],
    after: &[TrackSize],
    pct_basis: Option<f32>,
    max_size: Option<f32>,
    min_size: Option<f32>,
    gap: f32,
) -> usize {
    if repeated.is_empty() {
        return 1;
    }
    let Some(size) = max_size.or(min_size) else {
        return 1;
    };
    let round_up = max_size.is_none();
    let basis = pct_basis.unwrap_or(size);
    let fixed = |tracks: &[TrackSize]| {
        tracks
            .iter()
            .filter_map(|t| auto_repeat_px(t, basis))
            .sum::<f32>()
    };
    let repeat_sum: f32 = repeated
        .iter()
        .map(|t| auto_repeat_px(t, basis).unwrap_or(0.0))
        .sum();
    // Every repeated track counts as at least one pixel wide.
    let repeat_sum = repeat_sum.max(repeated.len() as f32);
    let fixed_non_repeat = fixed(before) + fixed(after);
    let fixed_count = before.len() + after.len();
    let gap = gap.max(0.0);
    let denominator = repeat_sum + gap * repeated.len() as f32;
    if denominator <= 0.0 {
        return 1;
    }
    let numerator = size - fixed_non_repeat - gap * (fixed_count as f32 - 1.0);
    let raw = (numerator / denominator).max(0.0);
    let count = if round_up {
        raw.ceil() as usize
    } else {
        raw.floor() as usize
    };
    count.clamp(1, (MAX_GRID_LINE / repeated.len().max(1)).max(1))
}
pub(crate) fn track_pct(t: &TrackSize) -> bool {
    match t {
        TrackSize::Percent(v) => *v != 0.0,
        TrackSize::Calc { pct, .. } => *pct != 0.0,
        TrackSize::Math(_) => true,
        TrackSize::MinMax(a, b) => track_pct(a) || track_pct(b),
        _ => false,
    }
}
/// Whether an item takes over tracks of its grid. `subgrid` means nothing on other boxes.
pub(super) fn is_subgrid_in(style: &BoxStyle, axis: Axis) -> bool {
    let list = match axis {
        Axis::Columns => style.grid_template_columns(),
        Axis::Rows => style.grid_template_rows(),
    };
    matches!(style.display, DisplayMode::Grid | DisplayMode::InlineGrid)
        && matches!(list, GridTrackList::Subgrid)
}

pub(crate) fn expanded_tracks(
    list: &GridTrackList,
    pct_basis: Option<f32>,
    max_basis: Option<f32>,
    min_basis: Option<f32>,
    gap: f32,
) -> Vec<TrackSize> {
    match list {
        GridTrackList::Tracks(v) => v.to_vec(),
        GridTrackList::AutoRepeat {
            before,
            repeated,
            after,
            ..
        } => {
            let count = auto_repeat_count(
                repeated, before, after, pct_basis, max_basis, min_basis, gap,
            );
            let mut out = before.to_vec();
            for _ in 0..count {
                out.extend(repeated.iter().cloned());
            }
            out.extend(after.iter().cloned());
            out
        }
        GridTrackList::Subgrid => Vec::new(),
    }
}
pub(crate) fn track_count(
    list: &GridTrackList,
    parent: Option<&SubgridTracks>,
    basis: Option<f32>,
    max_basis: Option<f32>,
    min_basis: Option<f32>,
    gap: f32,
) -> usize {
    match list {
        GridTrackList::Tracks(v) => v.len(),
        GridTrackList::AutoRepeat { .. } => {
            expanded_tracks(list, basis, max_basis, min_basis, gap).len()
        }
        GridTrackList::Subgrid => parent.map_or(0, |v| v.track_sizes.len()),
    }
}
pub(super) fn subgrid<'a>(
    list: &GridTrackList,
    parent: Option<&'a SubgridTracks>,
) -> Option<&'a SubgridTracks> {
    matches!(list, GridTrackList::Subgrid)
        .then_some(parent)
        .flatten()
}

pub(super) fn subgrid_content_tracks(
    parent: &SubgridTracks,
    style: &BoxStyle,
    mode: WritingMode,
    dir: Direction,
    axis: Axis,
    basis: Option<f32>,
) -> SubgridTracks {
    let mut sizes = parent.track_sizes.clone();
    if sizes.is_empty() {
        return SubgridTracks {
            track_sizes: sizes,
            gutter: parent.gutter,
        };
    }
    let p = style.padding().map(|v| v.resolve_or_zero(basis).max(0.0));
    let b = style.border.map(|v| v.max(0.0));
    let pb = logical(add(p, b), mode, dir);
    let m = logical_margins(style.margin, basis, mode, dir);
    let (start, end) = match axis {
        Axis::Columns => (
            pb.inline_start + m.inline_start.unwrap_or(0.0),
            pb.inline_end + m.inline_end.unwrap_or(0.0),
        ),
        Axis::Rows => (
            pb.block_start + m.block_start.unwrap_or(0.0),
            pb.block_end + m.block_end.unwrap_or(0.0),
        ),
    };
    let last = sizes.len() - 1;
    sizes[0] -= start;
    sizes[last] -= end;
    SubgridTracks {
        track_sizes: sizes,
        gutter: parent.gutter,
    }
}
