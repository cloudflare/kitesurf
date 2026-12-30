// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `text-box-trim` line trims, propagation to block children, and inline box edges.

use wave_dom::Document;
use wave_text::fonts::{FontMetrics, FontRegistry};

use crate::box_tree::{BoxKind, BoxNode, BoxTree};
use crate::context::ConstraintSpace;
use crate::fc::LayoutCtx;
use crate::style_extract::{BoxStyle, DisplayMode, FloatSide, OverEdge, PositionKind, UnderEdge};
use crate::geometry::WritingMode;
use crate::{BoxId, FragmentId};

/// The first or last in-flow child that takes a trim, skipping floats, out-of-flow boxes,
/// outside markers and anonymous blocks that make no line.
pub(crate) fn receiver(
    boxes: &BoxTree,
    doc: Option<&Document>,
    box_id: BoxId,
    end: bool,
) -> Option<BoxId> {
    let mut chosen = None;
    for child in boxes.children(box_id) {
        let Some(node) = boxes.get(child) else {
            continue;
        };
        if node.is_outside_marker() {
            continue;
        }
        let style = boxes.style_by_id(node.style_id);
        if matches!(style.position, PositionKind::Absolute | PositionKind::Fixed)
            || style.float != FloatSide::None
        {
            continue;
        }
        if node.kind == BoxKind::AnonymousBlock && !holds_line(boxes, doc, child) {
            continue;
        }
        chosen = Some(child);
        if !end {
            break;
        }
    }
    chosen
}

/// Whether an anonymous block holds anything that makes a line.
fn holds_line(boxes: &BoxTree, doc: Option<&Document>, box_id: BoxId) -> bool {
    boxes
        .children(box_id)
        .any(|child| makes_line(boxes, doc, child))
}

fn makes_line(boxes: &BoxTree, doc: Option<&Document>, box_id: BoxId) -> bool {
    let Some(node) = boxes.get(box_id) else {
        return false;
    };
    if node.is_outside_marker() {
        return false;
    }
    let style = boxes.style_by_id(node.style_id);
    if matches!(style.position, PositionKind::Absolute | PositionKind::Fixed)
        || style.float != FloatSide::None
    {
        return false;
    }
    match node.kind {
        BoxKind::Text => {
            node.is_placeholder_line()
                || text_makes_line(boxes, doc, box_id, node, style.white_space)
        }
        BoxKind::Inline => {
            style.has_inline_edges()
                || node.is_inline_dom_direct()
                || boxes
                    .children(box_id)
                    .any(|child| makes_line(boxes, doc, child))
        }
        _ => true,
    }
}

fn text_makes_line(
    boxes: &BoxTree,
    doc: Option<&Document>,
    box_id: BoxId,
    node: &BoxNode,
    white_space: wave_text::bidi_segment::WhiteSpaceMode,
) -> bool {
    let text = boxes
        .synthetic_text_of(box_id, node)
        .or_else(|| doc.and_then(|doc| boxes.text_of(box_id, node, doc)));
    let Some(text) = text.filter(|text| !text.is_empty()) else {
        return false;
    };
    if !white_space.collapses_spaces() {
        return true;
    }
    text.bytes()
        .any(|b| !matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0C))
}

/// Whether the box asks for its first or last line to be trimmed.
pub(crate) fn asks(style: &BoxStyle, space: &ConstraintSpace) -> (bool, bool) {
    let trims = matches!(
        style.display,
        DisplayMode::Block
            | DisplayMode::ListItem
            | DisplayMode::FlowRoot
            | DisplayMode::InlineBlock
            | DisplayMode::TableCell
            | DisplayMode::TableCaption
    );
    if !trims {
        return (false, false);
    }
    (
        style.text_box().trim_start() || space.trim_start,
        style.text_box().trim_end() || space.trim_end,
    )
}

/// Whether the box never trims: a fieldset or a text input, textarea or select.
pub(crate) fn ignores(ctx: &LayoutCtx<'_>, box_id: BoxId) -> bool {
    if crate::fc::fieldset::is_fieldset(ctx, box_id) {
        return true;
    }
    let Some(node) = ctx.boxes.get(box_id).and_then(|node| node.node_id) else {
        return false;
    };
    let Some(doc) = ctx.doc else { return false };
    doc.element(node).is_some_and(|el| {
        el.ns().is_html() && matches!(&**doc.tag_name(el), "input" | "textarea" | "select")
    })
}

/// Whether the box is the placeholder line of an empty editing host.
pub(crate) fn placeholder_line(boxes: &BoxTree, box_id: BoxId) -> bool {
    boxes.get(box_id).is_some_and(BoxNode::is_placeholder_line)
        || boxes
            .children(box_id)
            .any(|child| boxes.get(child).is_some_and(BoxNode::is_placeholder_line))
}

