// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Background layer geometry and sizing helpers shared by Stylo and Sand style extraction.

use wave_layout::geometry::{PhysicalEdges, PhysicalRect};

use crate::borders_shadows::{build_shaped_contour, CornerRadius, CornerShape};
use crate::radii::{inset_radii, rounded_clip_shape};
use crate::ClipShape;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum IntrinsicSize {
    Size([f32; 2]),
    Ratio(f32),
    Width(f32),
    Height(f32),
    None,
}

impl IntrinsicSize {
    pub(crate) fn from_provider(width: f32, height: f32) -> Self {
        if width > 0.0 && height > 0.0 {
            Self::Size([width, height])
        } else if width < 0.0 {
            Self::Ratio(-width)
        } else if width > 0.0 {
            Self::Width(width)
        } else if height > 0.0 {
            Self::Height(height)
        } else {
            Self::None
        }
    }

    fn ratio(self) -> Option<f32> {
        match self {
            Self::Size([width, height]) if width > 0.0 && height > 0.0 => Some(width / height),
            Self::Ratio(ratio) if ratio > 0.0 => Some(ratio),
            _ => None,
        }
    }

    fn auto(self, area: [f32; 2]) -> [f32; 2] {
        match self {
            Self::Size([width, height]) if width > 0.0 && height > 0.0 => [width, height],
            Self::Width(width) if width > 0.0 => [width, area[1]],
            Self::Height(height) if height > 0.0 => [area[0], height],
            Self::Ratio(ratio) if ratio > 0.0 => {
                if area[0] <= 0.0 || area[1] <= 0.0 {
                    [0.0, 0.0]
                } else if area[0] / area[1] > ratio {
                    [area[1] * ratio, area[1]]
                } else {
                    [area[0], area[0] / ratio]
                }
            }
            _ => area,
        }
    }

    fn cover_or_contain(self, area: [f32; 2], cover: bool) -> [f32; 2] {
        let Some(ratio) = self.ratio() else {
            return area;
        };
        if area[0] <= 0.0 && area[1] <= 0.0 {
            return [0.0, 0.0];
        }
        if !cover {
            if area[0] <= 0.0 || area[1] <= 0.0 {
                return [0.0, 0.0];
            }
            return if area[0] / area[1] > ratio {
                [area[1] * ratio, area[1]]
            } else {
                [area[0], area[0] / ratio]
            };
        }
        if area[1] <= 0.0 {
            return [area[0], area[0] / ratio];
        }
        if area[0] <= 0.0 {
            return [area[1] * ratio, area[1]];
        }
        if area[0] / area[1] > ratio {
            [area[0], area[0] / ratio]
        } else {
            [area[1] * ratio, area[1]]
        }
    }

    fn explicit_auto_axis(self, given: f32, horizontal: bool, area: [f32; 2]) -> f32 {
        match self {
            Self::Size([width, height]) if width > 0.0 && height > 0.0 => {
                if horizontal {
                    given * (height / width)
                } else {
                    given * (width / height)
                }
            }
            Self::Ratio(ratio) if ratio > 0.0 => {
                if horizontal {
                    given / ratio
                } else {
                    given * ratio
                }
            }
            Self::Height(height) if horizontal && height > 0.0 => height,
            Self::Width(width) if !horizontal && width > 0.0 => width,
            _ => {
                if horizontal {
                    area[1]
                } else {
                    area[0]
                }
            }
        }
    }
}

pub(crate) struct LayerGeometry {
    pub(crate) paint_rect: PhysicalRect,
    pub(crate) tile_size: [f32; 2],
    pub(crate) tile_position: [f32; 2],
    pub(crate) repeat: [bool; 2],
    pub(crate) clip: ClipShape,
    pub(crate) clip_rect: PhysicalRect,
}

/// Which box of the element a layer uses for its origin or clip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(clippy::enum_variant_names)]
pub(crate) enum BoxKind {
    BorderBox,
    PaddingBox,
    ContentBox,
}

/// A layer's background size before resolving against the origin box.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum LayerSize {
    Cover,
    Contain,
    Explicit([Option<f32>; 2]),
}

