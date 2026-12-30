// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Paints `border-image` sources, sliced and repeated into the border image area.

use style::properties::ComputedValues;
use style::values::computed::image::Image;
use style::values::computed::{
    BorderImageSideWidth, BorderImageSlice, BorderImageWidth, Length, NonNegativeLengthOrNumber,
    NumberOrPercentage,
};
use style::values::generics::border::GenericBorderImageSideWidth;
use style::values::generics::length::GenericLengthOrNumber;
use style::values::specified::border::BorderImageRepeatKeyword;
use wave_dom::NodeId;
use wave_layout::geometry::{PhysicalEdges, PhysicalRect};

use crate::backgrounds_text::{linear_gradient_endpoints, BackgroundLayer};
use crate::{rect, ClipShape, GradientSpace, GradientStop, PaintResourceProvider, PaintSink, Rgba8};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RepeatMode {
    Stretch,
    Repeat,
    Round,
    Space,
}

#[derive(Debug)]
pub(crate) enum Source {
    Image {
        hash: u64,
        size: [f32; 2],
    },
    Linear {
        rect: PhysicalRect,
        angle_deg: f32,
        stops: Vec<GradientStop>,
        space: GradientSpace,
        repeating: bool,
    },
    Radial {
        center: [f32; 2],
        radii: [f32; 2],
        stops: Vec<GradientStop>,
        space: GradientSpace,
        repeating: bool,
    },
    Conic {
        center: [f32; 2],
        angle_deg: f32,
        stops: Vec<GradientStop>,
        space: GradientSpace,
        repeating: bool,
    },
    Solid(Rgba8),
}

fn repeat_mode(keyword: BorderImageRepeatKeyword) -> RepeatMode {
    match keyword {
        BorderImageRepeatKeyword::Stretch => RepeatMode::Stretch,
        BorderImageRepeatKeyword::Repeat => RepeatMode::Repeat,
        BorderImageRepeatKeyword::Round => RepeatMode::Round,
        BorderImageRepeatKeyword::Space => RepeatMode::Space,
    }
}

/// Whether the box has a `border-image-source` that replaces its border styles.
pub fn has_border_image_source(cv: &ComputedValues) -> bool {
    !matches!(&cv.get_border().border_image_source, Image::None)
}

fn resolve_slice_side(
    value: &style::values::generics::NonNegative<NumberOrPercentage>,
    basis: f32,
) -> f32 {
    let resolved = match &value.0 {
        NumberOrPercentage::Number(number) => *number,
        NumberOrPercentage::Percentage(percentage) => percentage.0 * basis,
    };
    if resolved.is_finite() {
        resolved.max(0.0)
    } else {
        0.0
    }
}

/// The top, right, bottom and left border image outset, resolved against the border widths.
fn border_image_outsets(cv: &ComputedValues, widths: [f32; 4]) -> [f32; 4] {
    let outset = &cv.get_border().border_image_outset;
    [
        resolve_outset_side(&outset.0, widths[0]),
        resolve_outset_side(&outset.1, widths[1]),
        resolve_outset_side(&outset.2, widths[2]),
        resolve_outset_side(&outset.3, widths[3]),
    ]
}

/// How far a border image draws past the border box on its widest side.
pub fn border_image_outset_reach(cv: &ComputedValues) -> f32 {
    if !has_border_image_source(cv) {
        return 0.0;
    }
    let border = crate::style_extract::computed_border_widths(cv);
    let widths = [border.top, border.right, border.bottom, border.left];
    border_image_outsets(cv, widths)
        .into_iter()
        .fold(0.0, f32::max)
}

fn resolve_outset_side(value: &NonNegativeLengthOrNumber, border_width: f32) -> f32 {
    let resolved = match value {
        GenericLengthOrNumber::Number(number) => number.0 * border_width,
        GenericLengthOrNumber::Length(length) => length.0.px(),
    };
    if resolved.is_finite() {
        resolved.max(0.0)
    } else {
        0.0
    }
}

