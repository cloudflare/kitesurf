// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Collapsing empty auto-fit tracks and their line names.

use crate::style_extract::GridTrackList;

use super::{Axis, Item};

/// Reinsert collapsed auto-fit tracks as zero-sized tracks for computed-style reporting.
pub(super) fn expand_collapsed_tracks(
    sizes: &[f32],
    positions: &[f32],
    offset: usize,
    keep: &[bool],
) -> (Vec<f32>, Vec<f32>) {
    let kept = keep.iter().filter(|kept| **kept).count();
    let prefix = offset.min(sizes.len());
    let explicit_end = offset.saturating_add(kept).min(sizes.len());
    let mut out_sizes = sizes[..prefix].to_vec();
    let mut out_positions = positions[..prefix.min(positions.len())].to_vec();
    let mut src = offset;
    for &kept in keep {
        if kept {
            out_sizes.push(sizes.get(src).copied().unwrap_or(0.0));
            out_positions.push(positions.get(src).copied().unwrap_or(0.0));
            src += 1;
            continue;
        }
        let next = positions.get(src).copied();
        let end = positions.last().copied().unwrap_or(0.0) + sizes.last().copied().unwrap_or(0.0);
        out_sizes.push(0.0);
        out_positions.push(next.unwrap_or(end));
    }
    out_sizes.extend_from_slice(&sizes[explicit_end..]);
    out_positions.extend_from_slice(&positions[explicit_end.min(positions.len())..]);
    (out_positions, out_sizes)
}

pub(crate) fn collapsed_auto_fit(
    list: &GridTrackList,
    offset: usize,
    items: &[Item],
    axis: Axis,
    expanded_len: usize,
) -> Option<Vec<bool>> {
    let GridTrackList::AutoRepeat {
        auto_fit: true,
        before,
        repeated,
        after,
    } = list
    else {
        return None;
    };
    if repeated.is_empty() {
        return None;
    }
    let count = expanded_len.saturating_sub(before.len() + after.len()) / repeated.len();
    if count == 0 {
        return None;
    }
    let rep_start = before.len();
    let rep_end = (rep_start + count * repeated.len()).min(expanded_len);
    let mut occupied = vec![false; expanded_len];
    for item in items {
        let (start, span) = if axis == Axis::Columns {
            (item.x, item.col.span)
        } else {
            (item.y, item.row.span)
        };
        for idx in start..start.saturating_add(span) {
            if idx >= offset {
                let def_idx = idx - offset;
                if def_idx < expanded_len {
                    occupied[def_idx] = true;
                }
            }
        }
    }
    let mut keep = vec![true; expanded_len];
    let mut any_collapsed = false;
    for idx in rep_start..rep_end {
        if !occupied[idx] {
            keep[idx] = false;
            any_collapsed = true;
        }
    }
    any_collapsed.then_some(keep)
}
pub(crate) fn apply_auto_fit_collapse(
    keep: &[bool],
    offset: usize,
    items: &mut [Item],
    axis: Axis,
) -> usize {
    let mut prefix = vec![0usize; keep.len() + 1];
    for (idx, kept) in keep.iter().enumerate() {
        prefix[idx + 1] = prefix[idx] + usize::from(!kept);
    }
    let shift = |grid_idx: usize| -> usize {
        if grid_idx <= offset {
            return grid_idx;
        }
        let def_idx = (grid_idx - offset).min(keep.len());
        grid_idx - prefix[def_idx]
    };
    let kept_span = |start: usize, span: usize| -> usize {
        let mut kept = 0usize;
        for idx in start..start.saturating_add(span) {
            if idx < offset {
                kept += 1;
                continue;
            }
            let def_idx = idx - offset;
            if keep.get(def_idx).copied().unwrap_or(true) {
                kept += 1;
            }
        }
        kept.max(1)
    };
    let mut max_end = offset;
    for item in items.iter_mut() {
        let (start, span) = if axis == Axis::Columns {
            (item.x, item.col.span)
        } else {
            (item.y, item.row.span)
        };
        let new_start = shift(start);
        let new_span = kept_span(start, span);
        if axis == Axis::Columns {
            item.x = new_start;
            item.col.span = new_span;
        } else {
            item.y = new_start;
            item.row.span = new_span;
        }
        max_end = max_end.max(new_start + new_span);
    }
    max_end
}
