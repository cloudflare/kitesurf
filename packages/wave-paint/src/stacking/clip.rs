// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Rounded clip intersection and clip-rect helpers for the stacking plan.
use wave_layout::geometry::{PhysicalPoint, PhysicalRect};
use wave_layout::view::{LayoutView, Piece, Rounded};

use crate::borders_shadows::CornerRadius;

use super::fragments::{ClipIndex, FragmentState};
use super::plan::ClipInfo;
use super::scratch::{CORNER_EPSILON, UNCLIPPED_REACH};

fn near(a: f32, b: f32) -> bool {
    (a - b).abs() <= CORNER_EPSILON
}

fn rect_edges(r: PhysicalRect) -> (f32, f32, f32, f32) {
    (r.x, r.y, r.x + r.width, r.y + r.height)
}

fn active_corner(
    clip: ClipInfo,
    corner: usize,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
) -> CornerRadius {
    let (cx0, cy0, cx1, cy1) = rect_edges(clip.rect);
    let active = match corner {
        0 => near(x0, cx0) && near(y0, cy0),
        1 => near(x1, cx1) && near(y0, cy0),
        2 => near(x1, cx1) && near(y1, cy1),
        _ => near(x0, cx0) && near(y1, cy1),
    };
    if active {
        clip.radii
            .get(corner)
            .copied()
            .unwrap_or(CornerRadius::ZERO)
    } else {
        CornerRadius::ZERO
    }
}

pub(super) fn intersect_corner_radii(
    a: ClipInfo,
    b: ClipInfo,
    rect: PhysicalRect,
) -> [CornerRadius; 4] {
    if rect.width <= 0.0 || rect.height <= 0.0 {
        return [CornerRadius::ZERO; 4];
    }
    let (x0, y0, x1, y1) = rect_edges(rect);
    let mut out = [CornerRadius::ZERO; 4];
    for (index, slot) in out.iter_mut().enumerate() {
        let ca = active_corner(a, index, x0, y0, x1, y1);
        let cb = active_corner(b, index, x0, y0, x1, y1);
        *slot = CornerRadius::new(ca.rx.max(cb.rx), ca.ry.max(cb.ry));
    }
    out
}

pub(super) fn absolute_padding_rect(
    view: LayoutView,
    piece: Piece,
    origin: PhysicalPoint,
) -> Option<PhysicalRect> {
    let Rounded(border) = view.border_box(piece)?;
    let Rounded(padding) = view.padding_box(piece)?;
    Some(
        PhysicalRect {
            x: origin.x + padding.x - border.x,
            y: origin.y + padding.y - border.y,
            width: padding.width,
            height: padding.height,
        }
        .pixel_snapped(),
    )
}

pub(super) fn rect_is_empty(rect: PhysicalRect) -> bool {
    rect.width <= 0.0 || rect.height <= 0.0
}

pub(super) fn legacy_clip_info(rect: PhysicalRect) -> ClipInfo {
    ClipInfo {
        rect,
        radii: [CornerRadius::ZERO; 4],
    }
}

pub(super) fn with_legacy_clip(
    state: &mut FragmentState,
    clip: ClipIndex,
    legacy: Option<PhysicalRect>,
) -> ClipIndex {
    let Some(rect) = legacy else {
        return clip;
    };
    let legacy = legacy_clip_info(rect);
    let Some(outer) = state.clip_at(clip) else {
        return state.push_clip(legacy);
    };
    state.push_clip(outer.intersect(legacy))
}

pub(super) fn open_unclipped_axes(mut rect: PhysicalRect, axes: (bool, bool)) -> PhysicalRect {
    let (clip_x, clip_y) = axes;
    if !clip_x {
        rect.x -= UNCLIPPED_REACH;
        rect.width += UNCLIPPED_REACH * 2.0;
    }
    if !clip_y {
        rect.y -= UNCLIPPED_REACH;
        rect.height += UNCLIPPED_REACH * 2.0;
    }
    rect
}