fn resolve_width_side(value: &BorderImageSideWidth, border_width: f32, basis: f32) -> f32 {
    let resolved = match value {
        GenericBorderImageSideWidth::Auto => border_width,
        GenericBorderImageSideWidth::Number(number) => number.0 * border_width,
        GenericBorderImageSideWidth::LengthPercentage(lp) => {
            lp.0.resolve(Length::new(basis.max(0.0))).px()
        }
    };
    if resolved.is_finite() {
        resolved.max(0.0)
    } else {
        0.0
    }
}

fn clamp_pair(first: f32, second: f32, total: f32) -> (f32, f32) {
    let (mut a, mut b) = (first.max(0.0), second.max(0.0));
    let sum = a + b;
    if total >= 0.0 && sum > total && sum > 0.0 {
        let scale = total / sum;
        a *= scale;
        b *= scale;
    }
    (a, b)
}

/// The resolved border image of one box, before it is drawn.
#[derive(Debug)]
pub(crate) struct BorderImageSpec {
    pub(crate) source: Source,
    pub(crate) source_rect: PhysicalRect,
    pub(crate) area: PhysicalRect,
    /// Top, right, bottom and left slice offsets, clamped to `source_rect`.
    pub(crate) slice: [f32; 4],
    /// Top, right, bottom and left border widths, clamped to `area`.
    pub(crate) widths: [f32; 4],
    pub(crate) repeat: [RepeatMode; 2],
    pub(crate) fill: bool,
}

/// Clamp the raw slice and width sides into the spec's side order.
#[allow(clippy::too_many_arguments)]
pub(crate) fn border_image_spec(
    source: Source,
    source_rect: PhysicalRect,
    area: PhysicalRect,
    raw_slice: [f32; 4],
    raw_widths: [f32; 4],
    repeat: [RepeatMode; 2],
    fill: bool,
) -> BorderImageSpec {
    let [raw_top, raw_right, raw_bottom, raw_left] = raw_slice;
    let [width_top, width_right, width_bottom, width_left] = raw_widths;
    let (st, sb) = clamp_pair(raw_top, raw_bottom, source_rect.height);
    let (sl, sr) = clamp_pair(raw_left, raw_right, source_rect.width);
    let (wt, wb) = clamp_pair(width_top, width_bottom, area.height);
    let (wl, wr) = clamp_pair(width_left, width_right, area.width);
    BorderImageSpec {
        source,
        source_rect,
        area,
        slice: [st, sr, sb, sl],
        widths: [wt, wr, wb, wl],
        repeat,
        fill,
    }
}

pub(crate) fn source_from_layer(layer: BackgroundLayer) -> Option<Source> {
    match layer {
        BackgroundLayer::Solid { color, .. } => Some(Source::Solid(color)),
        BackgroundLayer::LinearGradient {
            rect,
            angle_deg,
            stops,
            space,
            repeating,
            ..
        } => Some(Source::Linear {
            rect,
            angle_deg,
            stops,
            space,
            repeating,
        }),
        BackgroundLayer::RadialGradient {
            center,
            radii,
            stops,
            space,
            repeating,
            ..
        } => Some(Source::Radial {
            center,
            radii,
            stops,
            space,
            repeating,
        }),
        BackgroundLayer::ConicGradient {
            center,
            angle_deg,
            stops,
            space,
            repeating,
            ..
        } => Some(Source::Conic {
            center,
            angle_deg,
            stops,
            space,
            repeating,
        }),
        BackgroundLayer::TiledImage { .. } => None,
    }
}

fn non_positive(value: f32) -> bool {
    !value.is_finite() || value <= 0.0
}

fn valid_rect(rect: PhysicalRect) -> bool {
    rect.width.is_finite() && rect.height.is_finite() && rect.width > 0.0 && rect.height > 0.0
}

