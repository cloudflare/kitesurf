// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Background layer painting: gradients, tiling and gradient endpoints.

use crate::borders_shadows::{build_contour_path_elliptical, CornerRadius};
use crate::rect;
use crate::stacking::intersect_rect;
use crate::{ClipShape, GradientSpace, GradientStop, PaintPartKind, PaintSink, Rgba8};
use wave_dom::NodeId;
use wave_layout::geometry::{PhysicalPoint, PhysicalRect, PhysicalSize};

/// Hard per-axis tile cap for repeating background images.
pub const MAX_TILES_PER_AXIS: usize = 512;

/// Hard total tile cap across both axes before a background tries a single repeat draw.
pub const MAX_TOTAL_TILES: usize = 32_768;

/// One background layer painted inside an element border box.
#[derive(Clone, Debug, PartialEq)]
#[rustfmt::skip]
pub enum BackgroundLayer {
    Solid { color: Rgba8, clip: Option<ClipShape> },
    LinearGradient { rect: PhysicalRect, angle_deg: f32, stops: Vec<GradientStop>, space: GradientSpace, repeating: bool, repeat: [bool; 2], clip: Option<ClipShape> },
    RadialGradient { rect: PhysicalRect, center: [f32; 2], radii: [f32; 2], stops: Vec<GradientStop>, space: GradientSpace, repeating: bool, repeat: [bool; 2], clip: Option<ClipShape> },
    ConicGradient { rect: PhysicalRect, center: [f32; 2], angle_deg: f32, stops: Vec<GradientStop>, space: GradientSpace, repeating: bool, repeat: [bool; 2], clip: Option<ClipShape> },
    TiledImage {
        image_hash: u64,
        tile_size: PhysicalSize,
        tile_position: PhysicalPoint,
        repeat_x: bool,
        repeat_y: bool,
        clip: Option<ClipShape>,
    },
}

fn clip_bounds(clip: &ClipShape) -> PhysicalRect {
    match clip {
        ClipShape::Rect(rect) => *rect,
        ClipShape::RoundedRect { rect, .. } => *rect,
        ClipShape::RoundedRectElliptical { rect, .. } => *rect,
        ClipShape::Path(path) | ClipShape::EvenOddPath(path) => {
            let bounds = kurbo::Shape::bounding_box(path);
            rect(
                bounds.x0 as f32,
                bounds.y0 as f32,
                (bounds.x1 - bounds.x0) as f32,
                (bounds.y1 - bounds.y0) as f32,
            )
        }
    }
}

fn fill_rounded_shape<S: PaintSink>(
    sink: &mut S,
    rect: PhysicalRect,
    radii: [CornerRadius; 4],
    color: Rgba8,
) {
    if radii.iter().all(|r| r.is_zero()) {
        sink.fill_rect(rect, color);
        return;
    }
    if radii.iter().all(|r| (r.rx - r.ry).abs() <= f32::EPSILON) {
        sink.fill_rounded_rect(rect, radii.map(|r| r.rx.max(0.0)), color);
        return;
    }
    let path =
        build_contour_path_elliptical(rect, radii, crate::borders_shadows::CornerShape::Round);
    sink.fill_path(&path, color);
}