fn over_metric(metrics: &FontMetrics, edge: OverEdge) -> f32 {
    match edge {
        OverEdge::Text => metrics.ascent,
        OverEdge::Cap => metrics.cap_height,
        OverEdge::Ex => metrics.x_height,
    }
}

fn under_metric(metrics: &FontMetrics, edge: UnderEdge) -> f32 {
    match edge {
        UnderEdge::Text => metrics.descent,
        UnderEdge::Alphabetic => 0.0,
    }
}

/// The over or under trim of one line, from its strut position and the holder's metrics.
pub(crate) fn line_trim(
    fonts: &FontRegistry,
    style: &BoxStyle,
    ascent: f32,
    descent: f32,
    start: bool,
    requested: bool,
) -> f32 {
    if !requested {
        return 0.0;
    }
    let metrics = crate::fc::inline::style_font_metrics(fonts, style);
    let (b, d) = if style.uses_central_baseline() {
        let b = ascent + (metrics.ascent - metrics.descent) * 0.5;
        (b, ascent + descent - b)
    } else {
        (ascent, descent)
    };
    let over_side = if start {
        style.writing_mode.block_start_is_over()
    } else {
        !style.writing_mode.block_start_is_over()
    };
    if over_side {
        b - over_metric(&metrics, style.text_box().over())
    } else {
        d - under_metric(&metrics, style.text_box().under())
    }
}

/// How far the first line of an anonymous block starts above it.
pub(crate) fn start_trim_of(ctx: &LayoutCtx<'_>, id: FragmentId, mode: WritingMode) -> Option<f32> {
    let fragment = ctx.fragments.get(id)?;
    if let Some(line) = ctx.fragments.lines_for(fragment).first() {
        return Some(if !mode.is_vertical() {
            -line.rect.y
        } else if mode.starts_right() {
            line.rect.x + line.rect.width - fragment.border_rect.width
        } else {
            -line.rect.x
        });
    }
    // The lines of far text are dropped, so take a line that holds nothing but text.
    let style = ctx.boxes.style(fragment.box_id)?;
    let metrics = crate::fc::inline::style_font_metrics(&ctx.text.fonts, style);
    let line = crate::fc::inline::leading_extents(&metrics, style);
    Some(line_trim(
        &ctx.text.fonts,
        style,
        line.over,
        line.under,
        true,
        true,
    ))
}

/// The content-box ascent and descent of an inline box that trims its own edges.
pub(crate) fn inline_box_metrics(fonts: &FontRegistry, style: &BoxStyle) -> Option<(f32, f32)> {
    let text_box = style.text_box();
    if !text_box.trim_start() && !text_box.trim_end() {
        return None;
    }
    let metrics = crate::fc::inline::style_font_metrics(fonts, style);
    let over = over_metric(&metrics, text_box.over());
    let under = under_metric(&metrics, text_box.under());
    let (mut ascent, mut descent) = (metrics.ascent, metrics.descent);
    let start_over = style.writing_mode.block_start_is_over();
    if text_box.trim_start() {
        if start_over {
            ascent = over;
        } else {
            descent = under;
        }
    }
    if text_box.trim_end() {
        if start_over {
            descent = under;
        } else {
            ascent = over;
        }
    }
    Some((ascent, descent))
}

/// The start and end trims of the line an outside marker alone makes.
pub(crate) fn marker_line_trims(
    ctx: &LayoutCtx<'_>,
    marker: BoxId,
    style: &BoxStyle,
    start: bool,
    end: bool,
) -> (f32, f32) {
    if !start && !end {
        return (0.0, 0.0);
    }
    let fonts = &ctx.text.fonts;
    let metrics = crate::fc::inline::style_font_metrics(fonts, style);
    let line = ctx.marker_line_size(marker);
    let (b, d) = if style.writing_mode.is_vertical() {
        let b = line * 0.5 + (metrics.ascent - metrics.descent) * 0.5;
        (b, line - b)
    } else {
        let under = crate::fc::inline::leading_extents(&metrics, style).under;
        (line - under, under)
    };
    let trim = |is_start: bool| {
        let over_side = if is_start {
            style.writing_mode.block_start_is_over()
        } else {
            !style.writing_mode.block_start_is_over()
        };
        if over_side {
            b - over_metric(&metrics, style.text_box().over())
        } else {
            d - under_metric(&metrics, style.text_box().under())
        }
    };
    (
        if start { trim(true) } else { 0.0 },
        if end { trim(false) } else { 0.0 },
    )
}