fn paint_sub<S: PaintSink>(sink: &mut S, source: &Source, src: PhysicalRect, dst: PhysicalRect) {
    if !valid_rect(src) || !valid_rect(dst) {
        return;
    }
    let sx = dst.width / src.width;
    let sy = dst.height / src.height;
    match source {
        Source::Solid(color) => sink.fill_rect(dst, *color),
        Source::Image { hash, size } => {
            let full = rect(
                dst.x - src.x * sx,
                dst.y - src.y * sy,
                size[0] * sx,
                size[1] * sy,
            );
            sink.push_clip(ClipShape::Rect(dst));
            sink.draw_image_ref(full, *hash);
            sink.pop_clip();
        }
        Source::Linear {
            rect,
            angle_deg,
            stops,
            space,
            repeating,
        } => {
            let (start, end) = linear_gradient_endpoints(*rect, *angle_deg);
            let map = |p: [f32; 2]| [dst.x + (p[0] - src.x) * sx, dst.y + (p[1] - src.y) * sy];
            sink.set_gradient_space(*space);
            if *repeating {
                sink.draw_linear_gradient_repeating(dst, map(start), map(end), stops);
            } else {
                sink.draw_linear_gradient(dst, map(start), map(end), stops);
            }
        }
        Source::Radial {
            center,
            radii,
            stops,
            space,
            repeating,
        } => {
            let mapped = [
                dst.x + (center[0] - src.x) * sx,
                dst.y + (center[1] - src.y) * sy,
            ];
            let mapped_radii = [radii[0] * sx, radii[1] * sy];
            sink.set_gradient_space(*space);
            if *repeating {
                sink.draw_radial_gradient_repeating(dst, mapped, mapped_radii, stops);
            } else {
                sink.draw_radial_gradient(dst, mapped, mapped_radii, stops);
            }
        }
        Source::Conic {
            center,
            angle_deg,
            stops,
            space,
            repeating,
        } => {
            let mapped = [
                dst.x + (center[0] - src.x) * sx,
                dst.y + (center[1] - src.y) * sy,
            ];
            sink.set_gradient_space(*space);
            if *repeating {
                sink.draw_conic_gradient_repeating(dst, mapped, *angle_deg, stops);
            } else {
                sink.draw_conic_gradient(dst, mapped, *angle_deg, stops);
            }
        }
    }
}

/// One axis of border-image tiles: where they start, their step, their size and how many.
#[derive(Clone, Copy)]
struct Tiles {
    start: f32,
    step: f32,
    size: f32,
    count: usize,
}

impl Tiles {
    fn single(start: f32, size: f32) -> Self {
        Self {
            start,
            step: 0.0,
            size,
            count: 1,
        }
    }
}

fn tile_axis(mode: RepeatMode, start: f32, length: f32, natural: f32) -> Tiles {
    if non_positive(length) {
        return Tiles {
            start,
            step: 0.0,
            size: 0.0,
            count: 0,
        };
    }
    if non_positive(natural) {
        return Tiles::single(start, length);
    }
    let ratio = length / natural;
    if !ratio.is_finite() {
        return Tiles {
            start,
            step: 0.0,
            size: 0.0,
            count: 0,
        };
    }
    match mode {
        RepeatMode::Stretch => Tiles::single(start, length),
        RepeatMode::Repeat => {
            let count = (ratio.ceil() as usize).max(1);
            Tiles {
                start,
                step: natural,
                size: natural,
                count,
            }
        }
        RepeatMode::Round => {
            let count = (ratio.round() as usize).max(1);
            let size = length / count as f32;
            Tiles {
                start,
                step: size,
                size,
                count,
            }
        }
        RepeatMode::Space => {
            let count = (ratio.floor() as usize).max(1);
            if count == 1 {
                let offset = ((length - natural) * 0.5).max(0.0);
                Tiles::single(start + offset, natural.min(length))
            } else {
                let gap = (length - count as f32 * natural) / (count as f32 - 1.0);
                Tiles {
                    start,
                    step: natural + gap,
                    size: natural,
                    count,
                }
            }
        }
    }
}

fn paint_piece<S: PaintSink>(
    sink: &mut S,
    source: &Source,
    src: PhysicalRect,
    dst: PhysicalRect,
    modes: [RepeatMode; 2],
    scale: [f32; 2],
) {
    if !valid_rect(src) || !valid_rect(dst) {
        return;
    }
    let natural = [src.width * scale[0], src.height * scale[1]];
    let cols = tile_axis(modes[0], dst.x, dst.width, natural[0]);
    let rows = tile_axis(modes[1], dst.y, dst.height, natural[1]);
    if cols.count == 0 || rows.count == 0 {
        return;
    }
    if (cols.count > 1 && !(cols.step.is_finite() && cols.step > 0.0))
        || (rows.count > 1 && !(rows.step.is_finite() && rows.step > 0.0))
    {
        return;
    }
    let clipped = modes != [RepeatMode::Stretch, RepeatMode::Stretch];
    if clipped {
        sink.push_clip(ClipShape::Rect(dst));
    }
    for row in 0..rows.count {
        let y = rows.start + row as f32 * rows.step;
        for col in 0..cols.count {
            let x = cols.start + col as f32 * cols.step;
            paint_sub(sink, source, src, rect(x, y, cols.size, rows.size));
        }
    }
    if clipped {
        sink.pop_clip();
    }
}