/// Paint clipped background layers for `node`.
pub fn paint_backgrounds<S: PaintSink>(
    sink: &mut S,
    node: Option<NodeId>,
    border_rect: PhysicalRect,
    radii: [CornerRadius; 4],
    viewport_clip: PhysicalRect,
    layers: &[BackgroundLayer],
) {
    if let Some(node) = node {
        sink.begin_part(node, PaintPartKind::Background);
    }
    let x0 = border_rect.x.max(viewport_clip.x);
    let y0 = border_rect.y.max(viewport_clip.y);
    let x1 = (border_rect.x + border_rect.width).min(viewport_clip.x + viewport_clip.width);
    let y1 = (border_rect.y + border_rect.height).min(viewport_clip.y + viewport_clip.height);
    let visible = rect(x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0));
    if visible.width > 0.0 && visible.height > 0.0 && !sink.bounds_outside(visible) {
        for layer in layers {
            match layer {
                BackgroundLayer::Solid { color, clip } => {
                    if let Some(ClipShape::Path(path)) = clip {
                        sink.fill_path(path, *color);
                        continue;
                    }
                    if let Some(clip) = clip {
                        sink.push_clip(clip.clone());
                    }
                    fill_rounded_shape(sink, border_rect, radii, *color);
                    if clip.is_some() {
                        sink.pop_clip();
                    }
                }
                BackgroundLayer::LinearGradient {
                    rect: layer_rect,
                    angle_deg,
                    stops,
                    space,
                    repeating,
                    repeat,
                    clip,
                } => {
                    sink.set_gradient_space(*space);
                    paint_gradient_tiles(
                        sink,
                        border_rect,
                        viewport_clip,
                        clip,
                        *layer_rect,
                        *repeat,
                        |sink, tile_rect, _, _| {
                            let (start, end) = linear_gradient_endpoints(tile_rect, *angle_deg);
                            if *repeating {
                                sink.draw_linear_gradient_repeating(tile_rect, start, end, stops);
                            } else {
                                sink.draw_linear_gradient(tile_rect, start, end, stops);
                            }
                        },
                    );
                }
                BackgroundLayer::RadialGradient {
                    rect: layer_rect,
                    center,
                    radii: layer_radii,
                    stops,
                    space,
                    repeating,
                    repeat,
                    clip,
                } => {
                    sink.set_gradient_space(*space);
                    paint_gradient_tiles(
                        sink,
                        border_rect,
                        viewport_clip,
                        clip,
                        *layer_rect,
                        *repeat,
                        |sink, tile_rect, dx, dy| {
                            let shifted = [center[0] + dx, center[1] + dy];
                            if *repeating {
                                sink.draw_radial_gradient_repeating(
                                    tile_rect,
                                    shifted,
                                    *layer_radii,
                                    stops,
                                );
                            } else {
                                sink.draw_radial_gradient(tile_rect, shifted, *layer_radii, stops);
                            }
                        },
                    );
                }
                BackgroundLayer::ConicGradient {
                    rect: layer_rect,
                    center,
                    angle_deg,
                    stops,
                    space,
                    repeating,
                    repeat,
                    clip,
                } => {
                    sink.set_gradient_space(*space);
                    paint_gradient_tiles(
                        sink,
                        border_rect,
                        viewport_clip,
                        clip,
                        *layer_rect,
                        *repeat,
                        |sink, tile_rect, dx, dy| {
                            let shifted = [center[0] + dx, center[1] + dy];
                            if *repeating {
                                sink.draw_conic_gradient_repeating(
                                    tile_rect, shifted, *angle_deg, stops,
                                );
                            } else {
                                sink.draw_conic_gradient(tile_rect, shifted, *angle_deg, stops);
                            }
                        },
                    );
                }
                BackgroundLayer::TiledImage {
                    image_hash,
                    tile_size,
                    tile_position,
                    repeat_x,
                    repeat_y,
                    clip,
                } => {
                    let clip_rect = clip.as_ref().map_or(border_rect, clip_bounds);
                    let visible_clip = intersect_rect(clip_rect, viewport_clip);
                    if visible_clip.width <= 0.0 || visible_clip.height <= 0.0 {
                        continue;
                    }
                    match clip {
                        Some(clip) => sink.push_clip(clip.clone()),
                        None => sink.push_clip(ClipShape::Rect(visible_clip)),
                    }
                    paint_tiled_image(
                        sink,
                        *tile_position,
                        visible_clip,
                        *image_hash,
                        *tile_size,
                        [*repeat_x, *repeat_y],
                    );
                    sink.pop_clip();
                }
            }
        }
    }
    if node.is_some() {
        sink.end_part();
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_gradient_tiles<S: PaintSink>(
    sink: &mut S,
    border_rect: PhysicalRect,
    viewport_clip: PhysicalRect,
    clip: &Option<ClipShape>,
    tile_rect: PhysicalRect,
    repeat: [bool; 2],
    mut draw: impl FnMut(&mut S, PhysicalRect, f32, f32),
) {
    let clip_rect = clip.as_ref().map_or(border_rect, clip_bounds);
    let visible = intersect_rect(clip_rect, viewport_clip);
    if visible.width <= 0.0 || visible.height <= 0.0 {
        return;
    }
    if let Some(clip) = clip {
        sink.push_clip(clip.clone());
    }
    let tile_size = PhysicalSize {
        width: if repeat[0] {
            tile_rect.width.max(1.0)
        } else {
            tile_rect.width
        },
        height: if repeat[1] {
            tile_rect.height.max(1.0)
        } else {
            tile_rect.height
        },
    };
    let tile_position = PhysicalPoint {
        x: tile_rect.x,
        y: tile_rect.y,
    };
    let caps = Some(MAX_TOTAL_TILES);
    if let Some(grid) = tile_grid(tile_position, tile_size, visible, repeat, caps) {
        let (x, y) = (tile_position.x, tile_position.y);
        let origin = rect(x, y, tile_size.width, tile_size.height);
        let area = repeat_area(visible, origin, repeat);
        let hash = if grid.truncated {
            sink.rasterize_gradient_tile(origin, &mut draw)
        } else {
            None
        };
        let filled = hash.is_some_and(|hash| sink.fill_image_repeat(area, origin, hash));
        if !filled {
            let grid = if grid.truncated {
                tile_grid(tile_position, tile_size, visible, repeat, None)
            } else {
                Some(grid)
            };
            if let Some(grid) = grid {
                for_each_tile(grid, tile_position, tile_size, |tile, dx, dy| {
                    draw(sink, tile, dx, dy);
                });
            }
        }
    }
    if clip.is_some() {
        sink.pop_clip();
    }
}

struct TileGrid {
    col_start: i64,
    col_count: u32,
    row_start: i64,
    row_count: u32,
    truncated: bool,
}

fn tile_grid(
    tile_position: PhysicalPoint,
    tile: PhysicalSize,
    visible: PhysicalRect,
    repeat: [bool; 2],
    max_tiles: Option<usize>,
) -> Option<TileGrid> {
    let (vx0, vx1) = (visible.x, visible.x + visible.width);
    let (vy0, vy1) = (visible.y, visible.y + visible.height);
    let max_axis = max_tiles.map(|_| MAX_TILES_PER_AXIS as f32);
    let (col_start, col_count, cols_clamped) =
        tile_axis_range(tile_position.x, tile.width, vx0, vx1, repeat[0], max_axis)?;
    let (row_start, row_count, rows_clamped) =
        tile_axis_range(tile_position.y, tile.height, vy0, vy1, repeat[1], max_axis)?;
    let tiles = (col_count as usize).saturating_mul(row_count as usize);
    let truncated = cols_clamped || rows_clamped || max_tiles.is_some_and(|max| tiles > max);
    Some(TileGrid {
        col_start,
        col_count,
        row_start,
        row_count,
        truncated,
    })
}

fn for_each_tile(
    grid: TileGrid,
    tile_position: PhysicalPoint,
    tile: PhysicalSize,
    mut f: impl FnMut(PhysicalRect, f32, f32),
) {
    for column in 0..grid.col_count {
        let dx = (grid.col_start + i64::from(column)) as f32 * tile.width;
        for row in 0..grid.row_count {
            let dy = (grid.row_start + i64::from(row)) as f32 * tile.height;
            f(
                rect(
                    tile_position.x + dx,
                    tile_position.y + dy,
                    tile.width,
                    tile.height,
                ),
                dx,
                dy,
            );
        }
    }
}

fn paint_tiled_image<S: PaintSink>(
    sink: &mut S,
    tile_position: PhysicalPoint,
    visible: PhysicalRect,
    image_hash: u64,
    tile: PhysicalSize,
    repeat: [bool; 2],
) {
    let max_tiles = (MAX_TOTAL_TILES / sink.image_steps(image_hash)).max(1);
    let Some(grid) = tile_grid(tile_position, tile, visible, repeat, Some(max_tiles)) else {
        return;
    };
    // Past the tile caps a sink that repeats images fills the layer in one draw; one that
    // refuses it gets every visible tile.
    let grid = if grid.truncated {
        let tile_rect = rect(tile_position.x, tile_position.y, tile.width, tile.height);
        let area = repeat_area(visible, tile_rect, repeat);
        if sink.fill_image_repeat(area, tile_rect, image_hash) {
            return;
        }
        match tile_grid(tile_position, tile, visible, repeat, None) {
            Some(grid) => grid,
            None => return,
        }
    } else {
        grid
    };
    for_each_tile(grid, tile_position, tile, |tile_rect, _, _| {
        sink.draw_image_ref(tile_rect, image_hash);
    });
}

fn repeat_area(visible: PhysicalRect, tile: PhysicalRect, repeat: [bool; 2]) -> PhysicalRect {
    let (x, width) = if repeat[0] {
        (visible.x, visible.width)
    } else {
        (tile.x, tile.width)
    };
    let (y, height) = if repeat[1] {
        (visible.y, visible.height)
    } else {
        (tile.y, tile.height)
    };
    intersect_rect(visible, rect(x, y, width, height))
}

fn tile_axis_range(
    origin: f32,
    tile: f32,
    start: f32,
    end: f32,
    repeat: bool,
    max_count: Option<f32>,
) -> Option<(i64, u32, bool)> {
    let finite = origin.is_finite() && tile.is_finite() && start.is_finite() && end.is_finite();
    if !finite || tile <= 0.0 || end <= start {
        return None;
    }
    if !repeat {
        let overlaps = origin + tile > start && origin < end;
        return overlaps.then_some((0, 1, false));
    }
    let start_f = ((start - origin) / tile).floor();
    if !start_f.is_finite() || start_f.abs() >= i64::MAX as f32 / 2.0 {
        return None;
    }
    let start_index = start_f as i64;
    let first = origin + start_index as f32 * tile;
    if first >= end {
        return None;
    }
    let count = ((end - first) / tile).ceil();
    if !count.is_finite() {
        return None;
    }
    let (count, clamped) = match max_count {
        Some(max) => {
            let clamped = count > max;
            (count.clamp(1.0, max), clamped)
        }
        None => (count.max(1.0), false),
    };
    Some((start_index, count as u32, clamped))
}

/// Compute CSS linear-gradient endpoints for an angle in degrees.
pub fn linear_gradient_endpoints(rect: PhysicalRect, angle_deg: f32) -> ([f32; 2], [f32; 2]) {
    let angle = if angle_deg.is_finite() {
        angle_deg
    } else {
        180.0
    };
    let (sin, cos) = angle.to_radians().sin_cos();
    let width = rect.width.max(0.0);
    let height = rect.height.max(0.0);
    let half = 0.5 * (width * sin.abs() + height * cos.abs());
    let (cx, cy) = (rect.x + width * 0.5, rect.y + height * 0.5);
    let (dx, dy) = (sin * half, -cos * half);
    ([cx - dx, cy - dy], [cx + dx, cy + dy])
}
