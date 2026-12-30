// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS border geometry, outlines, and box-shadow painting.

mod border_paint;
mod contour;
mod outline;
mod shadows;
pub(crate) mod table_borders;

use crate::Rgba8;
use wave_layout::geometry::PhysicalEdges;

pub use border_paint::paint_borders;
pub use contour::{
    build_contour_path, build_contour_path_elliptical, build_contour_path_elliptical_into,
    build_contour_path_elliptical_shapes, build_contour_path_into, build_shaped_contour,
};
pub use outline::paint_outline;
pub use shadows::{paint_box_shadows, shadow_radii, OutsetShadowClip};
pub use table_borders::{
    anonymous_fragment_has_collapsed_dom_ancestor, is_anonymous_collapsed_table_root,
    is_collapsed_border_cell_style, is_collapsed_table_style, is_separated_borderless_table_part,
    is_table_style, paint_collapsed_border_edge, paint_collapsed_table_borders,
    should_suppress_empty_table_part, table_columns_for_paint, table_grid_axes,
    table_grid_cell_rects, table_part_cell_rects,
};
pub(crate) use table_borders::CollapsedEdge;

/// Elliptical corner radius with independent horizontal and vertical axes.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CornerRadius {
    pub rx: f32,
    pub ry: f32,
}

impl CornerRadius {
    pub const ZERO: Self = Self { rx: 0.0, ry: 0.0 };

    pub const fn new(rx: f32, ry: f32) -> Self {
        Self { rx, ry }
    }

    pub fn is_zero(self) -> bool {
        self.rx <= 0.0 && self.ry <= 0.0
    }

    pub fn circular(radius: f32) -> Self {
        Self {
            rx: radius,
            ry: radius,
        }
    }

    pub fn expand(self, amount: f32) -> Self {
        if self.is_zero() {
            return self;
        }
        Self {
            rx: (self.rx + amount).max(0.0),
            ry: (self.ry + amount).max(0.0),
        }
    }
}

/// Border stroke style for one physical side.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum BorderStyleKind {
    #[default]
    None,
    Solid,
    Dashed,
    Dotted,
    Double,
    Groove,
    Ridge,
    Inset,
    Outset,
}

/// Corner contour family, matching CSS `corner-shape` superellipse K values.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum CornerShape {
    #[default]
    Round,
    Scoop,
    Bevel,
    Notch,
    Square,
    Superellipse(f32),
}

impl CornerShape {
    #[allow(dead_code)]
    fn parameter(self) -> f32 {
        match self {
            Self::Round => 1.0,
            Self::Scoop => -1.0,
            Self::Bevel => 0.0,
            Self::Notch => f32::NEG_INFINITY,
            Self::Square => f32::INFINITY,
            Self::Superellipse(k) => k,
        }
    }
}

/// Border geometry and colors; sides are top, right, bottom, left.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BorderSpec {
    pub widths: PhysicalEdges,
    pub colors: [Rgba8; 4],
    pub styles: [BorderStyleKind; 4],
    pub radii: [CornerRadius; 4],
    pub corner_shapes: [CornerShape; 4],
}

fn non_negative(value: f32) -> f64 {
    if value.is_finite() {
        f64::from(value.max(0.0))
    } else {
        0.0
    }
}

fn uniform_edges(value: f32) -> PhysicalEdges {
    PhysicalEdges {
        top: value,
        right: value,
        bottom: value,
        left: value,
    }
}









#[cfg(test)]
#[rustfmt::skip]
mod tests;
