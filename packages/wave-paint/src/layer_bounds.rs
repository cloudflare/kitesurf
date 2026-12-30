// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Filter layer bounds from layout ink overflow.

use wave_layout::geometry::PhysicalRect;
use wave_layout::view::{LayoutView, Piece, Rounded};

use crate::stacking::union_rect;

pub(crate) fn filter_layer_bounds(
    view: LayoutView,
    piece: Piece,
    abs_origin: wave_layout::geometry::PhysicalPoint,
    border_rect: PhysicalRect,
) -> Option<PhysicalRect> {
    let Rounded(border_box) = view.border_box(piece)?;
    let ink = view.ink_overflow(piece)?;
    let border_local = PhysicalRect {
        x: 0.0,
        y: 0.0,
        width: border_box.width,
        height: border_box.height,
    };
    if ink == border_local {
        return None;
    }
    let ink_abs = PhysicalRect {
        x: abs_origin.x + ink.x,
        y: abs_origin.y + ink.y,
        width: ink.width,
        height: ink.height,
    };
    Some(union_rect(border_rect, ink_abs))
}
