// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Text run painting: resolved run style, glyph parts, selection and decorations.

use super::backgrounds::paint_backgrounds;
use super::decorations::{
    paint_decoration_line, DecorationList, TextDecorationFlags, TextShadowSpec, DEFAULT_THICKNESS,
};
use super::form_control::positive_or;
use super::line_box::{vertical_baseline_x, LinePaintContext};
use crate::sand_style::text_clip::{text_clip_background, GeneratedText};
use crate::sand_style::text_runs::text_clip_may_apply;
use sand::cascade::DocumentStyles;
use crate::rect;
use crate::selected_text::{split_selected, SourceText};
use crate::{
    BlendModeKind, ClipShape, FilterOp, GlyphRunStyle, PaintGlyph, PaintGlyphRun, PaintPartKind,
    PaintSink, Rgba8,
};
use rustc_hash::FxHashMap;
use std::ops::Range;
use wave_dom::NodeId;
use wave_layout::fragment::{LineBox, LineItem};
use wave_layout::geometry::{snap_to_pixel, PhysicalRect};
use wave_layout::view::{LayoutView, Piece};

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ResolvedTextRunStyle {
    pub(crate) color: Rgba8,
    pub(crate) opacity: f32,
    pub(crate) decorations: DecorationList,
    pub(crate) shadows: Vec<TextShadowSpec>,
    pub(crate) glyph_style: GlyphRunStyle,
    pub(crate) rtl_override: bool,
}

/// Round half away from zero without the libm roundf call; wasm has floor and copysign.
#[inline]
pub(super) fn round_half_away(v: f32) -> f32 {
    let (abs, whole) = (v.abs(), v.abs().floor());
    let step = if abs - whole >= 0.5 { 1.0 } else { 0.0 };
    (whole + step).copysign(v)
}

/// Snap a glyph's x to a quarter pixel; a non-finite pen becomes zero instead of NaN.
#[inline]
pub(super) fn snap_glyph_x(x: f32) -> f32 {
    if !x.is_finite() {
        return 0.0;
    }
    round_half_away(x * 4.0) / 4.0
}