/// Resolve one layer's geometry from plain box data and per-axis closures.
#[allow(clippy::too_many_arguments)]
pub(crate) fn layer_geometry_of(
    clip_kind: BoxKind,
    origin_kind: BoxKind,
    size: &dyn Fn([f32; 2]) -> LayerSize,
    repeat: [bool; 2],
    position: &dyn Fn(usize, f32) -> f32,
    border_rect: PhysicalRect,
    padding_rect: PhysicalRect,
    content_rect: PhysicalRect,
    radii: [CornerRadius; 4],
    shapes: [CornerShape; 4],
    border: PhysicalEdges,
    padding: PhysicalEdges,
    natural: IntrinsicSize,
    fixed_viewport: Option<PhysicalRect>,
) -> LayerGeometry {
    let element_origin_rect = match origin_kind {
        BoxKind::BorderBox => border_rect,
        BoxKind::PaddingBox => padding_rect,
        BoxKind::ContentBox => content_rect,
    };
    let origin_rect = fixed_viewport.unwrap_or(element_origin_rect);
    let clip_rect = match clip_kind {
        BoxKind::BorderBox => border_rect,
        BoxKind::PaddingBox => padding_rect,
        BoxKind::ContentBox => content_rect,
    };
    let clip_radii = match clip_kind {
        BoxKind::BorderBox => radii,
        BoxKind::PaddingBox => inset_radii(radii, border, padding, false),
        BoxKind::ContentBox => inset_radii(radii, border, padding, true),
    };
    let clip = if shapes
        .iter()
        .any(|shape| !matches!(shape, CornerShape::Round))
        && radii.iter().any(|radius| !radius.is_zero())
    {
        let insets = match clip_kind {
            BoxKind::PaddingBox => border,
            BoxKind::ContentBox => add_edges(border, padding),
            BoxKind::BorderBox => PhysicalEdges::default(),
        };
        ClipShape::Path(build_shaped_contour(border_rect, radii, shapes, insets))
    } else {
        rounded_clip_shape(clip_rect, clip_radii)
    };
    let area = [origin_rect.width.max(0.0), origin_rect.height.max(0.0)];
    let (width, height) = match size(area) {
        LayerSize::Explicit([Some(w), Some(h)]) => (w, h),
        LayerSize::Explicit([Some(w), None]) => (w, natural.explicit_auto_axis(w, true, area)),
        LayerSize::Explicit([None, Some(h)]) => (natural.explicit_auto_axis(h, false, area), h),
        LayerSize::Explicit([None, None]) => {
            let size = natural.auto(area);
            (size[0], size[1])
        }
        LayerSize::Cover => {
            let size = natural.cover_or_contain(area, true);
            (size[0], size[1])
        }
        LayerSize::Contain => {
            let size = natural.cover_or_contain(area, false);
            (size[0], size[1])
        }
    };
    let width = if width.is_finite() {
        width.max(0.0)
    } else {
        0.0
    };
    let height = if height.is_finite() {
        height.max(0.0)
    } else {
        0.0
    };
    let tile_position = [
        origin_rect.x + position(0, origin_rect.width - width),
        origin_rect.y + position(1, origin_rect.height - height),
    ];
    LayerGeometry {
        paint_rect: PhysicalRect {
            x: tile_position[0],
            y: tile_position[1],
            width,
            height,
        },
        tile_size: [width, height],
        tile_position,
        repeat,
        clip,
        clip_rect,
    }
}

pub(crate) fn add_edges(a: PhysicalEdges, b: PhysicalEdges) -> PhysicalEdges {
    PhysicalEdges {
        top: a.top + b.top,
        right: a.right + b.right,
        bottom: a.bottom + b.bottom,
        left: a.left + b.left,
    }
}

pub(crate) fn nth_layer<T>(list: &[T], index: usize) -> Option<&T> {
    match list.len() {
        0 => None,
        1 => list.first(),
        len if index < len => list.get(index),
        len => list.get(index % len),
    }
}

#[cfg(test)]
mod tests;
