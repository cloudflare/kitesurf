// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Text-clip background geometry for the border, padding and content boxes.

use super::backgrounds::BackgroundLayer;
use super::line_box::LinePaintContext;
use crate::borders_shadows::CornerRadius;
use wave_layout::geometry::{PhysicalEdges, PhysicalRect};
use wave_layout::view::{LayoutView, Piece, Rounded};

pub(crate) struct TextClipBackground {
    pub(crate) bounds: PhysicalRect,
    pub(crate) radii: [CornerRadius; 4],
    pub(crate) layers: Vec<BackgroundLayer>,
}

pub(crate) struct TextClipBoxes {
    pub(crate) border_rect: PhysicalRect,
    pub(crate) padding_rect: PhysicalRect,
    pub(crate) content_rect: PhysicalRect,
    pub(crate) border: PhysicalEdges,
    pub(crate) padding: PhysicalEdges,
}

impl TextClipBoxes {
    pub(crate) fn of_fragment(
        ctx: &LinePaintContext<'_>,
        view: LayoutView,
        fragment: Piece,
    ) -> Option<Self> {
        let Rounded(border_box) = view.border_box(fragment)?;
        let edges = view.edges(fragment)?;
        let (border, padding) = (edges.border, edges.padding);
        let border_rect = PhysicalRect {
            x: ctx.abs_origin.x + ctx.scrolled.x,
            y: ctx.abs_origin.y + ctx.scrolled.y,
            width: border_box.width,
            height: border_box.height,
        };
        let padding_rect = PhysicalRect {
            x: border_rect.x + border.left,
            y: border_rect.y + border.top,
            width: (border_rect.width - border.left - border.right).max(0.0),
            height: (border_rect.height - border.top - border.bottom).max(0.0),
        };
        let content_rect = PhysicalRect {
            x: padding_rect.x + padding.left,
            y: padding_rect.y + padding.top,
            width: (padding_rect.width - padding.left - padding.right).max(0.0),
            height: (padding_rect.height - padding.top - padding.bottom).max(0.0),
        };
        Some(Self {
            border_rect,
            padding_rect,
            content_rect,
            border,
            padding,
        })
    }
}