#[allow(clippy::too_many_arguments)]
pub(super) fn paint_text_run<S: PaintSink>(
    sink: &mut S,
    styles: Option<&DocumentStyles>,
    view: LayoutView,
    fragment: Piece,
    frag_node: Option<NodeId>,
    decorations: &FxHashMap<NodeId, PhysicalRect>,
    line: &LineBox,
    item: &LineItem,
    ctx: &LinePaintContext<'_>,
    style: &ResolvedTextRunStyle,
    generated: Option<&GeneratedText>,
    text: Option<&SourceText<'_>>,
    glyph_scratch: &mut Vec<PaintGlyph>,
    clip_text_cache: &mut FxHashMap<NodeId, bool>,
) {
    let LineItem::TextRun {
        node_id,
        font_id,
        font_size_px,
        glyph_start,
        glyph_len,
        source_end,
        x,
        y,
        width,
        is_rtl,
        is_vertical,
        ..
    } = item
    else {
        return;
    };
    let start = *glyph_start as usize;
    let end = start.saturating_add(*glyph_len as usize);
    let source = view.glyphs().get(start..end).unwrap_or(&[]);
    let vert = *is_vertical;
    let (bx, by) = if vert {
        (
            snap_to_pixel(
                ctx.abs_origin.x + vertical_baseline_x(ctx, line, *font_id, *font_size_px),
            ),
            ctx.abs_origin.y + *y,
        )
    } else {
        (
            ctx.abs_origin.x + *x,
            snap_to_pixel(ctx.abs_origin.y + line.rect.y + line.baseline),
        )
    };
    let se = *source_end;
    let rtl = *is_rtl || style.rtl_override;
    let ascending = source
        .windows(2)
        .all(|pair| pair[0].cluster <= pair[1].cluster);
    let reverse_source = rtl && ascending && source.len() > 1;
    let selected = text.and_then(|text| text.selected_span(view, item));
    let count = source.len();
    // A long horizontal run skips blocks whose box cannot reach the sink's frame; the margin
    // covers ink past the advance, shadows and blur.
    let cull = !vert && count > 64 && !sink.omits_lines_outside() && !sink.wants_text_run_hint();
    let size = positive_or(*font_size_px, 16.0);
    let (mut rx, mut ry) = (2.0 * size, 2.0 * size);
    for shadow in &style.shadows {
        let blur = 1.5 * shadow.blur.max(0.0);
        rx = rx.max(2.0 * size + shadow.dx.abs() + blur);
        ry = ry.max(2.0 * size + shadow.dy.abs() + blur);
    }
    glyph_scratch.clear();
    glyph_scratch.reserve(if cull { 64 } else { count });
    let mut pen = 0.0;
    // Glyphs of one cluster all draw the same letters. These end where the next cluster in reading
    // order starts, which is the one before it in a right-to-left run.
    let mut prev: Option<(u32, u32)> = None;
    // Glyphs sit at quarters of a pixel, so rounding in layout does not change how they look.
    let snap = snap_glyph_x;
    let glyph_at = |i: usize| {
        let at = if reverse_source { count - 1 - i } else { i };
        &source[at]
    };
    for block_start in (0..count).step_by(64) {
        let block_end = (block_start + 64).min(count);
        if cull {
            let (mut p, mut x0, mut x1) = (pen, f32::INFINITY, f32::NEG_INFINITY);
            let (mut y0, mut y1, mut finite) = (f32::INFINITY, f32::NEG_INFINITY, true);
            for i in block_start..block_end {
                let glyph = glyph_at(i);
                let (gx, gy) = (bx + p + glyph.x_offset, by + glyph.y_offset);
                let end_x = gx + glyph.advance;
                finite = finite && gx.is_finite() && gy.is_finite() && end_x.is_finite();
                (x0, x1) = (x0.min(gx.min(end_x)), x1.max(gx.max(end_x)));
                (y0, y1) = (y0.min(gy), y1.max(gy));
                p += glyph.advance;
            }
            let (w, h) = ((x1 - x0) + 2.0 * rx, (y1 - y0) + 2.0 * ry);
            let bounds = rect(x0 - rx, y0 - ry, w, h);
            if finite && sink.bounds_outside(bounds) {
                pen = p;
                // A skipped block's last cluster ends as a right-to-left run's chain ends it.
                if rtl {
                    let cluster = glyph_at(block_end - 1).cluster;
                    let first = (0..block_end - 1)
                        .rev()
                        .find(|&i| glyph_at(i).cluster != cluster)
                        .map_or(0, |i| i + 1);
                    let before = first.checked_sub(1).map(|i| glyph_at(i).cluster);
                    let end = before.filter(|&next| next > cluster).unwrap_or(se);
                    prev = Some((cluster, end.max(cluster)));
                }
                continue;
            }
        }
        for i in block_start..block_end {
            let glyph = glyph_at(i);
            let cluster = glyph.cluster;
            let next = if rtl {
                prev.map(|(start, end)| if start == cluster { end } else { start })
            } else {
                let mut clusters = source[i..].iter().map(|g| g.cluster);
                clusters.find(|&next| next != cluster)
            };
            let end = next.filter(|&next| next > cluster).unwrap_or(se);
            let end = end.max(cluster);
            // The transform of a vertical run puts its origin on the baseline.
            let (ox, oy) = if vert { (pen, 0.0) } else { (bx + pen, by) };
            glyph_scratch.push(PaintGlyph {
                glyph_id: glyph.glyph_id,
                x: snap(ox + glyph.x_offset),
                y: oy + glyph.y_offset,
                source_start: cluster,
                source_end: end,
            });
            pen += glyph.advance;
            prev = Some((cluster, end));
        }
    }
    paint_text_run_selection(
        sink,
        bx,
        by,
        if vert {
            ctx.abs_origin.x + line.rect.x
        } else {
            ctx.abs_origin.y + line.rect.y
        },
        positive_or(
            if vert {
                line.rect.width
            } else {
                line.rect.height
            },
            positive_or(*font_size_px, 16.0),
        ),
        vert,
        &selected.unwrap_or_default(),
        text.map_or(Rgba8::TRANSPARENT, SourceText::background)
            .with_opacity(style.opacity),
    );
    sink.set_glyph_run_style(Some(style.glyph_style));
    let wants_hint = sink.wants_text_run_hint();
    let text_hint = text.filter(|_| wants_hint).and_then(SourceText::text);
    let bg = styles.and_then(|styles| {
        text_clip_may_apply(ctx, styles, item, generated, clip_text_cache)
            .then(|| {
                text_clip_background(
                    ctx,
                    styles,
                    view,
                    fragment,
                    frag_node,
                    decorations,
                    line,
                    item,
                    generated,
                )
            })
            .flatten()
    });
    if let Some(bg) = bg {
        sink.push_layer(BlendModeKind::Normal, 1.0, Some(ClipShape::Rect(bg.bounds)));
        paint_backgrounds(
            sink,
            None,
            bg.bounds,
            bg.radii,
            ctx.viewport_clip,
            &bg.layers,
        );
        sink.push_mask_layer(ClipShape::Rect(bg.bounds));
        if vert {
            sink.push_transform([0.0, 1.0, -1.0, 0.0, f64::from(bx), f64::from(by)]);
        }
        sink.draw_glyph_run(PaintGlyphRun {
            font_id: *font_id,
            font_size_px: *font_size_px,
            color: Rgba8::new(255, 255, 255, 255),
            baseline_y: by,
            is_vertical: vert,
            glyphs: glyph_scratch.as_slice(),
        });
        if vert {
            sink.pop_transform();
        }
        sink.pop_mask_layer();
        sink.pop_layer();
    }
    if vert {
        sink.push_transform([0.0, 1.0, -1.0, 0.0, f64::from(bx), f64::from(by)]);
    }
    if !style.shadows.is_empty() {
        let mut shadow_glyphs: Vec<PaintGlyph> = Vec::with_capacity(glyph_scratch.len());
        for shadow in style.shadows.iter().rev() {
            let color = shadow.color.with_opacity(style.opacity);
            if color.is_transparent() {
                continue;
            }
            let (dx, dy, baseline) = if vert {
                (shadow.dy, -shadow.dx, by)
            } else {
                (shadow.dx, shadow.dy, by + shadow.dy)
            };
            shadow_glyphs.clear();
            shadow_glyphs.extend(glyph_scratch.iter().map(|glyph| PaintGlyph {
                x: glyph.x + dx,
                y: glyph.y + dy,
                ..*glyph
            }));
            let blurred = shadow.blur > 0.0;
            if blurred {
                sink.push_layer_filter(&[FilterOp::GaussianBlur(shadow.blur * 0.5)]);
                sink.push_layer(BlendModeKind::Normal, 1.0, None);
            }
            sink.draw_glyph_run(PaintGlyphRun {
                font_id: *font_id,
                font_size_px: *font_size_px,
                color,
                baseline_y: baseline,
                is_vertical: vert,
                glyphs: &shadow_glyphs,
            });
            if blurred {
                sink.pop_layer();
            }
        }
    }
    if let Some(node) = node_id {
        sink.begin_part(*node, PaintPartKind::Text);
    }
    let glyphs = glyph_scratch.as_slice();
    let parts = match text {
        Some(text) => text.parts(glyphs),
        None => split_selected(glyphs, &(0..0)).map(|(part, _)| (part, None)),
    };
    let run = PaintGlyphRun {
        font_id: *font_id,
        font_size_px: *font_size_px,
        color: style.color,
        baseline_y: by,
        is_vertical: vert,
        glyphs,
    };
    draw_glyph_parts(sink, run, style.opacity, parts, text_hint);
    if node_id.is_some() {
        sink.end_part();
    }
    sink.set_glyph_run_style(None);
    if vert {
        sink.pop_transform();
    }
    if !style.decorations.is_empty() {
        let size = positive_or(*font_size_px, 0.0);
        let lines = [
            (TextDecorationFlags::UNDERLINE, 0.1),
            (TextDecorationFlags::OVERLINE, -0.8),
            (TextDecorationFlags::LINE_THROUGH, -0.3),
        ];
        let w = width.max(0.0);
        let began = style.decorations.any_flags();
        if let Some(node) = node_id {
            if began {
                sink.begin_part(*node, PaintPartKind::TextDecoration);
            }
        }
        for run in style.decorations.iter().rev() {
            let spec = run.spec;
            let thickness = positive_or(spec.thickness, DEFAULT_THICKNESS);
            let color = spec.color.with_opacity(style.opacity);
            for (flag, ratio) in lines {
                if spec.flags & flag == 0 {
                    continue;
                }
                let offset = size * ratio;
                let line_rect = if vert {
                    rect(bx - offset - thickness, by, thickness, w)
                } else {
                    rect(bx, by + offset, w, thickness)
                };
                paint_decoration_line(sink, line_rect, thickness, run.style, color, vert);
            }
        }
        if began && node_id.is_some() {
            sink.end_part();
        }
    }
}