fn ratio(destination: f32, source: f32) -> f32 {
    if source > 0.0 && destination.is_finite() && destination > 0.0 {
        destination / source
    } else {
        1.0
    }
}

/// Resolve the border image of `cv` into the shared paint spec.
pub(crate) fn resolve_border_image(
    cv: &ComputedValues,
    node: Option<NodeId>,
    bounds: PhysicalRect,
    border: PhysicalEdges,
    provider: Option<&dyn PaintResourceProvider>,
) -> Option<BorderImageSpec> {
    let style = cv.get_border();
    let border_widths = [border.top, border.right, border.bottom, border.left];
    let [out_top, out_right, out_bottom, out_left] = border_image_outsets(cv, border_widths);
    let area = rect(
        bounds.x - out_left,
        bounds.y - out_top,
        bounds.width + out_left + out_right,
        bounds.height + out_top + out_bottom,
    );
    if !valid_rect(area) {
        return None;
    }
    let current = crate::style_extract::current_color(cv);
    let (source, source_rect) = match &style.border_image_source {
        Image::None => return None,
        Image::Url(url) => {
            let url_str = url.url().map(|u| u.as_str()).unwrap_or("");
            let Some((hash, natural_width, natural_height)) =
                provider.and_then(|p| node.and_then(|n| p.background_image(n, url_str)))
            else {
                return None;
            };
            if non_positive(natural_width) || non_positive(natural_height) {
                return None;
            }
            (
                Source::Image {
                    hash,
                    size: [natural_width, natural_height],
                },
                rect(0.0, 0.0, natural_width, natural_height),
            )
        }
        image => {
            let layer =
                crate::style_extract::image_layer_filling(image, node, area, &current, provider)?;
            let source = source_from_layer(layer)?;
            (source, area)
        }
    };
    let slice: &BorderImageSlice = &style.border_image_slice;
    let raw_slice = [
        resolve_slice_side(&slice.offsets.0, source_rect.height),
        resolve_slice_side(&slice.offsets.1, source_rect.width),
        resolve_slice_side(&slice.offsets.2, source_rect.height),
        resolve_slice_side(&slice.offsets.3, source_rect.width),
    ];
    let widths: &BorderImageWidth = &style.border_image_width;
    let raw_widths = [
        resolve_width_side(&widths.0, border_widths[0], area.height),
        resolve_width_side(&widths.1, border_widths[1], area.width),
        resolve_width_side(&widths.2, border_widths[2], area.height),
        resolve_width_side(&widths.3, border_widths[3], area.width),
    ];
    let repeat = &style.border_image_repeat;
    Some(border_image_spec(
        source,
        source_rect,
        area,
        raw_slice,
        raw_widths,
        [repeat_mode(repeat.0), repeat_mode(repeat.1)],
        slice.fill,
    ))
}

/// Draw a resolved border image into its area.
pub(crate) fn paint_border_image_spec<S: PaintSink>(sink: &mut S, spec: &BorderImageSpec) {
    paint_slices(
        sink,
        &spec.source,
        spec.area,
        spec.source_rect,
        spec.slice,
        spec.widths,
        spec.repeat,
        spec.fill,
    );
}

/// Paint the border image of `cv` into `bounds`; false when there is nothing to paint.
pub fn paint_border_image<S: PaintSink>(
    sink: &mut S,
    cv: &ComputedValues,
    node: Option<NodeId>,
    bounds: PhysicalRect,
    border: PhysicalEdges,
    provider: Option<&dyn PaintResourceProvider>,
) -> bool {
    let Some(spec) = resolve_border_image(cv, node, bounds, border, provider) else {
        return false;
    };
    paint_border_image_spec(sink, &spec);
    true
}

