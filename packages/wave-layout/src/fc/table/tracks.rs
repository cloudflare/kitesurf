// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Track edges, positions, spans, and the sharing out of extra row height.

use super::model::{Collapsed, Structure};
use super::{edges, padding_edges, E4};
use crate::style_extract::{BorderCollapse, BoxStyle};

#[rustfmt::skip]
pub(crate) fn table_edges(style: &BoxStyle, col: Option<&Collapsed>, basis: f32) -> (E4, E4, f32, f32) {
    let (padding, sx, sy) = match style.border_collapse() {
        BorderCollapse::Collapse => ([0.0; 4], 0.0, 0.0),
        BorderCollapse::Separate => (padding_edges(style, basis), style.border_spacing().0, style.border_spacing().1),
    };
    let border = col.map_or_else(|| edges(style.border), |g| g.outer());
    let border = if style.border_collapse() == BorderCollapse::Collapse { border.map(|w| w * 0.5) } else { border };
    (border, padding, sx, sy)
}
#[rustfmt::skip]
pub(crate) fn visible_tracks(collapsed: &[bool], count: usize) -> usize {
    (0..count).filter(|&i| !collapsed.get(i).copied().unwrap_or(false)).count()
}
#[rustfmt::skip]
pub(crate) fn track_spacing(gap: f32, visible: usize) -> f32 {
    gap * if visible == 0 { 2.0 } else { visible as f32 + 1.0 }
}
/// Where each track starts, and where the last one ends. A collapsed track has no size and no gap,
/// but every section keeps the gap to the one before it.
#[rustfmt::skip]
pub(crate) fn axis_positions(sizes: &[f32], collapsed: &[bool], origin: f32, gap: f32, starts_section: impl Fn(usize) -> bool) -> (Vec<f32>, f32) {
    let (mut out, mut cursor) = (Vec::with_capacity(sizes.len()), origin);
    let mut has_shown = false;
    for (i, &size) in sizes.iter().enumerate() {
        if i > 0 && starts_section(i) {
            cursor += gap;
            has_shown = false;
        }
        let is_collapsed = collapsed.get(i).copied().unwrap_or(false);
        if has_shown && !is_collapsed { cursor += gap; }
        out.push(cursor);
        if is_collapsed { continue; }
        cursor += size;
        has_shown = true;
    }
    (out, cursor)
}
#[rustfmt::skip]
pub(super) fn row_positions(st: &Structure, rows: &[f32], origin: f32, gap: f32) -> (Vec<f32>, f32) {
    axis_positions(rows, &st.collapsed_rows, origin, gap, |row| st.rows[row].1 != st.rows[row - 1].1)
}
#[rustfmt::skip]
#[inline]
pub(crate) fn spanned_size(sizes: &[f32], collapsed: &[bool], start: usize, span: usize, gap: f32) -> f32 {
    let end = (start + span).min(sizes.len());
    if start >= end { return 0.0; }
    let mut total = 0.0;
    let mut visible = 0usize;
    for i in start..end {
        if collapsed.get(i).copied().unwrap_or(false) { continue; }
        total += sizes[i];
        visible += 1;
    }
    // A cell that starts in a collapsed track also covers the gap behind it.
    let starts_hidden = collapsed.get(start).copied().unwrap_or(false);
    let gaps = if starts_hidden { visible } else { visible.saturating_sub(1) };
    total + gap * gaps as f32
}
#[rustfmt::skip]
pub(crate) fn distribute_row_extra(rows: &mut [f32], definite: &[bool], extra: f32) {
    if rows.is_empty() || extra <= 1e-4 { return; }
    let any_auto = rows.iter().enumerate().any(|(i, _)| !definite.get(i).copied().unwrap_or(false));
    let eligible = |i: usize| !any_auto || !definite.get(i).copied().unwrap_or(false);
    let sum: f32 = rows.iter().enumerate().filter(|(i, _)| eligible(*i)).map(|(_, h)| *h).sum();
    if sum > 0.0 {
        for (i, h) in rows.iter_mut().enumerate() {
            if eligible(i) { *h += extra * (*h / sum); }
        }
    } else {
        let count = rows.iter().enumerate().filter(|(i, _)| eligible(*i)).count();
        if count == 0 { return; }
        let share = extra / count as f32;
        for (i, h) in rows.iter_mut().enumerate() {
            if eligible(i) { *h += share; }
        }
    }
}
