// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Container and item baselines that grid rows and columns align to.

use crate::fc::LayoutCtx;
use crate::geometry::WritingMode;
use crate::style_extract::AlignValue;

use super::Laid;

pub(super) fn container_baseline(
    ctx: &LayoutCtx<'_>,
    laid: &[Laid],
    last: bool,
    mode: WritingMode,
) -> Option<f32> {
    let row = if last {
        laid.iter().map(|c| c.row).max()?
    } else {
        laid.iter().map(|c| c.row).min()?
    };
    let aligned = if last {
        AlignValue::LastBaseline
    } else {
        AlignValue::Baseline
    };
    let mut aligned_pos: Option<f32> = None;
    let mut fallback: Option<f32> = None;
    for child in laid.iter().filter(|c| c.row == row) {
        let pos = if mode.is_vertical() {
            child.y
                + if last {
                    child.last_baseline
                } else {
                    child.baseline
                }
        } else {
            let Some(fragment) = ctx.fragments.get(child.id) else {
                continue;
            };
            fragment.border_rect.y
                + if last {
                    child.last_baseline
                } else {
                    child.baseline
                }
        };
        if child.align_b == aligned && !child.auto_bm {
            aligned_pos = Some(aligned_pos.map_or(pos, |value| value.max(pos)));
        }
        if last {
            fallback = Some(pos);
        } else {
            fallback.get_or_insert(pos);
        }
    }
    aligned_pos.or(fallback)
}

/// For each row, the largest distance its aligned items keep between their baseline and the
/// row's start, or its end for last baselines.
pub(super) fn row_baselines(
    items: &[Laid],
    rows: usize,
    last: bool,
) -> Vec<Vec<(WritingMode, f32)>> {
    let target = if last {
        AlignValue::LastBaseline
    } else {
        AlignValue::Baseline
    };
    let mut out: Vec<Vec<(WritingMode, f32)>> = vec![Vec::new(); rows];
    for i in items.iter().filter(|i| i.align_b == target) {
        if let Some(groups) = out.get_mut(if last { i.last_row } else { i.row }) {
            let value = if last {
                i.block - i.last_baseline + i.bm[1]
            } else {
                i.bm[0] + i.baseline
            };
            if let Some((_, existing)) = groups.iter_mut().find(|(mode, _)| *mode == i.mode) {
                *existing = existing.max(value);
            } else {
                groups.push((i.mode, value));
            }
        }
    }
    out
}

/// For each column, the largest distance its aligned items keep between their baseline and the
/// column's start, or its end for the items that share a group there.
pub(super) fn col_inline_baselines(
    items: &[Laid],
    cols: usize,
    end: bool,
) -> Vec<Vec<(WritingMode, f32)>> {
    let mut out: Vec<Vec<(WritingMode, f32)>> = vec![Vec::new(); cols];
    for i in items
        .iter()
        .filter(|i| i.inline_baseline_aligned() && i.inline_end_group == end)
    {
        let col = if end { i.last_col } else { i.col };
        if let Some(groups) = out.get_mut(col) {
            let value = if end {
                i.inline - i.inline_baseline + i.im[1]
            } else {
                i.im[0] + i.inline_baseline
            };
            if let Some((_, existing)) = groups.iter_mut().find(|(mode, _)| *mode == i.mode) {
                *existing = existing.max(value);
            } else {
                groups.push((i.mode, value));
            }
        }
    }
    out
}
