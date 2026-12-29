// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Row track spans and definite row sizes for grid items.

use crate::style_extract::{layout_length, TrackSize};

use super::{fixed_track_px, percent_length};

pub(super) fn at(v: &[f32], i: usize, fallback: f32) -> f32 {
    v.get(i).copied().unwrap_or(fallback)
}
pub(crate) fn span_size(v: &[f32], start: usize, span: usize, gap: f32) -> f32 {
    let end = start.saturating_add(span).min(v.len());
    if start >= end {
        0.0
    } else {
        (v[start..end].iter().sum::<f32>() + gap * (end - start - 1) as f32).max(0.0)
    }
}
pub(super) fn row_span_size(v: &[f32], start: usize, span: usize, gap: f32) -> Option<f32> {
    let end = start.saturating_add(span).min(v.len());
    (start < end).then(|| span_size(v, start, span, gap))
}
pub(super) fn area_span(
    sizes: &[f32],
    positions: &[f32],
    start: usize,
    span: usize,
    gap: f32,
    fallback: f32,
) -> (f32, f32) {
    let origin = at(positions, start, fallback);
    let end = start.saturating_add(span).min(sizes.len());
    if start >= end {
        return (origin, 0.0);
    }
    let mut size = 0.0;
    for i in start..end {
        size += sizes[i];
        if i + 1 < end {
            let step = positions
                .get(i + 1)
                .map_or(sizes[i] + gap, |&next| next - positions[i]);
            size += (step - sizes[i]).max(0.0);
        }
    }
    (origin, size.max(0.0))
}
pub(super) fn fixed_row_tracks(defs: &[TrackSize], basis: Option<f32>) -> Vec<Option<f32>> {
    defs.iter()
        .map(|track| match track {
            TrackSize::Px(value) => Some((*value).max(0.0)),
            TrackSize::Percent(_) | TrackSize::Calc { .. } | TrackSize::Math(_) => {
                fixed_track_px(track, basis)
            }
            _ => None,
        })
        .collect()
}

/// Per-row block sizes when every track is px, percent or fr and the block size is definite.
pub(crate) fn item_row_tracks(
    defs: &[TrackSize],
    count: usize,
    gap: f32,
    available: Option<f32>,
) -> Vec<Option<f32>> {
    let count = count.max(1);
    if let Some(sizes) = definite_row_sizes(defs, count, gap, available) {
        return sizes.into_iter().map(Some).collect();
    }
    let mut out = fixed_row_tracks(defs, available);
    out.resize(count, None);
    out
}

/// Resolved row track sizes when every track is definite (px, percent or fr).
pub(super) fn definite_row_sizes(
    defs: &[TrackSize],
    count: usize,
    gap: f32,
    available: Option<f32>,
) -> Option<Vec<f32>> {
    let count = count.max(1);
    let mut sizes = vec![0.0; count];
    let (mut flex, mut fixed) = (0.0, 0.0);
    for i in 0..count {
        match defs.get(i).unwrap_or(&TrackSize::Auto) {
            TrackSize::Px(v) => {
                sizes[i] = v.max(0.0);
                fixed += sizes[i];
            }
            TrackSize::Percent(v) => {
                let avail = available?;
                sizes[i] = percent_length(avail, *v).max(0.0);
                fixed += sizes[i];
            }
            TrackSize::Calc { px, pct } => {
                let avail = available?;
                sizes[i] = layout_length(px + avail * pct).max(0.0);
                fixed += sizes[i];
            }
            TrackSize::Math(math) => {
                sizes[i] = math.resolve(available?).max(0.0);
                fixed += sizes[i];
            }
            TrackSize::Fr(v) => flex += v.max(0.0),
            _ => return None,
        }
    }
    if flex > 0.0 {
        let avail = available?;
        let gaps = gap * count.saturating_sub(1) as f32;
        let unit = (avail - gaps - fixed).max(0.0) / flex;
        for i in 0..count {
            if let Some(TrackSize::Fr(v)) = defs.get(i) {
                sizes[i] = unit * v.max(0.0);
            }
        }
    }
    Some(sizes)
}
pub(crate) fn row_span_basis(
    fixed: &[Option<f32>],
    start: usize,
    span: usize,
    gap: f32,
) -> Option<f32> {
    let end = start.saturating_add(span).min(fixed.len());
    if start >= end {
        return None;
    }
    let mut total = 0.0;
    for value in &fixed[start..end] {
        total += (*value)?;
    }
    Some(total + gap * (end - start - 1) as f32)
}