#[allow(clippy::too_many_arguments)]
fn paint_slices<S: PaintSink>(
    sink: &mut S,
    source: &Source,
    area: PhysicalRect,
    src_rect: PhysicalRect,
    slice: [f32; 4],
    widths: [f32; 4],
    repeat: [RepeatMode; 2],
    fill: bool,
) {
    let [st, sr, sb, sl] = slice;
    let [wt, wr, wb, wl] = widths;
    let sx0 = src_rect.x;
    let sy0 = src_rect.y;
    let sx1 = sx0 + src_rect.width;
    let sy1 = sy0 + src_rect.height;
    let dx0 = area.x;
    let dy0 = area.y;
    let dx1 = dx0 + area.width;
    let dy1 = dy0 + area.height;
    let dxl = dx0 + wl;
    let dxr = dx1 - wr;
    let dyt = dy0 + wt;
    let dyb = dy1 - wb;
    let stretch = [RepeatMode::Stretch, RepeatMode::Stretch];
    let corners = [
        (rect(sx0, sy0, sl, st), rect(dx0, dy0, dxl - dx0, dyt - dy0)),
        (
            rect(sx1 - sr, sy0, sr, st),
            rect(dxr, dy0, dx1 - dxr, dyt - dy0),
        ),
        (
            rect(sx0, sy1 - sb, sl, sb),
            rect(dx0, dyb, dxl - dx0, dy1 - dyb),
        ),
        (
            rect(sx1 - sr, sy1 - sb, sr, sb),
            rect(dxr, dyb, dx1 - dxr, dy1 - dyb),
        ),
    ];
    for (src, dst) in corners {
        paint_piece(sink, source, src, dst, stretch, [1.0, 1.0]);
    }
    let top_src = rect(sx0 + sl, sy0, (sx1 - sr) - (sx0 + sl), st);
    let top_dst = rect(dxl, dy0, dxr - dxl, dyt - dy0);
    let top_scale = ratio(top_dst.height, top_src.height);
    paint_piece(
        sink,
        source,
        top_src,
        top_dst,
        [repeat[0], RepeatMode::Stretch],
        [top_scale, top_scale],
    );
    let bottom_src = rect(sx0 + sl, sy1 - sb, (sx1 - sr) - (sx0 + sl), sb);
    let bottom_dst = rect(dxl, dyb, dxr - dxl, dy1 - dyb);
    let bottom_scale = ratio(bottom_dst.height, bottom_src.height);
    paint_piece(
        sink,
        source,
        bottom_src,
        bottom_dst,
        [repeat[0], RepeatMode::Stretch],
        [bottom_scale, bottom_scale],
    );
    let left_src = rect(sx0, sy0 + st, sl, (sy1 - sb) - (sy0 + st));
    let left_dst = rect(dx0, dyt, dxl - dx0, dyb - dyt);
    let left_scale = ratio(left_dst.width, left_src.width);
    paint_piece(
        sink,
        source,
        left_src,
        left_dst,
        [RepeatMode::Stretch, repeat[1]],
        [left_scale, left_scale],
    );
    let right_src = rect(sx1 - sr, sy0 + st, sr, (sy1 - sb) - (sy0 + st));
    let right_dst = rect(dxr, dyt, dx1 - dxr, dyb - dyt);
    let right_scale = ratio(right_dst.width, right_src.width);
    paint_piece(
        sink,
        source,
        right_src,
        right_dst,
        [RepeatMode::Stretch, repeat[1]],
        [right_scale, right_scale],
    );
    if fill {
        let center_src = rect(
            sx0 + sl,
            sy0 + st,
            (sx1 - sr) - (sx0 + sl),
            (sy1 - sb) - (sy0 + st),
        );
        let center_dst = rect(dxl, dyt, dxr - dxl, dyb - dyt);
        let scale_x = if sl.is_finite() && sl > 0.0 {
            wl / sl
        } else {
            ratio(wr, sr)
        };
        let scale_y = if st.is_finite() && st > 0.0 {
            wt / st
        } else {
            ratio(wb, sb)
        };
        paint_piece(
            sink,
            source,
            center_src,
            center_dst,
            repeat,
            [scale_x, scale_y],
        );
    }
}

#[cfg(test)]
mod tests;