/// Draw a run's glyphs, with a selected span as its own run; `hint` brackets each run's text.
pub(crate) fn draw_glyph_parts<S: PaintSink>(
    sink: &mut S,
    run: PaintGlyphRun<'_>,
    opacity: f32,
    parts: [(&[PaintGlyph], Option<Rgba8>); 3],
    hint: Option<&str>,
) {
    let PaintGlyphRun {
        font_id,
        font_size_px,
        color,
        baseline_y,
        is_vertical,
        ..
    } = run;
    for (glyphs, selected) in parts.into_iter().filter(|(part, _)| !part.is_empty()) {
        if let Some(text) = hint {
            sink.begin_text_run_hint(text);
        }
        sink.draw_glyph_run(PaintGlyphRun {
            font_id,
            font_size_px,
            color: selected.unwrap_or(color).with_opacity(opacity),
            baseline_y,
            is_vertical,
            glyphs,
        });
        if hint.is_some() {
            sink.end_text_run_hint();
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_text_run_selection<S: PaintSink>(
    sink: &mut S,
    bx: f32,
    by: f32,
    line_start: f32,
    line_height: f32,
    vert: bool,
    selected: &Range<f32>,
    color: Rgba8,
) {
    let (start, length) = (selected.start, selected.end - selected.start);
    if length <= 0.0 || color.is_transparent() {
        return;
    }
    let highlight = if vert {
        rect(line_start, by + start, line_height, length)
    } else {
        rect(bx + start, line_start, length, line_height)
    };
    sink.fill_rect(highlight.pixel_snapped(), color);
}
