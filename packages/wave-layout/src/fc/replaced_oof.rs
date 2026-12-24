// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Replaced element sizing, out-of-flow positioning, and sticky constraints.

use crate::box_tree::{BoxKind, BoxMetadata};
use crate::context::{ConstraintSpace, ExclusionSpace, OofCandidate};
use crate::fc::anchor;
use crate::fc::block::ratio_border_box;
use crate::fc::LayoutCtx;
use crate::field_text::Field;
use crate::fragment::{FragmentInit, FragmentPayload, StickyConstraint};
use crate::geometry::{
    Direction, IntrinsicSizes, PhysicalEdges, PhysicalRect, PhysicalSize, WritingMode,
};
use crate::style_extract::{AlignValue, BoxSizing, BoxStyle, LengthPctAuto, OverflowMode, PositionKind};
use crate::{BoxId, FragmentId};
use rustc_hash::FxHashMap;
use smallvec::SmallVec;
use wave_dom::{Document, NodeId};

mod align;
mod order;
mod text_size;

pub(crate) use align::align_static;
pub(super) use align::static_share;
pub(crate) use order::{attach_in_tree_order, PlacedOof};

const DEFAULT_REPLACED_WIDTH: f32 = 300.0;
const DEFAULT_REPLACED_HEIGHT: f32 = 150.0;

#[derive(Clone, Copy, Debug)]
pub(crate) struct AxisInput {
    pub(crate) cb: f32,
    pub(crate) insets: [Option<f32>; 2],
    pub(crate) size: Option<f32>,
    pub(crate) margins: [Option<f32>; 2],
    pub(crate) static_offset: f32,
    pub(crate) reversed: bool,
    /// Auto margins on the block axis stay equal even when the box overflows.
    pub(crate) block: bool,
    pub(crate) static_end: bool,
}

/// Resolve a replaced element's border-box size from its style and natural dimensions.
pub fn resolve_replaced_size(
    style: &BoxStyle,
    meta: &BoxMetadata,
    space: &ConstraintSpace,
) -> PhysicalSize {
    resolve_replaced_size_inner(style, meta, space, true)
}

/// Whether a box is as wide as its container because nothing but a ratio says how big it is.
pub(crate) fn fills_available(style: &BoxStyle, meta: &BoxMetadata) -> bool {
    let has_natural_size = meta.natural_width.is_some() || meta.natural_height.is_some();
    !has_natural_size && !style.writing_mode.is_vertical() && effective_ratio(style, meta).is_some()
}

/// The size in a container whose own inline size is not known yet.
pub(crate) fn natural_size_in(
    style: &BoxStyle,
    meta: &BoxMetadata,
    space: &ConstraintSpace,
) -> PhysicalSize {
    resolve_replaced_size_inner(style, meta, space, false)
}

fn resolve_replaced_size_inner(
    style: &BoxStyle,
    meta: &BoxMetadata,
    space: &ConstraintSpace,
    shrink: bool,
) -> PhysicalSize {
    let ratio = effective_ratio(style, meta);
    let natural = natural_replaced_size(meta.natural_width, meta.natural_height, ratio);
    let (extra_w, extra_h) = padding_border_extents(style, space.pct_inline);
    let block = space.replaced_block.or(space.pct_block);
    let (wb, hb) = if space.writing_mode.is_vertical() {
        (block, space.pct_inline)
    } else {
        (space.pct_inline, block)
    };
    let vertical = space.writing_mode.is_vertical();
    let margins = style
        .margin
        .map(|v| v.resolve(space.pct_inline).unwrap_or(0.0));
    let room_of = |inline_axis: bool| {
        let value = if inline_axis {
            space.available.inline
        } else if space.definite_block {
            space.available.block
        } else {
            return None;
        };
        value.is_finite().then_some(value)
    };
    let stretch_w = shrink
        .then(|| room_of(!vertical).map(|room| (room - margins[1] - margins[3] - extra_w).max(0.0)))
        .flatten();
    let stretch_h = shrink
        .then(|| room_of(vertical).map(|room| (room - margins[0] - margins[2] - extra_h).max(0.0)))
        .flatten();
    let sizing = style.box_sizing;
    let border_box = ratio_border_box(style);
    let spec_w = if space.ignore_preferred_inline {
        None
    } else {
        stretch_w
            .and_then(|room| style.width.stretch_size(room, wb))
            .or_else(|| resolve_size(style.width, wb, extra_w, sizing))
    };
    let spec_h = stretch_h
        .and_then(|room| style.height.stretch_size(room, hb))
        .or_else(|| resolve_size(style.height, hb, extra_h, sizing));
    let min_w = stretch_w
        .and_then(|room| style.min_width().stretch_size(room, wb))
        .or_else(|| resolve_size(style.min_width(), wb, extra_w, sizing));
    let max_w = stretch_w
        .and_then(|room| style.max_width().stretch_size(room, wb))
        .or_else(|| resolve_size(style.max_width(), wb, extra_w, sizing));
    let min_h = stretch_h
        .and_then(|room| style.min_height().stretch_size(room, hb))
        .or_else(|| resolve_size(style.min_height(), hb, extra_h, sizing));
    let max_h = stretch_h
        .and_then(|room| style.max_height().stretch_size(room, hb))
        .or_else(|| resolve_size(style.max_height(), hb, extra_h, sizing));
    let clamp = |v: f32, lo: Option<f32>, hi: Option<f32>| {
        v.min(hi.unwrap_or(f32::INFINITY)).max(lo.unwrap_or(0.0))
    };
    let spec_w = spec_w.map(|w| clamp(w, min_w, max_w));
    let spec_h = spec_h.map(|h| clamp(h, min_h, max_h));
    let (mut w, mut h) = match (spec_w, spec_h) {
        (Some(w), Some(h)) => (w, h),
        (Some(w), None) => (
            w,
            ratio.map_or(natural.height, |r| {
                ratio_content_h_from_w(r, w, extra_w, extra_h, border_box)
            }),
        ),
        (None, Some(h)) => (
            ratio.map_or(natural.width, |r| {
                ratio_content_w_from_h(r, h, extra_w, extra_h, border_box)
            }),
            h,
        ),
        // A percentage of an unknown width leaves the default width, and `auto` leaves none.
        (None, None) if !shrink && fills_available(style, meta) => match ratio {
            Some(ratio) if is_percent_length(style.width) => (
                DEFAULT_REPLACED_WIDTH,
                ratio_content_h_from_w(ratio, DEFAULT_REPLACED_WIDTH, extra_w, extra_h, border_box),
            ),
            _ => (0.0, 0.0),
        },
        (None, None) => (natural.width, natural.height),
    };
    if shrink {
        (w, h) = shrink_replaced_inline(
            style,
            space,
            meta,
            spec_w,
            spec_h,
            ratio,
            extra_w,
            extra_h,
            border_box,
            min_w,
            (w, h),
        );
    }
    // The ratio only carries a constraint across when neither axis has a size of its own.
    let (content_w, content_h) = if spec_w.is_none() && spec_h.is_none() {
        let natural = w > 0.0 && h > 0.0 && !meta.is_form_control;
        let ratio = ratio.or_else(|| natural.then(|| w / h));
        apply_replaced_constraints(
            (w, h),
            (min_w, max_w),
            (min_h, max_h),
            |h| ratio.map(|r| ratio_content_w_from_h(r, h, extra_w, extra_h, border_box)),
            |w| ratio.map(|r| ratio_content_h_from_w(r, w, extra_w, extra_h, border_box)),
        )
    } else {
        (clamp(w, min_w, max_w), clamp(h, min_h, max_h))
    };
    PhysicalSize {
        width: content_w.max(0.0) + extra_w,
        height: content_h.max(0.0) + extra_h,
    }
}

/// A marker image without natural dimensions is as big as a bullet: its default size, which its
/// aspect ratio has to fit in, is a square of half the font's ascent.
pub(crate) fn marker_image_metadata(
    meta: BoxMetadata,
    style: &BoxStyle,
    fonts: &wave_text::fonts::FontRegistry,
) -> BoxMetadata {
    let metrics = super::inline::style_font_metrics(fonts, style);
    let side = metrics.ascent.round() * 0.5;
    let ratio = meta.aspect_ratio.filter(|r| r.is_finite() && *r > 0.0);
    let (width, height) = match (meta.natural_width, meta.natural_height) {
        (Some(width), Some(height)) => (width, height),
        (Some(width), None) => (width, ratio.map_or(side, |r| width / r)),
        (None, Some(height)) => (ratio.map_or(side, |r| height * r), height),
        (None, None) => {
            let ratio = ratio.unwrap_or(1.0);
            (side.min(side * ratio), side.min(side / ratio))
        }
    };
    BoxMetadata {
        natural_width: Some(width),
        natural_height: Some(height),
        aspect_ratio: None,
        ..meta
    }
}

/// The metadata of a box with the natural size that a control gets from its text.
pub(crate) fn metadata_in(
    ctx: &mut LayoutCtx<'_>,
    id: BoxId,
    space: &ConstraintSpace,
) -> BoxMetadata {
    let boxes = ctx.boxes;
    match boxes.get(id) {
        Some(node) => control_metadata(ctx, node, space),
        None => *boxes.meta(id),
    }
}

pub(crate) fn control_metadata(
    ctx: &mut LayoutCtx<'_>,
    node: &crate::box_tree::BoxNode,
    space: &ConstraintSpace,
) -> BoxMetadata {
    let base = *ctx.boxes.meta_of(node);
    let style = ctx.boxes.style_by_id(node.style_id);
    let marker = node.is_marker_image();
    let meta = control_metadata_of(ctx.doc, node.node_id, style, base, marker, ctx.text);
    let (Some(doc), Some(id)) = (ctx.doc, node.node_id) else {
        return meta;
    };
    if marker || !base.is_form_control || !sizes_itself_by_text(doc, id) {
        return meta;
    }
    let Some(size) = text_size::field_size(ctx, doc, id, style, space) else {
        return meta;
    };
    BoxMetadata {
        natural_width: Some(size.width),
        natural_height: Some(size.height),
        ..base
    }
}

/// Whether a field is as big as its text. A date or time input has a fixed text instead.
pub(crate) fn sizes_itself_by_text(doc: &Document, id: NodeId) -> bool {
    let kind = doc.attr(id, &markup5ever::local_name!("type"));
    !kind.is_some_and(text_size::is_date_or_time) && text_size::is_sized_by_text(doc, id)
}

/// The metadata of a replaced box after what its control type changes, from the DOM and its
/// style. `marker` is a `list-style-image` marker box, which has no element of its own.
pub(crate) fn control_metadata_of(
    doc: Option<&Document>,
    node_id: Option<NodeId>,
    style: &BoxStyle,
    base: BoxMetadata,
    marker: bool,
    text: &mut wave_text::TextContext,
) -> BoxMetadata {
    let mut meta = base;
    if marker {
        return marker_image_metadata(meta, style, &text.fonts);
    }
    if !meta.is_form_control {
        return meta;
    }
    let (Some(doc), Some(id)) = (doc, node_id) else {
        return meta;
    };
    if doc
        .element(id)
        .is_some_and(|el| &*el.local_name == "select")
    {
        let is_listbox = doc
            .element(id)
            .is_some_and(|el| crate::box_builder::listbox_rows(doc, id, el).is_some());
        let mut width = 0.0_f32;
        let mut height = super::inline::control_text_size(text, style, "").height;
        for label in select_option_labels(doc, id, !is_listbox) {
            let size = super::inline::control_text_size(text, style, &label);
            width = width.max(size.width);
            height = height.max(size.height);
        }
        if !is_listbox {
            // The line of a closed select leaves out the line gap of its font.
            let (ascent, descent) = super::inline::style_font_box(&text.fonts, style);
            height = style.line_height.unwrap_or(ascent + descent);
            if super::inline::has_native_look(doc, id) {
                width += 16.0;
                // This look leaves one pixel over and under the line and ignores the line height.
                height = ascent + descent + 2.0;
            }
        }
        // The sum of the advances can be a little more than a whole number, which is no more room.
        const SLACK: f32 = 1.0 / 256.0;
        meta.natural_width = Some((width - SLACK).ceil());
        meta.natural_height = Some(height);
        meta.aspect_ratio = None;
        return meta;
    }
    let is_input = doc.element(id).is_some_and(|el| &*el.local_name == "input");
    let kind = doc
        .attr(id, &markup5ever::local_name!("type"))
        .filter(|_| is_input)
        .unwrap_or("");
    if let Some(width) = text_size::date_time_width(text, style, kind) {
        meta.natural_width = Some(width);
        return meta;
    }
    if !is_input {
        return meta;
    }
    let label = if kind.eq_ignore_ascii_case("image") {
        match doc.attr(id, &markup5ever::local_name!("alt")) {
            Some(alt) if alt.is_empty() => {
                meta.natural_width = Some(0.0);
                meta.natural_height = Some(0.0);
                meta.aspect_ratio = None;
                return meta;
            }
            Some(alt) => alt,
            None => "Submit",
        }
    } else {
        let default = if kind.eq_ignore_ascii_case("button") {
            ""
        } else if kind.eq_ignore_ascii_case("submit") {
            "Submit"
        } else if kind.eq_ignore_ascii_case("reset") {
            "Reset"
        } else {
            return meta;
        };
        doc.attr(id, &markup5ever::local_name!("value"))
            .unwrap_or(default)
    };
    let size = super::inline::control_text_size(text, style, label);
    meta.natural_width = Some(size.width);
    meta.natural_height = Some(if super::inline::has_native_look(doc, id) {
        // The native look ignores the line height.
        super::inline::text_field_metrics(Some(&text.fonts), style).2
    } else {
        size.height
    });
    meta.aspect_ratio = None;
    meta
}

/// The text of every option. A closed select indents the options of a group by four spaces.
fn select_option_labels(doc: &Document, select: NodeId, indent: bool) -> Vec<String> {
    let mut labels = Vec::new();
    let mut stack: Vec<(NodeId, bool)> = doc
        .children(select)
        .into_iter()
        .rev()
        .map(|id| (id, false))
        .collect();
    while let Some((id, in_group)) = stack.pop() {
        let Some(el) = doc.element(id) else {
            continue;
        };
        if !el.ns.is_html() {
            continue;
        }
        let name: &str = &el.local_name;
        if name == "option" {
            let text = doc.text_content(id);
            let is_indented = indent && in_group;
            labels.push(if is_indented {
                format!("    {text}")
            } else {
                text
            });
        } else if name != "select" && name != "selectedcontent" {
            let in_group = in_group || name == "optgroup";
            stack.extend(doc.children(id).into_iter().rev().map(|id| (id, in_group)));
        }
    }
    labels
}

/// Measure the intrinsic inline size of a replaced box.
pub fn measure_replaced(
    ctx: &mut LayoutCtx<'_>,
    box_id: BoxId,
    space: &ConstraintSpace,
) -> IntrinsicSizes {
    let Some(node) = ctx.boxes.get(box_id) else {
        return IntrinsicSizes::default();
    };
    let style = ctx.boxes.style_by_id(node.style_id);
    let meta = control_metadata(ctx, node, space);
    measure_replaced_of(style, &meta, space)
}

/// The intrinsic inline size of a replaced box from its style and metadata.
pub(crate) fn measure_replaced_of(
    style: &BoxStyle,
    meta: &BoxMetadata,
    space: &ConstraintSpace,
) -> IntrinsicSizes {
    let local_space;
    // A percentage of the size that is being measured counts as `auto`.
    let min_inline = if space.writing_mode.is_vertical() {
        style.min_height()
    } else {
        style.min_width()
    };
    let is_cyclic = has_percent_inline_size(style, space.writing_mode);
    let space = if is_cyclic || is_percent_length(min_inline) {
        local_space = ConstraintSpace {
            pct_inline: None,
            ..space.clone()
        };
        &local_space
    } else {
        space
    };
    let size = resolve_replaced_size_inner(style, meta, space, false);
    let (ew, eh) = padding_border_extents(style, space.pct_inline);
    let (w, h) = ((size.width - ew).max(0.0), (size.height - eh).max(0.0));
    let inline = if space.writing_mode.is_vertical() {
        h
    } else {
        w
    };
    // Inline replaced percentages resolve against the containing block, not min-content.
    let cyclic_percent = space.pct_inline.is_none()
        && !meta.is_form_control
        && !crate::box_tree::is_inline_level_box(BoxKind::Replaced, style.display)
        && has_percent_inline_size(style, space.writing_mode);
    IntrinsicSizes {
        min_content: if cyclic_percent { 0.0 } else { inline },
        max_content: inline,
    }
}

/// First baseline of a control from its border box top. `inline::control_baseline` reads only the
/// document, the node id and the fonts from its context, so one box stands in for it.
pub(crate) fn control_baseline_of(
    doc: Option<&Document>,
    node_id: Option<NodeId>,
    text: &mut wave_text::TextContext,
    content_top: f32,
    content_height: f32,
    style: &BoxStyle,
) -> Option<f32> {
    let node_id = node_id?;
    let mut boxes = crate::box_tree::BoxTree::new();
    let style_id = boxes.push_style(style.clone());
    let id = boxes.alloc_box(crate::box_tree::BoxNode::new(
        BoxKind::Replaced,
        Some(node_id),
        style_id,
    ));
    let mut fragments = crate::fragment::FragmentTree::new();
    let mut cache = crate::fragment::LayoutCache::new();
    let ctx = LayoutCtx::new(doc, &boxes, text, &mut fragments, &mut cache);
    super::inline::control_baseline(&ctx, id, content_top, content_height, style)
}

/// First and last baseline of a replaced box from its border box top, as `layout_replaced` writes
/// them. Only controls have a baseline of their own; another replaced box sits on its end.
pub(crate) fn replaced_baselines(
    doc: Option<&Document>,
    node_id: Option<NodeId>,
    style: &BoxStyle,
    meta: &BoxMetadata,
    space: &ConstraintSpace,
    text: &mut wave_text::TextContext,
) -> (Option<f32>, Option<f32>) {
    let size = if space.used_inline.is_some() || space.used_block.is_some() {
        used_replaced_size(style, meta, space)
    } else {
        resolve_replaced_size(style, meta, space)
    };
    replaced_baselines_at(doc, node_id, style, space.pct_inline, size, text)
}

/// First and last baseline of a replaced box with the border box `size`, as `layout_replaced`
/// writes them.
pub(crate) fn replaced_baselines_at(
    doc: Option<&Document>,
    node_id: Option<NodeId>,
    style: &BoxStyle,
    basis: Option<f32>,
    size: PhysicalSize,
    text: &mut wave_text::TextContext,
) -> (Option<f32>, Option<f32>) {
    let (_, extra_h) = padding_border_extents(style, basis);
    let height = (size.height - extra_h).max(0.0);
    let edge = resolved_border(style);
    let pad = resolved_padding(style, basis);
    let baseline = control_baseline_of(doc, node_id, text, edge.top + pad.top, height, style)
        .map_or(size.height, |baseline| baseline.min(size.height));
    (Some(baseline), Some(size.height))
}

/// Inner wrapper padding of 2px and swatch border of 1px on each side of a color input.
const COLOR_CONTROL_MIN_WIDTH: f32 = 6.0;

/// The least content-box inline size of a control whose preferred size is a percentage, which
/// counts as zero there. Returns None when the control keeps its natural width.
pub(crate) fn compressed_control(
    boxes: &crate::box_tree::BoxTree,
    node: &crate::box_tree::BoxNode,
    size: LengthPctAuto,
    pb: f32,
    sizing: BoxSizing,
) -> Option<f32> {
    if node.kind != BoxKind::Replaced || !size.has_percentage() {
        return None;
    }
    let meta = boxes.meta_of(node);
    if !meta.is_compressible {
        return None;
    }
    let least = resolve_size(size, Some(0.0), pb, sizing)?.max(0.0);
    if meta.is_color_input {
        return Some(least.max(COLOR_CONTROL_MIN_WIDTH));
    }
    Some(least)
}

pub(crate) fn has_percent_inline_size(style: &BoxStyle, mode: WritingMode) -> bool {
    let (preferred, maximum) = if mode.is_vertical() {
        (style.height, style.max_height())
    } else {
        (style.width, style.max_width())
    };
    is_percent_length(preferred) || is_percent_length(maximum)
}

fn is_percent_length(value: LengthPctAuto) -> bool {
    matches!(value, LengthPctAuto::Percent(_))
        || matches!(value, LengthPctAuto::Calc { pct, .. } if pct != 0.0)
}

/// Lay out a replaced element as a leaf fragment at the resolved border-box size.
pub fn layout_replaced(
    ctx: &mut LayoutCtx<'_>,
    box_id: BoxId,
    space: &ConstraintSpace,
) -> FragmentId {
    let Some(node) = ctx.boxes.get(box_id) else {
        return ctx.fragments.alloc_fragment(FragmentInit::new(
            box_id,
            None,
            PhysicalRect::default(),
        ));
    };
    let style = ctx.boxes.style_by_id(node.style_id);
    let content_sized = space.content_sized_box(box_id, style);
    let (style, space) = content_sized
        .as_deref()
        .map_or((style, space), |own| (&own.0, &own.1));
    let meta = &control_metadata(ctx, node, space);
    let size = if space.used_inline.is_some() || space.used_block.is_some() {
        used_replaced_size(style, meta, space)
    } else {
        resolve_replaced_size(style, meta, space)
    };
    style.resolve_deferred_transform(size.width, size.height);
    let stacking = ctx.creates_stacking_context(box_id);
    let border_rect = PhysicalRect {
        x: 0.0,
        y: 0.0,
        width: size.width,
        height: size.height,
    };
    let m = style
        .margin
        .map(|v| v.resolve(space.pct_inline).unwrap_or(0.0));
    let (extra_w, extra_h) = padding_border_extents(style, space.pct_inline);
    let width = (size.width - extra_w).max(0.0);
    let height = (size.height - extra_h).max(0.0);
    let control = node.node_id.filter(|_| meta.is_form_control);
    let text = control.zip(ctx.doc).and_then(|(node, doc)| {
        let field = Field {
            doc,
            node,
            style,
            width,
            height,
        };
        let last = ctx.prev_fragments.and_then(|tree| tree.field_of(node));
        field.lay_out(ctx.text, last.map(|(_, text)| text), None)
    });
    let (edge, pad) = (
        resolved_border(style),
        resolved_padding(style, space.pct_inline),
    );
    let baseline = super::inline::control_baseline(ctx, box_id, edge.top + pad.top, height, style)
        .map_or(size.height, |baseline| baseline.min(size.height));
    let scroll = text
        .as_ref()
        .map_or(size, |text| text.scroll_size(size, height, edge.bottom));
    let fragment = ctx.fragments.alloc_fragment(
        FragmentInit::new(box_id, node.node_id, border_rect)
            .scroll_overflow(scroll)
            .clips_overflow(scroll != size)
            .padding(resolved_padding(style, space.pct_inline))
            .border(resolved_border(style))
            .margin(edges(m[0], m[1], m[2], m[3]))
            .baselines(Some(baseline), Some(size.height))
            .z_index(style.z_index())
            .stacking_context(stacking)
            .positioned(style.position != PositionKind::Static)
            .float(style.float != crate::style_extract::FloatSide::None),
    );
    if let Some(text) = text {
        ctx.fragments.set_field_text(fragment, text);
    }
    fragment
}

pub(crate) fn used_replaced_size(
    style: &BoxStyle,
    meta: &BoxMetadata,
    space: &ConstraintSpace,
) -> PhysicalSize {
    let mode = space.writing_mode;
    let (extra_w, extra_h) = padding_border_extents(style, space.pct_inline);
    let ratio = effective_ratio(style, meta);
    let border_box = ratio_border_box(style);
    let natural = natural_replaced_size(meta.natural_width, meta.natural_height, ratio);
    let (content_w, content_h) = if mode.is_vertical() {
        (space.used_block, space.used_inline)
    } else {
        (space.used_inline, space.used_block)
    };
    let (w, h) = match (content_w, content_h) {
        (Some(w), Some(h)) => (w, h),
        (Some(w), None) => (
            w,
            ratio.map_or(natural.height, |r| {
                ratio_content_h_from_w(r, w, extra_w, extra_h, border_box)
            }),
        ),
        (None, Some(h)) => (
            ratio.map_or(natural.width, |r| {
                ratio_content_w_from_h(r, h, extra_w, extra_h, border_box)
            }),
            h,
        ),
        (None, None) => (natural.width, natural.height),
    };
    PhysicalSize {
        width: w.max(0.0) + extra_w,
        height: h.max(0.0) + extra_h,
    }
}

/// Lay out out-of-flow candidates against their containing block and append them to it.
pub fn layout_oof_candidates(
    ctx: &mut LayoutCtx<'_>,
    cb_fragment: FragmentId,
    cb_padding_rect: PhysicalRect,
    viewport: PhysicalSize,
    candidates: Vec<OofCandidate>,
) {
    let placed = ctx.place_for_block(cb_fragment, cb_padding_rect, viewport, candidates);
    if !ctx.is_in_place(cb_fragment) {
        attach_in_tree_order(ctx, cb_fragment, &placed);
    } else if let Some(in_place) = ctx.in_place.as_mut() {
        in_place.placed = placed;
    }
}

/// Lay out candidates without linking them, for a caller that resolves several containing
/// blocks into one fragment and has to order all of their boxes together.
#[cfg_attr(hotpath_wasm, hotpath::measure)]
pub(crate) fn place_oof_candidates(
    ctx: &mut LayoutCtx<'_>,
    cb_fragment: FragmentId,
    mut cb_padding_rect: PhysicalRect,
    viewport: PhysicalSize,
    candidates: Vec<OofCandidate>,
) -> Vec<PlacedOof> {
    let boxes = ctx.boxes;
    if !candidates.is_empty() {
        let inset = super::fieldset::padding_box_inset(ctx, cb_fragment);
        cb_padding_rect.y += inset;
        cb_padding_rect.height -= inset;
    }
    let mut placed = Vec::with_capacity(candidates.len());
    let mut ancestor_offsets = FxHashMap::default();
    let mut pending = candidates;
    let mut next = 0usize;
    while next < pending.len() {
        let candidate = pending[next];
        next += 1;
        let Some(node) = boxes.get(candidate.box_id) else {
            continue;
        };
        let style = boxes.style_by_id(node.style_id);
        let meta = *boxes.meta_of(node);
        let kind = node.kind;
        let cb_box = ctx
            .fragments
            .get(cb_fragment)
            .map_or(candidate.box_id, |f| f.box_id);
        let cb_is_fixed_cb = ctx.boxes.root() == Some(cb_box)
            || ctx
                .boxes
                .style(cb_box)
                .is_some_and(|style| style.is_fixed_cb());
        let cb = containing_block_for(
            ctx,
            candidate,
            cb_box,
            cb_fragment,
            cb_padding_rect,
            viewport,
        );
        let cb_w = cb.width.max(0.0);
        let cb_h = cb.height.max(0.0);
        let cb_direction = boxes
            .style(cb_box)
            .map_or(Direction::Ltr, |style| style.direction);
        let cb_mode = boxes
            .style(cb_box)
            .map_or(WritingMode::HorizontalTb, |style| style.writing_mode);
        let sides = PhysicalEdges {
            top: 0.0,
            right: 1.0,
            bottom: 2.0,
            left: 3.0,
        }
        .to_logical(cb_mode, cb_direction);
        let x_reversed = sides.inline_start == 1.0 || sides.block_start == 1.0;
        let y_reversed = sides.inline_start == 2.0 || sides.block_start == 2.0;
        let anchors = anchor::Anchors::resolve(
            ctx,
            candidate.box_id,
            cb_box,
            cb_fragment,
            cb_padding_rect,
            PhysicalSize {
                width: cb_w,
                height: cb_h,
            },
            style,
        );
        let mode = style.writing_mode;
        let limited = ctx
            .has_keyword_limits(candidate.box_id, style)
            .then(|| positioned_limits(ctx, candidate.box_id, style, (cb_w, cb_h)));
        let style = limited.as_deref().unwrap_or(style);
        let basis = Some(if mode.is_vertical() { cb_h } else { cb_w });
        let padding = resolved_padding(style, basis);
        let border = resolved_border(style);
        let extra_w = padding.left + padding.right + border.left + border.right;
        let extra_h = padding.top + padding.bottom + border.top + border.bottom;
        let margin = anchors
            .margins(style.margin)
            .map(|v| resolve_length(v, basis));
        let [top, right, bottom, left] = anchors.insets(style.inset());
        let width_lp = anchors.width(style.width);
        let height_lp = anchors.height(style.height);
        let h_insets = [
            resolve_length(left, Some(cb_w)),
            resolve_length(right, Some(cb_w)),
        ];
        let v_insets = [
            resolve_length(top, Some(cb_h)),
            resolve_length(bottom, Some(cb_h)),
        ];
        let static_pos = candidate.static_pos;
        let known_origin = candidate
            .origin
            .and_then(|origin| ctx.fragments.offset_within(origin, cb_fragment));
        let origin = known_origin.unwrap_or_default();
        let h_center = if h_insets[0].is_none() && h_insets[1].is_none() {
            static_pos.x_center.map(|center| center + origin.x - cb.x)
        } else {
            None
        };
        let v_center = if v_insets[0].is_none() && v_insets[1].is_none() {
            static_pos.y_center.map(|center| center + origin.y - cb.y)
        } else {
            None
        };
        let h_space = h_center.map(|center| (2.0 * center.min(cb_w - center)).max(0.0));
        let v_space = v_center.map(|center| (2.0 * center.min(cb_h - center)).max(0.0));
        let mut horizontal = AxisInput {
            cb: cb_w,
            insets: h_insets,
            size: resolve_length(width_lp, Some(cb_w))
                .map(|v| to_border_box(v.max(0.0), extra_w, style.box_sizing)),
            margins: [margin[3], margin[1]],
            static_offset: static_pos.x + origin.x - cb.x,
            reversed: x_reversed,
            block: mode.is_vertical(),
            static_end: static_pos.x_end,
        };
        let mut vertical = AxisInput {
            cb: cb_h,
            insets: v_insets,
            size: resolve_length(height_lp, Some(cb_h))
                .map(|v| to_border_box(v.max(0.0), extra_h, style.box_sizing)),
            margins: [margin[0], margin[2]],
            static_offset: static_pos.y + origin.y - cb.y,
            reversed: y_reversed,
            block: !mode.is_vertical(),
            static_end: static_pos.y_end,
        };
        let min_w = resolve_size(style.min_width(), Some(cb_w), extra_w, style.box_sizing)
            .or_else(|| {
                style.min_width().is_auto_basis_calc().then(|| {
                    style
                        .min_width()
                        .calc_size_auto(0.0, extra_w, style.box_sizing, Some(cb_w))
                })
            })
            .unwrap_or(0.0)
            .max(0.0);
        let max_w = resolve_size(style.max_width(), Some(cb_w), extra_w, style.box_sizing)
            .or_else(|| {
                style.max_width().is_auto_basis_calc().then(|| {
                    style.max_width().calc_size_auto(
                        f32::INFINITY,
                        extra_w,
                        style.box_sizing,
                        Some(cb_w),
                    )
                })
            })
            .unwrap_or(f32::INFINITY)
            .max(min_w);
        let limit_h = |value: LengthPctAuto, auto_content: f32| {
            if value == LengthPctAuto::Stretch {
                let insets = v_insets.map(|inset| inset.or(Some(0.0)));
                return stretch_content(cb_h, insets, margin[0], margin[2], extra_h);
            }
            resolve_size(value, Some(cb_h), extra_h, style.box_sizing).or_else(|| {
                value.is_auto_basis_calc().then(|| {
                    value.calc_size_auto(auto_content, extra_h, style.box_sizing, Some(cb_h))
                })
            })
        };
        let min_h = limit_h(style.min_height(), 0.0).unwrap_or(0.0).max(0.0);
        let max_h = limit_h(style.max_height(), f32::INFINITY)
            .unwrap_or(f32::INFINITY)
            .max(min_h);
        let spec_w = resolve_size(width_lp, Some(cb_w), extra_w, style.box_sizing)
            .map(|w| w.clamp(min_w, max_w));
        let spec_h = resolve_size(height_lp, Some(cb_h), extra_h, style.box_sizing)
            .map(|h| h.clamp(min_h, max_h));
        let ratio = effective_ratio(style, &meta);
        let border_box = ratio_border_box(style);
        let (pref_w, pref_h) = match ratio {
            Some(r) => match (spec_w, spec_h) {
                (Some(w), Some(h)) => (Some(w), Some(h)),
                (Some(w), None) => (
                    Some(w),
                    Some(ratio_content_h_from_w(r, w, extra_w, extra_h, border_box)),
                ),
                (None, Some(h)) => (
                    Some(ratio_content_w_from_h(r, h, extra_w, extra_h, border_box)),
                    Some(h),
                ),
                (None, None) => (None, None),
            },
            None => (spec_w, spec_h),
        };
        let is_table = matches!(kind, BoxKind::Table | BoxKind::AnonymousTableWrapper);
        let mut content_w = pref_w;
        let mut content_h = pref_h;
        let align_h = align::between_insets(style, cb_mode, &anchors, true);
        let align_v = align::between_insets(style, cb_mode, &anchors, false);
        // Controls stretch like blocks. Other replaced boxes have the size that they have in the
        // flow.
        let is_replaced = kind == BoxKind::Replaced && !meta.is_form_control;
        if is_replaced {
            let room = PhysicalSize {
                width: room_between(cb_w, h_insets),
                height: room_between(cb_h, v_insets),
            };
            let size = replaced_size_in(style, &meta, (cb_w, cb_h), room, (width_lp, height_lp));
            content_w = Some((size.width - extra_w).max(0.0));
            content_h = Some((size.height - extra_h).max(0.0));
        }
        let can_stretch = |align: Option<align::Alignment>, own: AlignValue, horizontal: bool| {
            align.is_none()
                && anchors.stretches(horizontal)
                && (!(is_table || is_replaced) || own == AlignValue::Stretch)
        };
        let (own_h, own_v) = if cb_mode.is_vertical() {
            (style.align_self(), style.justify_self())
        } else {
            (style.justify_self(), style.align_self())
        };
        let stretched_w = stretch_content(cb_w, h_insets, margin[3], margin[1], extra_w);
        let stretched_h = stretch_content(cb_h, v_insets, margin[0], margin[2], extra_h);
        // Only `auto` stretches between insets; the content keywords keep their own size.
        if width_lp.is_auto_sizing() && can_stretch(align_h, own_h, true) {
            let stretched_w = stretched_w
                .map(|w| width_lp.calc_size_auto(w, extra_w, style.box_sizing, Some(cb_w)));
            content_w = if is_replaced {
                stretched_w.or(content_w)
            } else {
                content_w.or(stretched_w)
            };
        } else if width_lp == LengthPctAuto::Stretch && !is_table {
            let insets = h_insets.map(|inset| inset.or(Some(0.0)));
            content_w = stretch_content(cb_w, insets, margin[3], margin[1], extra_w);
        }
        if height_lp.is_auto_sizing() && can_stretch(align_v, own_v, false) {
            let stretched_h = stretched_h
                .map(|h| height_lp.calc_size_auto(h, extra_h, style.box_sizing, Some(cb_h)));
            content_h = if is_replaced {
                stretched_h.or(content_h)
            } else {
                content_h.or(stretched_h)
            };
        } else if height_lp == LengthPctAuto::Stretch && !is_table {
            let insets = v_insets.map(|inset| inset.or(Some(0.0)));
            content_h = stretch_content(cb_h, insets, margin[0], margin[2], extra_h);
        }
        let both_auto = width_lp.is_auto_sizing() && height_lp.is_auto_sizing();
        if ratio.is_some() && both_auto && !is_replaced {
            if mode.is_vertical() {
                if let Some(h) = stretched_h.filter(|_| align_v.is_none()) {
                    content_h = Some(h);
                    content_w = None;
                }
            } else if let Some(w) = stretched_w.filter(|_| align_h.is_none()) {
                content_w = Some(w);
                content_h = None;
            }
        }
        // The ratio carries a limit over only if no axis has a size of its own.
        let has_own_size = is_replaced
            || spec_w.is_some()
            || spec_h.is_some()
            || width_lp.is_auto_basis_calc()
            || height_lp.is_auto_basis_calc();
        let (eff_min_w, eff_max_w, eff_min_h, eff_max_h) = match ratio {
            Some(r) if !has_own_size => {
                let min_w_from_h = if min_h > 0.0 {
                    ratio_content_w_from_h(r, min_h, extra_w, extra_h, border_box)
                } else {
                    0.0
                };
                let min_h_from_w = if min_w > 0.0 {
                    ratio_content_h_from_w(r, min_w, extra_w, extra_h, border_box)
                } else {
                    0.0
                };
                let min_w_eff = min_w.max(min_w_from_h.min(max_w));
                let max_w_eff = max_w
                    .min(ratio_content_w_from_h(r, max_h, extra_w, extra_h, border_box).max(min_w));
                let min_h_eff = min_h.max(min_h_from_w.min(max_h));
                let max_h_eff = max_h
                    .min(ratio_content_h_from_w(r, max_w, extra_w, extra_h, border_box).max(min_h));
                (
                    min_w_eff,
                    max_w_eff.max(min_w_eff),
                    min_h_eff,
                    max_h_eff.max(min_h_eff),
                )
            }
            _ => (min_w, max_w, min_h, max_h),
        };
        if let Some(w) = content_w {
            content_w = Some(w.clamp(eff_min_w, eff_max_w));
        }
        if let Some(h) = content_h {
            content_h = Some(h.clamp(eff_min_h, eff_max_h));
        }
        if let Some(r) = ratio {
            if content_w.is_some() && content_h.is_none() {
                content_h = content_w.map(|w| {
                    ratio_content_h_from_w(r, w, extra_w, extra_h, border_box)
                        .clamp(eff_min_h, eff_max_h)
                });
            } else if content_h.is_some() && content_w.is_none() {
                content_w = content_h.map(|h| {
                    ratio_content_w_from_h(r, h, extra_w, extra_h, border_box)
                        .clamp(eff_min_w, eff_max_w)
                });
            }
        }
        if mode.is_vertical() {
            if content_h.is_none() {
                let basis = if height_lp.is_auto_sizing() {
                    v_space.unwrap_or(cb_h)
                } else {
                    cb_h
                };
                let available = (basis
                    - v_insets[0].unwrap_or(0.0)
                    - v_insets[1].unwrap_or(0.0)
                    - margin[0].unwrap_or(0.0)
                    - margin[2].unwrap_or(0.0)
                    - extra_h)
                    .max(0.0);
                let shrink =
                    shrink_inline_size(ctx, candidate.box_id, cb_w, cb_h, style, available);
                content_h = Some(shrink.clamp(eff_min_h, eff_max_h));
            }
            if content_w.is_none() {
                if let Some(r) = ratio {
                    content_w = content_h.map(|h| {
                        ratio_content_w_from_h(r, h, extra_w, extra_h, border_box)
                            .clamp(eff_min_w, eff_max_w)
                    });
                }
            }
        } else if content_w.is_none() {
            let basis = if width_lp.is_auto_sizing() {
                h_space.unwrap_or(cb_w)
            } else {
                cb_w
            };
            let available = (basis
                - h_insets[0].unwrap_or(0.0)
                - h_insets[1].unwrap_or(0.0)
                - margin[3].unwrap_or(0.0)
                - margin[1].unwrap_or(0.0)
                - extra_w)
                .max(0.0);
            let shrink = shrink_inline_size(ctx, candidate.box_id, cb_w, cb_h, style, available);
            content_w = Some(shrink.clamp(eff_min_w, eff_max_w));
            if content_h.is_none() {
                if let Some(r) = ratio {
                    content_h = content_w.map(|w| {
                        ratio_content_h_from_w(r, w, extra_w, extra_h, border_box)
                            .clamp(eff_min_h, eff_max_h)
                    });
                }
            }
        }
        // The box does not know its insets, so its height within such a limit is settled here.
        let has_stretch_limit =
            [style.min_height(), style.max_height()].contains(&LengthPctAuto::Stretch);
        if has_stretch_limit && content_h.is_none() && !mode.is_vertical() && !is_table {
            let space = child_constraint_space(cb, style, content_w, None, false);
            let natural = ctx.content_height(candidate.box_id, style, &space) - extra_h;
            content_h = Some(natural.max(0.0).clamp(eff_min_h, eff_max_h));
        }
        let border_w = content_w.map(|w| (w + extra_w).max(0.0));
        let border_h = content_h.map(|h| (h + extra_h).max(0.0));
        let block_stretched = v_insets[0].is_some() && v_insets[1].is_some();
        let ratio_auto_block = !mode.is_vertical()
            && kind != BoxKind::Replaced
            && height_lp.is_auto_sizing()
            && ratio.is_some()
            && !block_stretched
            && spec_h.is_none();
        let height_definite = content_h.is_some() && !ratio_auto_block;
        let used_content_h = if ratio_auto_block { None } else { content_h };
        let mut space =
            child_constraint_space(cb, style, content_w, used_content_h, height_definite);
        // The limits of the box count from the containing block. Nothing in the box reads this
        // height, as the box has no definite one.
        let cb_block = if mode.is_vertical() { cb_w } else { cb_h };
        space.pct_block = space.pct_block.or(Some(cb_block));
        // Its place is not known yet, so all text in it gets lines. A start that is not infinite
        // lets that text go again once it is far from the screen, and lets edits stay in place.
        space.keep_inline_band = (f32::MIN, f32::INFINITY);
        let oof_before = ctx.oof_candidates.len();
        let frag_id = ctx.layout_child(candidate.box_id, &space, &mut ExclusionSpace::new());
        if cb_is_fixed_cb && ctx.oof_candidates.len() > oof_before {
            pending.extend(ctx.oof_candidates.drain(oof_before..));
        }
        let frag = ctx.fragments.get(frag_id);
        // A table is laid out at its own size, including its outer collapsed border.
        let use_laid = is_table && frag.is_some();
        let laid = frag.map_or(PhysicalSize::default(), |f| PhysicalSize {
            width: f.border_rect.width,
            height: f.border_rect.height,
        });
        let width = if use_laid {
            laid.width
        } else {
            border_w.unwrap_or_else(|| {
                let w = laid.width;
                if mode.is_vertical() {
                    (w - extra_w).clamp(eff_min_w, eff_max_w) + extra_w
                } else {
                    w
                }
            })
        };
        let height = if use_laid {
            laid.height
        } else if ratio_auto_block {
            laid.height
        } else {
            border_h.unwrap_or(laid.height)
        };
        horizontal.size = horizontal
            .size
            .or(if use_laid { Some(width) } else { border_w })
            .or(Some(width));
        vertical.size = vertical
            .size
            .or(if ratio_auto_block || use_laid {
                Some(height)
            } else {
                border_h
            })
            .or(Some(height));
        let viewport_fixed = candidate.is_fixed && ctx.boxes.root() == Some(cb_box);
        let (hm_start, hm_end, h_pos) = solve_axis(&horizontal, width);
        let (vm_start, vm_end, v_pos) = solve_axis(&vertical, height);
        // The way up from the origin already goes through the positioned boxes around this one.
        let (ancestor_x, ancestor_y) = match known_origin {
            Some(_) => (0.0, 0.0),
            None => oof_ancestor_offset(ctx, candidate.box_id, cb_fragment, &mut ancestor_offsets),
        };
        let mut x = cb.x + h_pos;
        let mut y = cb.y + v_pos;
        let starts_at_end = |horizontal| align::Sides {
            container: axis_start_is_physical_end(cb_mode, cb_direction, horizontal),
            own: axis_start_is_physical_end(mode, style.direction, horizontal),
        };
        if let Some(align) = align_h {
            let outer = hm_start + width + hm_end;
            if let Some(start) = align.start(&horizontal, outer, starts_at_end(true), true) {
                x = cb.x + start + hm_start;
            }
        }
        if let Some(align) = align_v {
            let outer = vm_start + height + vm_end;
            if let Some(start) = align.start(&vertical, outer, starts_at_end(false), false) {
                y = cb.y + start + vm_start;
            }
        }
        if h_insets[0].is_none() && h_insets[1].is_none() {
            x += ancestor_x;
        }
        if v_insets[0].is_none() && v_insets[1].is_none() {
            y += ancestor_y;
        }
        if anchors.fallback_center(true) && h_insets[0].is_none() && h_insets[1].is_none() {
            x = cb.x + (cb_w - width) * 0.5;
        }
        if anchors.fallback_center(false) && v_insets[0].is_none() && v_insets[1].is_none() {
            y -= height * 0.5;
        }
        if let Some(area) = anchors.area() {
            x = cb.x + area.x(width);
            y = cb.y + area.y(height);
        }
        if let Some(center) = anchors.center(true) {
            x = cb.x + center - width * 0.5;
        }
        if let Some(center) = anchors.center(false) {
            y = cb.y + center - height * 0.5;
        }
        if let Some(center) = h_center {
            x = cb.x + center - (width + hm_start + hm_end) * 0.5 + hm_start;
        }
        if let Some(center) = v_center {
            y = cb.y + center - (height + vm_start + vm_end) * 0.5 + vm_start;
        }
        let rect = PhysicalRect {
            x,
            y,
            width,
            height,
        };
        if let Some(fragment) = ctx.fragments.get_mut(frag_id) {
            fragment.border_rect = rect;
            fragment.set_positioned(true);
            fragment.set_fixed_position(viewport_fixed);
            fragment.set_anchor_zero_axes(anchors.zero_axes());
        }
        ctx.fragments
            .set_margin(frag_id, edges(vm_start, hm_end, vm_end, hm_start));
        ctx.fragments.set_padding(frag_id, padding);
        ctx.fragments.set_border(frag_id, border);
        set_oof_local_ink(ctx, frag_id, width, height);
        if !viewport_fixed {
            expand_cb_scroll_overflow(ctx, cb_fragment, frag_id, rect);
        }
        placed.push(PlacedOof {
            fragment: frag_id,
            box_id: candidate.box_id,
        });
    }
    placed
}

fn set_oof_local_ink(ctx: &mut LayoutCtx<'_>, frag_id: FragmentId, width: f32, height: f32) {
    let existing = ctx
        .fragments
        .get(frag_id)
        .map_or(PhysicalRect::default(), |f| f.ink_overflow(ctx.fragments));
    let x0 = existing.x.min(0.0);
    let y0 = existing.y.min(0.0);
    let x1 = (existing.x + existing.width).max(width);
    let y1 = (existing.y + existing.height).max(height);
    ctx.fragments.set_ink_overflow(
        frag_id,
        PhysicalRect {
            x: x0,
            y: y0,
            width: (x1 - x0).max(0.0),
            height: (y1 - y0).max(0.0),
        },
    );
}

pub(super) fn expand_cb_scroll_overflow(
    ctx: &mut LayoutCtx<'_>,
    cb_fragment: FragmentId,
    child_frag: FragmentId,
    rect: PhysicalRect,
) {
    let Some((child_scroll, child_clips, child_margin)) = ctx.fragments.get(child_frag).map(|f| {
        (
            f.scroll_overflow(ctx.fragments),
            f.clips_overflow(),
            f.margin(ctx.fragments),
        )
    }) else {
        return;
    };
    let Some(cb_scroll) = ctx
        .fragments
        .get(cb_fragment)
        .map(|f| f.scroll_overflow(ctx.fragments))
    else {
        return;
    };
    let child_w = if child_clips {
        rect.width
    } else {
        child_scroll.width.max(rect.width)
    };
    let child_h = if child_clips {
        rect.height
    } else {
        child_scroll.height.max(rect.height)
    };
    let (right, bottom) = if let Some(transform) = ctx.fragments.transform(child_frag) {
        let origin = ctx.fragments.transform_origin_pct(child_frag);
        let ox = rect.width * origin[0];
        let oy = rect.height * origin[1];
        let local = PhysicalRect {
            x: -ox,
            y: -oy,
            width: child_w + child_margin.right.max(0.0),
            height: child_h + child_margin.bottom.max(0.0),
        };
        let bbox = crate::query::transform_local_rect(transform, local);
        (
            (rect.x + ox + bbox.x + bbox.width).max(0.0),
            (rect.y + oy + bbox.y + bbox.height).max(0.0),
        )
    } else {
        (
            (rect.x + child_w + child_margin.right.max(0.0)).max(0.0),
            (rect.y + child_h + child_margin.bottom.max(0.0)).max(0.0),
        )
    };
    if right > cb_scroll.width || bottom > cb_scroll.height {
        ctx.fragments.set_scroll_overflow(
            cb_fragment,
            PhysicalSize {
                width: cb_scroll.width.max(right),
                height: cb_scroll.height.max(bottom),
            },
        );
    }
}

/// Offset a static position by the out-of-flow ancestor it was measured in. Boxes of one parent
/// share the answer, so `resolved` keeps it for every ancestor a candidate has climbed.
fn oof_ancestor_offset(
    ctx: &LayoutCtx<'_>,
    box_id: BoxId,
    cb_fragment: FragmentId,
    resolved: &mut FxHashMap<BoxId, (f32, f32)>,
) -> (f32, f32) {
    let mut climbed: SmallVec<[BoxId; 8]> = SmallVec::new();
    let mut offset = (0.0, 0.0);
    let mut current = ctx.boxes.get(box_id).and_then(|node| node.parent);
    while let Some(ancestor) = current {
        if let Some(&known) = resolved.get(&ancestor) {
            offset = known;
            break;
        }
        climbed.push(ancestor);
        let Some(node) = ctx.boxes.get(ancestor) else {
            break;
        };
        let style = ctx.boxes.style_by_id(node.style_id);
        let is_oof = matches!(style.position, PositionKind::Absolute | PositionKind::Fixed);
        if let Some(frag) = is_oof.then(|| box_fragment(ctx, ancestor)).flatten() {
            offset = fragment_origin_to(ctx, frag, cb_fragment);
            break;
        }
        current = node.parent;
    }
    resolved.extend(climbed.into_iter().map(|ancestor| (ancestor, offset)));
    offset
}

pub(crate) fn fragment_origin_to(
    ctx: &LayoutCtx<'_>,
    mut fragment: FragmentId,
    stop: FragmentId,
) -> (f32, f32) {
    let mut x = 0.0f32;
    let mut y = 0.0f32;
    while fragment != stop {
        let Some(node) = ctx.fragments.get(fragment) else {
            break;
        };
        x += node.border_rect.x;
        y += node.border_rect.y;
        let Some(parent) = node.parent else {
            break;
        };
        fragment = parent;
    }
    (x, y)
}

/// Refresh a sticky constraint after its containing block fragment is attached.
pub fn refresh_sticky_constraint(
    ctx: &mut LayoutCtx<'_>,
    frag_id: FragmentId,
    cb_fragment: FragmentId,
) {
    let Some(fragment) = ctx.fragments.get(frag_id) else {
        return;
    };
    let Some(style) = ctx.boxes.style(fragment.box_id).cloned() else {
        return;
    };
    let cb_rect = ctx
        .fragments
        .get(cb_fragment)
        .map_or(PhysicalRect::default(), |cb| {
            let border = cb.border(ctx.fragments);
            let padding = cb.padding_rect(ctx.fragments);
            PhysicalRect {
                x: border.left,
                y: border.top,
                width: padding.width,
                height: padding.height,
            }
        });
    record_sticky_constraint_in(ctx, frag_id, &style, cb_rect, Some(cb_fragment), None);
}

/// Record resolved sticky insets on a fragment and return the stored constraint index.
pub fn record_sticky_constraint(
    ctx: &mut LayoutCtx<'_>,
    frag_id: FragmentId,
    style: &BoxStyle,
    cb_rect: PhysicalRect,
    scroll_container: Option<FragmentId>,
) {
    record_sticky_constraint_in(ctx, frag_id, style, cb_rect, None, scroll_container);
}

/// Record sticky insets together with the fragment that owns the containing block.
pub fn record_sticky_constraint_in(
    ctx: &mut LayoutCtx<'_>,
    frag_id: FragmentId,
    style: &BoxStyle,
    cb_rect: PhysicalRect,
    cb_fragment: Option<FragmentId>,
    scroll_container: Option<FragmentId>,
) {
    let Some(fragment) = ctx.fragments.get(frag_id) else {
        return;
    };
    let box_id = fragment.box_id;
    let size = (fragment.border_rect.width, fragment.border_rect.height);
    style.resolve_deferred_transform(size.0, size.1);
    ctx.fragments
        .set_transform(frag_id, style.transform(), style.transform_origin_pct());
    ctx.fragments.set_perspective_transform(
        frag_id,
        style.transform_perspective(),
        style.transform_origin_pct(),
    );
    let constraint = sticky_constraint(ctx, frag_id, style, cb_rect, cb_fragment, scroll_container);
    preserve_sticky_inline_payload(ctx, frag_id, box_id);
    let idx = ctx.fragments.push_sticky(constraint);
    if let Some(fragment) = ctx.fragments.get_mut(frag_id) {
        fragment.set_payload(FragmentPayload::Sticky(idx));
        fragment.set_positioned(true);
    }
}

/// Resolve the insets of a sticky box against its scrollports. It reads the fragments around the
/// box as they are at this point of the layout, which may not have their sizes yet.
pub(crate) fn sticky_constraint(
    ctx: &LayoutCtx<'_>,
    frag_id: FragmentId,
    style: &BoxStyle,
    cb_rect: PhysicalRect,
    cb_fragment: Option<FragmentId>,
    scroll_container: Option<FragmentId>,
) -> StickyConstraint {
    let fragment = ctx.fragments.get(frag_id);
    let box_id = fragment.map(|fragment| fragment.box_id);
    let size = fragment.map_or((0.0, 0.0), |fragment| {
        (fragment.border_rect.width, fragment.border_rect.height)
    });
    let port = |horizontal| ancestor_scroll_container_box(ctx, box_id?, horizontal);
    let kind = box_id
        .and_then(|id| ctx.boxes.get(id))
        .map(|node| node.kind);
    let table_part = kind.is_some_and(super::replay::is_table_part);
    let fallback_scroll = scroll_container.filter(|&sc| Some(sc) != ctx.fragments.root());
    let vertical_box = port(false);
    let vertical = vertical_box
        .and_then(|(_, frag)| frag)
        .or_else(|| vertical_box.is_none().then_some(fallback_scroll).flatten());
    let horizontal_box = if table_part {
        vertical_box
    } else {
        port(true).or(vertical_box)
    };
    let horizontal = if table_part {
        vertical
    } else {
        horizontal_box.and_then(|(_, frag)| frag).or(vertical)
    };
    let cb_box = cb_fragment
        .and_then(|id| ctx.fragments.get(id))
        .map(|fragment| fragment.box_id);
    let cb_style = cb_box.and_then(|id| ctx.boxes.style(id));
    let cb_mode = cb_style.map_or(style.writing_mode, |s| s.writing_mode);
    let cb_dir = cb_style.map_or(style.direction, |s| s.direction);
    let port_h = scrollport_axis_size(ctx, vertical_box, vertical, false, cb_rect);
    let port_w = scrollport_axis_size(ctx, horizontal_box, horizontal, true, cb_rect);
    let [top, right, bottom, left] = style.inset();
    let mut top = resolve_length(top, port_h);
    let mut bottom = resolve_length(bottom, port_h);
    let mut right = resolve_length(right, port_w);
    let mut left = resolve_length(left, port_w);
    if vertical_box.is_some() || vertical.is_some() {
        adjust_overconstrained_axis(
            &mut top,
            &mut bottom,
            port_h,
            size.1,
            cb_mode,
            cb_dir,
            false,
        );
    }
    if horizontal_box.is_some() || horizontal.is_some() {
        adjust_overconstrained_axis(&mut left, &mut right, port_w, size.0, cb_mode, cb_dir, true);
    }
    StickyConstraint {
        top,
        right,
        bottom,
        left,
        containing_block: cb_rect,
        containing_block_fragment: if table_part { cb_fragment } else { horizontal },
        scroll_container_fragment: vertical,
    }
}

/// The box that `sticky` sticks to on an axis, if it is not the viewport. Which box that is does
/// not depend on how far the layout has got.
pub(super) fn scroll_container_box(
    ctx: &LayoutCtx<'_>,
    sticky: BoxId,
    horizontal: bool,
) -> Option<BoxId> {
    ancestor_scroll_container_box(ctx, sticky, horizontal).map(|(container, _)| container)
}

fn preserve_sticky_inline_payload(ctx: &mut LayoutCtx<'_>, frag_id: FragmentId, box_id: BoxId) {
    let Some((payload, rect, padding, border, hidden, pe_none)) =
        ctx.fragments.get(frag_id).map(|f| {
            (
                f.payload(),
                f.border_rect,
                f.padding(ctx.fragments),
                f.border(ctx.fragments),
                f.visibility_hidden(),
                f.pointer_events_none(),
            )
        })
    else {
        return;
    };
    let text_rect = PhysicalRect {
        x: 0.0,
        y: 0.0,
        width: rect.width,
        height: rect.height,
    };
    if matches!(
        payload,
        FragmentPayload::LineRange { .. } | FragmentPayload::EvictedInline { .. }
    ) {
        let init = FragmentInit::new(box_id, None, text_rect).payload(payload);
        let text_frag = ctx.fragments.alloc_fragment(init);
        ctx.fragments.set_padding(text_frag, padding);
        ctx.fragments.set_border(text_frag, border);
        ctx.fragments.set_visibility_hidden(text_frag, hidden);
        ctx.fragments.set_pointer_events_none(text_frag, pe_none);
        ctx.fragments.set_ink_overflow(text_frag, text_rect);
        retarget_inline_nodes(ctx.fragments, frag_id, text_frag);
        ctx.fragments.append_child(frag_id, text_frag);
        return;
    }
    sync_preserved_inline_child(ctx.fragments, frag_id, box_id, text_rect, padding, border);
}

fn retarget_inline_nodes(
    fragments: &mut crate::fragment::FragmentTree,
    old_frag: FragmentId,
    new_frag: FragmentId,
) {
    let nodes: Vec<wave_dom::NodeId> = fragments
        .get(old_frag)
        .map(|frag| {
            let mut out = Vec::new();
            for line in fragments.lines_for(frag) {
                for item in fragments.line_items(line) {
                    collect_line_item_node(item, &mut out);
                }
            }
            out
        })
        .unwrap_or_default();
    for node in nodes {
        if fragments.inline_fragment_for_node(node) == Some(old_frag) {
            fragments.register_inline_node(node, new_frag);
        }
    }
}

fn collect_line_item_node(item: &crate::fragment::LineItem, out: &mut Vec<wave_dom::NodeId>) {
    match item {
        crate::fragment::LineItem::TextRun {
            node_id: Some(node),
            ..
        }
        | crate::fragment::LineItem::InlineBoxDecoration {
            node_id: Some(node),
            ..
        } => out.push(*node),
        _ => {}
    }
}

fn sync_preserved_inline_child(
    fragments: &mut crate::fragment::FragmentTree,
    frag_id: FragmentId,
    box_id: BoxId,
    text_rect: PhysicalRect,
    padding: PhysicalEdges,
    border: PhysicalEdges,
) {
    let existing = fragments.children(frag_id).find(|&child_id| {
        fragments.get(child_id).is_some_and(|child| {
            child.box_id == box_id
                && child.node_id.is_none()
                && matches!(
                    child.payload(),
                    FragmentPayload::LineRange { .. } | FragmentPayload::EvictedInline { .. }
                )
        })
    });
    let Some(text_frag) = existing else {
        return;
    };
    if let Some(child) = fragments.get_mut(text_frag) {
        child.border_rect = text_rect;
    }
    fragments.set_padding(text_frag, padding);
    fragments.set_border(text_frag, border);
    fragments.set_ink_overflow(text_frag, text_rect);
}

fn box_fragment(ctx: &LayoutCtx<'_>, box_id: BoxId) -> Option<FragmentId> {
    let node = ctx.boxes.get(box_id)?;
    let node_id = node.node_id?;
    ctx.fragments.fragments_for_node(node_id).first().copied()
}

fn ancestor_scroll_container_box(
    ctx: &LayoutCtx<'_>,
    box_id: BoxId,
    horizontal: bool,
) -> Option<(BoxId, Option<FragmentId>)> {
    let mut current = ctx.boxes.get(box_id).and_then(|node| node.parent);
    while let Some(ancestor) = current {
        let Some(node) = ctx.boxes.get(ancestor) else {
            break;
        };
        let style = ctx.boxes.style_by_id(node.style_id);
        let body_scrolls =
            style.overflow_x != OverflowMode::Visible || style.overflow_y != OverflowMode::Visible;
        if body_scrolls && body_overflow_propagates(ctx, node) {
            return node
                .parent
                .map(|parent| (parent, box_fragment(ctx, parent)));
        }
        let overflow = if horizontal {
            style.overflow_x
        } else {
            style.overflow_y
        };
        if matches!(
            overflow,
            OverflowMode::Hidden | OverflowMode::Scroll | OverflowMode::Auto
        ) {
            return Some((ancestor, box_fragment(ctx, ancestor)));
        }
        current = containing_block_parent(ctx, node.parent, style);
    }
    None
}

fn body_overflow_propagates(ctx: &LayoutCtx<'_>, node: &crate::box_tree::BoxNode) -> bool {
    let (Some(node_id), Some(doc), Some(parent)) = (node.node_id, ctx.doc, node.parent) else {
        return false;
    };
    if !doc
        .element(node_id)
        .is_some_and(|el| &*el.local_name == "body")
    {
        return false;
    }
    let Some(parent_node) = ctx.boxes.get(parent) else {
        return false;
    };
    let parent_is_root = Some(parent) == ctx.boxes.root()
        || parent_node
            .node_id
            .and_then(|id| doc.element(id))
            .is_some_and(|el| &*el.local_name == "html");
    if !parent_is_root {
        return false;
    }
    let parent_style = ctx.boxes.style_by_id(parent_node.style_id);
    parent_style.overflow_x == OverflowMode::Visible
        && parent_style.overflow_y == OverflowMode::Visible
}

fn containing_block_parent(
    ctx: &LayoutCtx<'_>,
    parent: Option<BoxId>,
    style: &BoxStyle,
) -> Option<BoxId> {
    match style.position {
        PositionKind::Fixed => nearest_cb_ancestor(ctx, parent, BoxStyle::is_fixed_cb),
        PositionKind::Absolute => nearest_cb_ancestor(ctx, parent, BoxStyle::is_abs_cb),
        _ => parent,
    }
}

fn nearest_cb_ancestor(
    ctx: &LayoutCtx<'_>,
    mut current: Option<BoxId>,
    establishes: impl Fn(&BoxStyle) -> bool,
) -> Option<BoxId> {
    while let Some(id) = current {
        let node = ctx.boxes.get(id)?;
        if establishes(ctx.boxes.style_by_id(node.style_id)) {
            return Some(id);
        }
        current = node.parent;
    }
    None
}

fn viewport_axis_size(ctx: &LayoutCtx<'_>, horizontal: bool) -> Option<f32> {
    let viewport = ctx.doc?.viewport();
    Some(if horizontal {
        viewport.width
    } else {
        viewport.height
    })
}

fn scrollport_axis_size(
    ctx: &LayoutCtx<'_>,
    container_box: Option<(BoxId, Option<FragmentId>)>,
    container: Option<FragmentId>,
    horizontal: bool,
    cb_rect: PhysicalRect,
) -> Option<f32> {
    let fallback = if horizontal {
        cb_rect.width.max(0.0)
    } else {
        cb_rect.height.max(0.0)
    };
    if let Some((ancestor_box, _)) = container_box {
        if ctx.boxes.root() == Some(ancestor_box) {
            return viewport_axis_size(ctx, horizontal).or(Some(fallback));
        }
    }
    let Some(scroll) = container else {
        if let Some((ancestor_box, _)) = container_box {
            return styled_content_axis(ctx, ancestor_box, horizontal).or(Some(fallback));
        }
        return viewport_axis_size(ctx, horizontal).or(Some(fallback));
    };
    let is_root = Some(scroll) == ctx.fragments.root()
        || ctx
            .fragments
            .get(scroll)
            .is_some_and(|fragment| ctx.boxes.root() == Some(fragment.box_id));
    if is_root {
        return viewport_axis_size(ctx, horizontal).or(Some(fallback));
    }
    let Some(fragment) = ctx.fragments.get(scroll) else {
        return Some(fallback);
    };
    if !fragment.clips_overflow() {
        return Some(fallback);
    }
    let border = fragment.border(ctx.fragments);
    let padding = fragment.padding(ctx.fragments);
    let content_box = if horizontal {
        fragment.border_rect.width - border.left - border.right - padding.left - padding.right
    } else {
        fragment.border_rect.height - border.top - border.bottom - padding.top - padding.bottom
    };
    if content_box > 0.0 {
        return Some(content_box);
    }
    styled_content_axis(ctx, fragment.box_id, horizontal).or(Some(fallback))
}

fn styled_content_axis(ctx: &LayoutCtx<'_>, box_id: BoxId, horizontal: bool) -> Option<f32> {
    let style = ctx.boxes.style(box_id)?;
    let padding = resolved_padding(style, None);
    let border = resolved_border(style);
    let (value, padding_extra, border_extra) = if horizontal {
        (
            absolute_length(style.width),
            padding.left + padding.right,
            border.left + border.right,
        )
    } else {
        (
            absolute_length(style.height),
            padding.top + padding.bottom,
            border.top + border.bottom,
        )
    };
    let value = value?;
    let border_box = to_border_box(
        value.max(0.0),
        padding_extra + border_extra,
        style.box_sizing,
    );
    Some((border_box - padding_extra - border_extra).max(0.0))
}

pub(crate) fn adjust_overconstrained_axis(
    start: &mut Option<f32>,
    end: &mut Option<f32>,
    port: Option<f32>,
    size: f32,
    mode: WritingMode,
    dir: Direction,
    horizontal: bool,
) {
    let (Some(start_value), Some(end_value), Some(port)) = (*start, *end, port) else {
        return;
    };
    if size <= 0.0 || port <= 0.0 || port - start_value - end_value >= size {
        return;
    }
    if axis_start_is_physical_end(mode, dir, horizontal) {
        let reduced = port - end_value - size;
        *start = Some(reduced.min(start_value));
    } else {
        let reduced = port - start_value - size;
        *end = Some(reduced.min(end_value));
    }
}

pub(crate) fn axis_start_is_physical_end(
    mode: WritingMode,
    dir: Direction,
    horizontal: bool,
) -> bool {
    if horizontal {
        match mode {
            WritingMode::HorizontalTb => dir == Direction::Rtl,
            WritingMode::VerticalRl | WritingMode::SidewaysRl => true,
            WritingMode::VerticalLr | WritingMode::SidewaysLr => false,
        }
    } else {
        match mode {
            WritingMode::HorizontalTb => false,
            _ => dir == Direction::Rtl,
        }
    }
}

pub(crate) fn absolute_length(value: LengthPctAuto) -> Option<f32> {
    match value {
        LengthPctAuto::Calc { px, pct } if pct == 0.0 => Some(px),
        _ => value.resolve(None),
    }
}

pub(crate) fn resolve_length(value: LengthPctAuto, basis: Option<f32>) -> Option<f32> {
    let resolved = value.resolve(basis)?;
    resolved.is_finite().then_some(resolved)
}

pub(crate) fn resolve_size(
    value: LengthPctAuto,
    basis: Option<f32>,
    extra: f32,
    sizing: BoxSizing,
) -> Option<f32> {
    resolve_length(value, basis).map(|v| to_content_box(v.max(0.0), extra, sizing))
}

pub(crate) fn to_content_box(value: f32, extra: f32, sizing: BoxSizing) -> f32 {
    match sizing {
        BoxSizing::BorderBox => (value - extra).max(0.0),
        BoxSizing::ContentBox => value,
    }
}

pub(crate) fn to_border_box(value: f32, extra: f32, sizing: BoxSizing) -> f32 {
    match sizing {
        BoxSizing::BorderBox => value,
        BoxSizing::ContentBox => value + extra,
    }
}

pub(crate) fn edges(top: f32, right: f32, bottom: f32, left: f32) -> PhysicalEdges {
    PhysicalEdges {
        top,
        right,
        bottom,
        left,
    }
}

pub(crate) fn resolved_padding(style: &BoxStyle, basis: Option<f32>) -> PhysicalEdges {
    let [t, r, b, l] = style.padding().map(|v| v.resolve_or_zero(basis));
    edges(t, r, b, l)
}

pub(crate) fn resolved_border(style: &BoxStyle) -> PhysicalEdges {
    let [t, r, b, l] = style.border;
    edges(t, r, b, l)
}

pub(crate) fn padding_border_extents(style: &BoxStyle, basis: Option<f32>) -> (f32, f32) {
    let p = resolved_padding(style, basis);
    let b = resolved_border(style);
    (
        p.left + p.right + b.left + b.right,
        p.top + p.bottom + b.top + b.bottom,
    )
}

pub(crate) fn effective_ratio(style: &BoxStyle, meta: &BoxMetadata) -> Option<f32> {
    if meta.is_form_control && style.aspect_ratio().is_none() {
        return None;
    }
    let natural = meta.aspect_ratio.filter(|r| r.is_finite() && *r > 0.0);
    let specified = style.aspect_ratio().filter(|r| r.is_finite() && *r > 0.0);
    if style.aspect_ratio_auto() {
        let zero_axis = meta.natural_width.is_some_and(|v| v <= 0.0)
            || meta.natural_height.is_some_and(|v| v <= 0.0);
        let ratio_only = meta.natural_width.is_none()
            && meta.natural_height.is_none()
            && meta.aspect_ratio.is_some();
        if meta.has_natural_size || zero_axis || ratio_only {
            natural.or(specified)
        } else {
            specified
        }
    } else {
        specified.or(natural)
    }
}

pub(crate) fn ratio_content_w_from_h(
    ratio: f32,
    content_h: f32,
    extra_w: f32,
    extra_h: f32,
    border_box: bool,
) -> f32 {
    if border_box {
        ((content_h + extra_h) * ratio - extra_w).max(0.0)
    } else {
        content_h * ratio
    }
}

pub(crate) fn ratio_content_h_from_w(
    ratio: f32,
    content_w: f32,
    extra_w: f32,
    extra_h: f32,
    border_box: bool,
) -> f32 {
    if border_box {
        ((content_w + extra_w) / ratio - extra_h).max(0.0)
    } else {
        content_w / ratio
    }
}

#[allow(clippy::too_many_arguments)]
fn shrink_replaced_inline(
    style: &BoxStyle,
    space: &ConstraintSpace,
    meta: &BoxMetadata,
    spec_w: Option<f32>,
    spec_h: Option<f32>,
    ratio: Option<f32>,
    extra_w: f32,
    extra_h: f32,
    border_box: bool,
    min_w: Option<f32>,
    (w, h): (f32, f32),
) -> (f32, f32) {
    if space.writing_mode.is_vertical() {
        return (w, h);
    }
    let margin = style
        .margin
        .map(|v| v.resolve(space.pct_inline).unwrap_or(0.0));
    let available = (space.available.inline - margin[1] - margin[3]).max(0.0);
    let content_avail = (available - extra_w).max(0.0);
    if spec_w.is_none() && spec_h.is_none() && fills_available(style, meta) {
        if let Some(r) = ratio {
            let width = content_avail.max(min_w.unwrap_or(0.0));
            let height = ratio_content_h_from_w(r, width, extra_w, extra_h, border_box);
            return (width, height);
        }
    }
    (w, h)
}

fn natural_replaced_size(
    width: Option<f32>,
    height: Option<f32>,
    ratio: Option<f32>,
) -> PhysicalSize {
    let w = width.filter(|v| v.is_finite() && *v >= 0.0);
    let h = height.filter(|v| v.is_finite() && *v >= 0.0);
    let (w, h) = match (w, h) {
        (Some(w), Some(h)) if w > 0.0 => match ratio {
            Some(r) => (w, w / r),
            None => (w, h),
        },
        (Some(w), Some(h)) => (w, h),
        (Some(w), None) => (w, ratio.map_or(DEFAULT_REPLACED_HEIGHT, |r| w / r)),
        (None, Some(h)) => (ratio.map_or(DEFAULT_REPLACED_WIDTH, |r| h * r), h),
        (None, None) => match ratio {
            Some(r) if r >= 2.0 => (DEFAULT_REPLACED_WIDTH, DEFAULT_REPLACED_WIDTH / r),
            Some(r) => (DEFAULT_REPLACED_HEIGHT * r, DEFAULT_REPLACED_HEIGHT),
            None => (DEFAULT_REPLACED_WIDTH, DEFAULT_REPLACED_HEIGHT),
        },
    };
    PhysicalSize {
        width: w,
        height: h,
    }
}

/// Fit an automatic size into its limits and keep its ratio where the limits allow it. When both
/// axes break a limit in the same direction, the axis that needs the larger change decides.
fn apply_replaced_constraints(
    (w, h): (f32, f32),
    (min_w, max_w): (Option<f32>, Option<f32>),
    (min_h, max_h): (Option<f32>, Option<f32>),
    width_for: impl Fn(f32) -> Option<f32>,
    height_for: impl Fn(f32) -> Option<f32>,
) -> (f32, f32) {
    const SLACK: f32 = 1.0e-3;
    let min_w = min_w.unwrap_or(0.0);
    let min_h = min_h.unwrap_or(0.0);
    let max_w = max_w.unwrap_or(f32::INFINITY).max(min_w);
    let max_h = max_h.unwrap_or(f32::INFINITY).max(min_h);
    let clamped = (w.max(min_w).min(max_w), h.max(min_h).min(max_h));
    let from_width = |w: f32| (w, height_for(w).unwrap_or(h).max(min_h).min(max_h));
    let from_height = |h: f32| (width_for(h).unwrap_or(w).max(min_w).min(max_w), h);
    let fits = |w: f32, max: bool| {
        height_for(w).is_some_and(|h| {
            if max {
                h <= max_h + SLACK
            } else {
                h >= min_h - SLACK
            }
        })
    };
    match (w > max_w, w < min_w, h > max_h, h < min_h) {
        (true, _, true, _) if fits(max_w, true) => from_width(max_w),
        (true, _, true, _) => from_height(max_h),
        (_, true, _, true) if fits(min_w, false) => from_width(min_w),
        (_, true, _, true) => from_height(min_h),
        (true, _, false, false) => from_width(max_w),
        (_, true, false, false) => from_width(min_w),
        (false, false, true, _) => from_height(max_h),
        (false, false, _, true) => from_height(min_h),
        _ => clamped,
    }
}

/// The style of a positioned box with lengths for the limits that name the size of its content,
/// which is laid out in the room between its insets.
#[inline(never)]
fn positioned_limits(
    ctx: &mut LayoutCtx<'_>,
    box_id: BoxId,
    style: &BoxStyle,
    (cb_w, cb_h): (f32, f32),
) -> Box<BoxStyle> {
    let mode = style.writing_mode;
    let mut space = ConstraintSpace::for_viewport(cb_w, cb_h, mode, style.direction, false);
    let [top, right, bottom, left] = style.inset();
    let (start, end) = if mode.is_vertical() {
        (top, bottom)
    } else {
        (left, right)
    };
    let cb_inline = space.available.inline;
    let insets = [start, end].map(|inset| resolve_length(inset, Some(cb_inline)));
    let room = room_between(cb_inline, insets);
    space.available.inline = room;
    space.fixed_inline = Some(room);
    let mut own = ctx.with_inline_limits(box_id, style, &space);
    space.pct_inline = Some(room);
    ctx.set_block_limits(box_id, &mut own, &space);
    own
}

pub(super) fn shrink_inline_size(
    ctx: &mut LayoutCtx<'_>,
    box_id: BoxId,
    cb_w: f32,
    cb_h: f32,
    style: &BoxStyle,
    available: f32,
) -> f32 {
    let mode = style.writing_mode;
    let mut measure_space = ConstraintSpace::for_viewport(cb_w, cb_h, mode, style.direction, false);
    let (inline_cb, preferred) = if mode.is_vertical() {
        (cb_h, style.height)
    } else {
        (cb_w, style.width)
    };
    measure_space.pct_inline = Some(inline_cb);
    measure_space.fixed_inline = Some(inline_cb);
    let intrinsic = if preferred.is_auto_basis_calc() {
        ctx.measure_for_width(box_id, &measure_space, preferred)
    } else {
        ctx.measure_intrinsic(box_id, &measure_space)
    };
    let size = match preferred {
        LengthPctAuto::MinContent => intrinsic.min_content,
        LengthPctAuto::MaxContent => intrinsic.max_content,
        _ => intrinsic.max_content.min(available),
    };
    let size = size.max(intrinsic.min_content).max(0.0);
    let padding = style
        .padding()
        .map(|v| v.resolve_or_zero(Some(inline_cb)).max(0.0));
    let border = style.border.map(|v| v.max(0.0));
    let extra = if mode.is_vertical() {
        padding[0] + padding[2] + border[0] + border[2]
    } else {
        padding[1] + padding[3] + border[1] + border[3]
    };
    preferred.calc_size_auto(size, extra, style.box_sizing, Some(inline_cb))
}

/// Fit an automatic inline size into its limits.
pub(crate) fn shrink_to_fit(min: f32, max: f32, preferred: LengthPctAuto, available: f32) -> f32 {
    let size = match preferred {
        LengthPctAuto::MinContent => min,
        LengthPctAuto::MaxContent => max,
        _ => max.min(available),
    };
    size.max(min).max(0.0)
}

pub(crate) fn child_constraint_space(
    cb: PhysicalRect,
    style: &BoxStyle,
    content_w: Option<f32>,
    content_h: Option<f32>,
    height_definite: bool,
) -> ConstraintSpace {
    let mode = style.writing_mode;
    let content_w_avail = content_w.unwrap_or(cb.width).max(0.0);
    let content_h_avail = content_h.unwrap_or(cb.height).max(0.0);
    let (inline, block) = if mode.is_vertical() {
        (content_h_avail, content_w_avail)
    } else {
        (content_w.unwrap_or(0.0).max(0.0), content_h_avail)
    };
    let block_definite = if mode.is_vertical() {
        content_w.is_some()
    } else {
        height_definite
    };
    let mut space =
        ConstraintSpace::for_viewport(cb.width, cb.height, mode, style.direction, false);
    space.available = crate::geometry::LogicalSize { inline, block };
    // Percentages in the padding of the box count from its containing block.
    let cb_inline = if mode.is_vertical() {
        cb.height
    } else {
        cb.width
    };
    space.pct_inline = Some(cb_inline.max(0.0));
    space.pct_block = block_definite.then_some(block);
    space.fixed_inline = Some(inline);
    space.fixed_block = block_definite.then_some(block);
    space.used_inline = if mode.is_vertical() {
        height_definite.then_some(inline)
    } else {
        Some(inline)
    };
    space.used_block = block_definite.then_some(block);
    space.is_new_bfc = true;
    space
}

/// The room that insets leave on an axis. One that is `auto` takes nothing.
pub(crate) fn room_between(cb: f32, insets: [Option<f32>; 2]) -> f32 {
    (cb - insets[0].unwrap_or(0.0) - insets[1].unwrap_or(0.0)).max(0.0)
}

/// The border box of a replaced element with the used sizes `size`, in a containing block `cb` of
/// which its insets leave `room`.
#[inline(never)]
pub(crate) fn replaced_size_in(
    style: &BoxStyle,
    meta: &BoxMetadata,
    cb: (f32, f32),
    room: PhysicalSize,
    size: (LengthPctAuto, LengthPctAuto),
) -> PhysicalSize {
    let mode = style.writing_mode;
    let mut space = ConstraintSpace::for_viewport(cb.0, cb.1, mode, style.direction, false);
    space.available = room.to_logical(mode);
    let mut own = style.clone();
    (own.width, own.height) = size;
    resolve_replaced_size(&own, meta, &space)
}

pub(crate) fn stretch_content(
    cb: f32,
    insets: [Option<f32>; 2],
    margin_start: Option<f32>,
    margin_end: Option<f32>,
    extra: f32,
) -> Option<f32> {
    let (Some(start), Some(end)) = (insets[0], insets[1]) else {
        return None;
    };
    Some(
        (cb - start - end - margin_start.unwrap_or(0.0) - margin_end.unwrap_or(0.0) - extra)
            .max(0.0),
    )
}

pub(crate) fn solve_axis(input: &AxisInput, final_size: f32) -> (f32, f32, f32) {
    let size = final_size.max(0.0);
    let [start, end] = input.insets;
    let [ms, me] = input.margins;
    let both = start.is_some() && end.is_some();
    let (margin_start, margin_end) = if !both || input.size.is_none() {
        (ms.unwrap_or(0.0), me.unwrap_or(0.0))
    } else {
        let free = input.cb - start.unwrap_or(0.0) - end.unwrap_or(0.0) - size;
        match (ms, me) {
            (Some(a), Some(b)) => (a, b),
            (None, None) if free < 0.0 && !input.block && input.reversed => (free, 0.0),
            (None, None) if free < 0.0 && !input.block => (0.0, free),
            (None, None) => (free / 2.0, free / 2.0),
            (None, Some(b)) => (free - b, b),
            (Some(a), None) => (a, free - a),
        }
    };
    let over = both && input.size.is_some() && ms.is_some() && me.is_some();
    let position = match (start, end) {
        (Some(_), Some(e)) if over && input.reversed => input.cb - e - margin_end - size,
        (Some(s), _) => s + margin_start,
        (None, Some(e)) => input.cb - e - margin_end - size,
        (None, None) if input.static_end => input.static_offset - margin_end - size,
        (None, None) => input.static_offset + margin_start,
    };
    (margin_start, margin_end, position)
}

fn local_padding_rect(ctx: &LayoutCtx<'_>, fragment: FragmentId) -> Option<PhysicalRect> {
    let f = ctx.fragments.get(fragment)?;
    let border = f.border(ctx.fragments);
    let padding = f.padding_rect(ctx.fragments);
    let inset = super::fieldset::padding_box_inset(ctx, fragment);
    Some(PhysicalRect {
        x: border.left,
        y: border.top + inset,
        width: padding.width,
        height: padding.height - inset,
    })
}

pub(super) fn containing_block_for(
    ctx: &LayoutCtx<'_>,
    candidate: OofCandidate,
    cb_box: BoxId,
    cb_fragment: FragmentId,
    cb_padding_rect: PhysicalRect,
    viewport: PhysicalSize,
) -> PhysicalRect {
    if !candidate.is_fixed {
        if candidate.inline_cb_owner == Some(cb_box) {
            if let Some(rect) = candidate.inline_cb_rect {
                return rect;
            }
        }
        let is_root = ctx.boxes.root() == Some(cb_box);
        if !is_root || ctx.boxes.style(cb_box).is_some_and(|s| s.is_abs_cb()) {
            return cb_padding_rect;
        }
        return initial_containing_block(ctx, cb_fragment, viewport);
    }
    let mut current = ctx.boxes.get(candidate.box_id).and_then(|b| b.parent);
    while let Some(ancestor) = current {
        let Some(node) = ctx.boxes.get(ancestor) else {
            break;
        };
        let style = ctx.boxes.style_by_id(node.style_id);
        if style.is_fixed_cb() {
            let rect = ctx
                .fragments
                .get(cb_fragment)
                .filter(|f| f.box_id == ancestor)
                .and_then(|_| local_padding_rect(ctx, cb_fragment));
            return rect.unwrap_or(cb_padding_rect);
        }
        current = node.parent;
    }
    initial_containing_block(ctx, cb_fragment, viewport)
}

/// The viewport-sized initial containing block, relative to the root element's border box.
fn initial_containing_block(
    ctx: &LayoutCtx<'_>,
    root_fragment: FragmentId,
    viewport: PhysicalSize,
) -> PhysicalRect {
    let (x, y) = ctx
        .fragments
        .get(root_fragment)
        .map_or((0.0, 0.0), |f| (f.border_rect.x, f.border_rect.y));
    PhysicalRect {
        x: -x,
        y: -y,
        width: viewport.width,
        height: viewport.height,
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod round2_tests {
    use super::*;
    use crate::context::OofStaticPosition;
    use crate::box_tree::{BoxKind, BoxNode, BoxTree};
    use crate::fragment::{FragmentTree, LayoutCache};
    use crate::style_extract::LengthPct;
    use wave_text::TextContext;

    const VIEWPORT: PhysicalSize = PhysicalSize {
        width: 800.0,
        height: 600.0,
    };

    macro_rules! style { ($($field:ident: $value:expr),* $(,)?) => { BoxStyle { $($field: $value,)* ..BoxStyle::default() } }; }
    fn px(v: f32) -> LengthPctAuto {
        LengthPctAuto::Px(v)
    }
    fn close(actual: f32, expected: f32) {
        assert!(
            (actual - expected).abs() < 1e-3,
            "expected {expected}, got {actual}"
        );
    }
    fn alloc(tree: &mut BoxTree, kind: BoxKind, style: BoxStyle, meta: BoxMetadata) -> BoxId {
        let sid = tree.push_style(style);
        let mid = tree.push_meta(meta);
        let mut node = BoxNode::new(kind, None, sid);
        node.extra_idx = mid;
        tree.alloc_box(node)
    }
    fn viewport_space() -> ConstraintSpace {
        ConstraintSpace::for_viewport(
            800.0,
            600.0,
            WritingMode::HorizontalTb,
            Direction::Ltr,
            false,
        )
    }
    fn run_oof(style: BoxStyle, static_pos: OofStaticPosition, is_fixed: bool) -> PhysicalRect {
        run_oof_with_cb(BoxStyle::default(), style, static_pos, is_fixed)
    }
    fn run_oof_in_cb(
        cb_style: BoxStyle,
        mut style: BoxStyle,
        cb_rect: PhysicalRect,
    ) -> PhysicalRect {
        style.position = PositionKind::Absolute;
        let mut boxes = BoxTree::new();
        let cb_box = alloc(&mut boxes, BoxKind::Block, cb_style, BoxMetadata::default());
        let child = alloc(&mut boxes, BoxKind::Block, style, BoxMetadata::default());
        let mut text = TextContext::new();
        let mut fragments = FragmentTree::new();
        let mut cache = LayoutCache::new();
        let mut ctx = LayoutCtx::new(None, &boxes, &mut text, &mut fragments, &mut cache);
        let cb_frag = ctx.layout_child(cb_box, &viewport_space(), &mut ExclusionSpace::new());
        let candidate = OofCandidate::new(child, OofStaticPosition::default(), false);
        layout_oof_candidates(&mut ctx, cb_frag, cb_rect, VIEWPORT, vec![candidate]);
        let child_frag = ctx
            .fragments
            .children(cb_frag)
            .next()
            .expect("oof fragment");
        ctx.fragments.get(child_frag).expect("fragment").border_rect
    }

    fn run_oof_with_block_child(mut style: BoxStyle, child_height: f32) -> PhysicalRect {
        style.position = PositionKind::Absolute;
        let mut boxes = BoxTree::new();
        let cb_box = alloc(
            &mut boxes,
            BoxKind::Block,
            BoxStyle::default(),
            BoxMetadata::default(),
        );
        let child = alloc(&mut boxes, BoxKind::Block, style, BoxMetadata::default());
        let grandchild = alloc(
            &mut boxes,
            BoxKind::Block,
            style! { height: px(child_height) },
            BoxMetadata::default(),
        );
        boxes.append_child(child, grandchild);
        let mut text = TextContext::new();
        let mut fragments = FragmentTree::new();
        let mut cache = LayoutCache::new();
        let mut ctx = LayoutCtx::new(None, &boxes, &mut text, &mut fragments, &mut cache);
        let cb_frag = ctx.layout_child(cb_box, &viewport_space(), &mut ExclusionSpace::new());
        let candidate = OofCandidate::new(child, OofStaticPosition::default(), false);
        let cb_rect = PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: 200.0,
            height: 100.0,
        };
        layout_oof_candidates(&mut ctx, cb_frag, cb_rect, VIEWPORT, vec![candidate]);
        let child_frag = ctx
            .fragments
            .children(cb_frag)
            .next()
            .expect("oof fragment");
        ctx.fragments.get(child_frag).expect("fragment").border_rect
    }

    fn run_oof_with_cb(
        cb_style: BoxStyle,
        mut style: BoxStyle,
        static_pos: OofStaticPosition,
        is_fixed: bool,
    ) -> PhysicalRect {
        style.position = if is_fixed {
            PositionKind::Fixed
        } else {
            PositionKind::Absolute
        };
        let mut boxes = BoxTree::new();
        let cb_box = alloc(&mut boxes, BoxKind::Block, cb_style, BoxMetadata::default());
        let child = alloc(&mut boxes, BoxKind::Block, style, BoxMetadata::default());
        let mut text = TextContext::new();
        let mut fragments = FragmentTree::new();
        let mut cache = LayoutCache::new();
        let cb_rect = PhysicalRect {
            x: 5.0,
            y: 7.0,
            width: 200.0,
            height: 100.0,
        };
        let mut ctx = LayoutCtx::new(None, &boxes, &mut text, &mut fragments, &mut cache);
        let cb_frag = ctx.layout_child(cb_box, &viewport_space(), &mut ExclusionSpace::new());
        let candidate = OofCandidate::new(child, static_pos, is_fixed);
        layout_oof_candidates(&mut ctx, cb_frag, cb_rect, VIEWPORT, vec![candidate]);
        let child_frag = ctx
            .fragments
            .children(cb_frag)
            .next()
            .expect("oof fragment");
        ctx.fragments.get(child_frag).expect("fragment").border_rect
    }

    #[test]
    fn abspos_aspect_ratio_respects_box_sizing_and_clamps_first() {
        let at_cb = OofStaticPosition {
            x: 5.0,
            y: 7.0,
            ..OofStaticPosition::default()
        };
        let padded = BoxStyle {
            width: px(100.0),
            border: [5.0; 4],
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.aspect_ratio = Some(2.0);
            rare.padding = [LengthPct::Px(10.0); 4];
        });
        let rect = run_oof(padded, at_cb, false);
        close(rect.x, 5.0);
        close(rect.y, 7.0);
        close(rect.width, 130.0);
        close(rect.height, 80.0);
        let clamped = BoxStyle {
            width: px(200.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.max_width = px(120.0);
            rare.aspect_ratio = Some(2.0);
        });
        let rect = run_oof(clamped, at_cb, false);
        close(rect.width, 120.0);
        close(rect.height, 60.0);
        let border_box = BoxStyle {
            width: px(100.0),
            box_sizing: BoxSizing::BorderBox,
            border: [5.0; 4],
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.aspect_ratio = Some(2.0);
            rare.padding = [LengthPct::Px(10.0); 4];
        });
        let rect = run_oof(border_box, at_cb, false);
        close(rect.width, 100.0);
        close(rect.height, 50.0);
        let auto_border_box = BoxStyle {
            width: px(100.0),
            box_sizing: BoxSizing::BorderBox,
            border: [5.0; 4],
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.aspect_ratio_auto = true;
            rare.aspect_ratio = Some(2.0);
            rare.padding = [LengthPct::Px(10.0); 4];
        });
        let rect = run_oof(auto_border_box, at_cb, false);
        close(rect.width, 100.0);
        close(rect.height, 65.0);
    }

    #[test]
    fn a_static_position_can_be_the_end_side_of_the_box() {
        let end = OofStaticPosition {
            x: 50.0,
            x_end: true,
            ..OofStaticPosition::default()
        };
        let ltr = style! {
            width: px(30.0), height: px(10.0),
            margin: [px(0.0), px(4.0), px(0.0), px(0.0)]
        };
        close(run_oof(ltr, end, false).x, 16.0);
        let top_left = style! { width: px(30.0), height: px(10.0) };
        let rtl_cb = style! { direction: Direction::Rtl };
        let rect = run_oof_with_cb(rtl_cb, top_left, OofStaticPosition::default(), false);
        close(rect.x, 0.0);
    }

    #[test]
    fn abspos_aspect_ratio_prefers_ratio_width_over_stretch() {
        let stretched = BoxStyle {
            height: px(60.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.inset = [LengthPctAuto::Auto, px(0.0), LengthPctAuto::Auto, px(0.0)];
            rare.aspect_ratio = Some(2.0);
        });
        let rect = run_oof(stretched, OofStaticPosition::default(), false);
        close(rect.width, 120.0);
        close(rect.height, 60.0);
    }

    #[test]
    fn abspos_aspect_ratio_constraint_transfer_does_not_inflate_explicit_bounds() {
        let tall = BoxStyle {
            height: px(50.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.min_width = px(100.0);
            rare.max_height = px(40.0);
            rare.aspect_ratio = Some(2.0);
        });
        let rect = run_oof(tall, OofStaticPosition::default(), false);
        close(rect.width, 100.0);
        close(rect.height, 40.0);
        let wide = BoxStyle {
            width: px(100.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.min_height = px(100.0);
            rare.max_width = px(80.0);
            rare.aspect_ratio = Some(2.0);
        });
        let rect = run_oof(wide, OofStaticPosition::default(), false);
        close(rect.width, 80.0);
        close(rect.height, 100.0);
    }

    #[test]
    fn replaced_aspect_ratio_auto_prefers_natural_ratio() {
        let space = viewport_space();
        let natural = BoxMetadata {
            natural_width: Some(20.0),
            natural_height: Some(50.0),
            aspect_ratio: Some(0.4),
            has_natural_size: true,
            ..BoxMetadata::default()
        };
        let auto = BoxStyle {
            width: px(100.0),
            border: [20.0; 4],
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.aspect_ratio_auto = true;
            rare.aspect_ratio = Some(2.0);
        });
        let size = resolve_replaced_size(&auto, &natural, &space);
        close(size.width, 140.0);
        close(size.height, 290.0);
        let explicit = BoxStyle {
            width: px(100.0),
            border: [20.0; 4],
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.aspect_ratio = Some(2.0);
        });
        let size = resolve_replaced_size(&explicit, &natural, &space);
        close(size.width, 140.0);
        close(size.height, 90.0);
    }

    #[test]
    fn abspos_aspect_ratio_both_auto_resolves_inline_axis_first() {
        let stretched = BoxStyle {
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.inset = [px(0.0); 4];
            rare.aspect_ratio = Some(1.0);
        });
        let cb = PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 500.0,
        };
        let rect = run_oof_in_cb(BoxStyle::default(), stretched, cb);
        close(rect.x, 0.0);
        close(rect.y, 0.0);
        close(rect.width, 100.0);
        close(rect.height, 100.0);
        let capped = BoxStyle {
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.inset = [px(0.0); 4];
            rare.max_height = px(100.0);
            rare.aspect_ratio = Some(1.0);
        });
        let cb = PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: 200.0,
            height: 200.0,
        };
        let rect = run_oof_in_cb(BoxStyle::default(), capped, cb);
        close(rect.width, 100.0);
        close(rect.height, 100.0);
    }

    #[test]
    fn abspos_ratio_derived_size_solves_auto_margins_and_rtl_overflow() {
        let centered = BoxStyle {
            height: px(60.0),
            margin: [px(0.0), LengthPctAuto::Auto, px(0.0), LengthPctAuto::Auto],
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.inset = [px(0.0); 4];
            rare.aspect_ratio = Some(2.0);
        });
        let cb = PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: 200.0,
            height: 100.0,
        };
        let rect = run_oof_in_cb(BoxStyle::default(), centered, cb);
        close(rect.x, 40.0);
        close(rect.width, 120.0);
        close(rect.height, 60.0);
        let over = BoxStyle {
            height: px(60.0),
            margin: [px(0.0), px(10.0), px(0.0), px(10.0)],
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.inset = [px(0.0); 4];
            rare.aspect_ratio = Some(2.0);
        });
        let cb = PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 100.0,
        };
        let rect = run_oof_in_cb(BoxStyle::default(), over.clone(), cb);
        close(rect.x, 10.0);
        let rtl_cb = style! { direction: Direction::Rtl };
        let rect = run_oof_in_cb(rtl_cb, over, cb);
        close(rect.x, -30.0);
    }

    #[test]
    fn abspos_ratio_auto_height_keeps_automatic_minimum() {
        let auto_min = BoxStyle {
            width: px(160.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.aspect_ratio = Some(16.0 / 9.0);
        });
        let rect = run_oof_with_block_child(auto_min, 120.0);
        close(rect.width, 160.0);
        close(rect.height, 120.0);
        let zero_min = BoxStyle {
            width: px(160.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.aspect_ratio = Some(16.0 / 9.0);
            rare.min_height = px(0.0);
        });
        let rect = run_oof_with_block_child(zero_min, 120.0);
        close(rect.width, 160.0);
        close(rect.height, 90.0);
        let hidden = BoxStyle {
            width: px(160.0),
            overflow_y: crate::style_extract::OverflowMode::Hidden,
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.aspect_ratio = Some(16.0 / 9.0);
        });
        let rect = run_oof_with_block_child(hidden, 120.0);
        close(rect.width, 160.0);
        close(rect.height, 90.0);
    }

    #[test]
    fn fixed_position_flag_marks_only_viewport_fixed_fragments() {
        let mut boxes = BoxTree::new();
        let root = alloc(
            &mut boxes,
            BoxKind::Block,
            style! { width: px(200.0) },
            BoxMetadata::default(),
        );
        boxes.set_root(root);
        let fixed = alloc(
            &mut boxes,
            BoxKind::Block,
            style! { position: PositionKind::Fixed, width: px(10.0), height: px(10.0) },
            BoxMetadata::default(),
        );
        boxes.append_child(root, fixed);
        let mut text = TextContext::new();
        let mut fragments = FragmentTree::new();
        let mut cache = LayoutCache::new();
        let mut ctx = LayoutCtx::new(None, &boxes, &mut text, &mut fragments, &mut cache);
        let root_frag = ctx.layout_child(root, &viewport_space(), &mut ExclusionSpace::new());
        let fixed_frag = ctx
            .fragments
            .children(root_frag)
            .next()
            .expect("fixed fragment");
        assert!(ctx
            .fragments
            .get(fixed_frag)
            .expect("fragment")
            .is_fixed_position());

        let mut boxes = BoxTree::new();
        let root = alloc(
            &mut boxes,
            BoxKind::Block,
            style! { width: px(200.0) },
            BoxMetadata::default(),
        );
        boxes.set_root(root);
        let transformed = alloc(
            &mut boxes,
            BoxKind::Block,
            style! { flags: crate::style_extract::FLAG_HAS_TRANSFORM },
            BoxMetadata::default(),
        );
        boxes.append_child(root, transformed);
        let fixed = alloc(
            &mut boxes,
            BoxKind::Block,
            style! { position: PositionKind::Fixed, width: px(10.0), height: px(10.0) },
            BoxMetadata::default(),
        );
        boxes.append_child(transformed, fixed);
        let mut text = TextContext::new();
        let mut fragments = FragmentTree::new();
        let mut cache = LayoutCache::new();
        let mut ctx = LayoutCtx::new(None, &boxes, &mut text, &mut fragments, &mut cache);
        let root_frag = ctx.layout_child(root, &viewport_space(), &mut ExclusionSpace::new());
        let transformed_frag = ctx
            .fragments
            .children(root_frag)
            .next()
            .expect("transformed fragment");
        let fixed_frag = ctx
            .fragments
            .children(transformed_frag)
            .next()
            .expect("fixed fragment");
        assert!(!ctx
            .fragments
            .get(fixed_frag)
            .expect("fragment")
            .is_fixed_position());
    }

    #[test]
    fn sticky_preserves_inline_lines_in_child_fragment() {
        let mut boxes = BoxTree::new();
        let sticky_box = alloc(
            &mut boxes,
            BoxKind::Block,
            BoxStyle {
                position: PositionKind::Sticky,
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.inset = [
                    px(10.0),
                    LengthPctAuto::Auto,
                    LengthPctAuto::Auto,
                    LengthPctAuto::Auto,
                ];
            }),
            BoxMetadata::default(),
        );
        let mut text = TextContext::new();
        let mut fragments = FragmentTree::new();
        let mut cache = LayoutCache::new();
        let rect = PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 40.0,
        };
        let frag = fragments.alloc_fragment(FragmentInit::new(sticky_box, None, rect));
        let line_items = [crate::fragment::LineItem::TextRun {
            node_id: Some(wave_dom::NodeId::from_index(7).expect("node")),
            generated_by: None,
            font_id: 0,
            font_size_px: 16.0,
            glyph_start: 0,
            glyph_len: 0,
            source_start: 0,
            source_end: 4,
            x: 0.0,
            y: 0.0,
            width: 40.0,
            is_rtl: false,
            is_vertical: false,
        }];
        let (item_start, item_len) = fragments.push_line_items(&line_items);
        let line = crate::fragment::LineBox {
            rect: PhysicalRect {
                x: 0.0,
                y: 0.0,
                width: 40.0,
                height: 20.0,
            },
            baseline: 16.0,
            ascent: 16.0,
            descent: 4.0,
            item_start,
            item_len,
            truncated_by_line_clamp: false,
            central_baseline: false,
        };
        let (start, len) = fragments.push_lines([line]);
        if let Some(f) = fragments.get_mut(frag) {
            f.set_payload(FragmentPayload::LineRange { start, len });
        }
        let text_node = wave_dom::NodeId::from_index(7).expect("node");
        fragments.register_inline_node(text_node, frag);
        let style = boxes.style(sticky_box).expect("style").clone();
        let mut ctx = LayoutCtx::new(None, &boxes, &mut text, &mut fragments, &mut cache);
        record_sticky_constraint(&mut ctx, frag, &style, rect, None);
        assert!(matches!(
            ctx.fragments.get(frag).expect("sticky").payload(),
            FragmentPayload::Sticky(_)
        ));
        let text_child = ctx
            .fragments
            .children(frag)
            .next()
            .expect("preserved line child");
        assert_eq!(
            ctx.fragments
                .lines_for(ctx.fragments.get(text_child).expect("child"))
                .len(),
            1
        );
        assert_eq!(
            ctx.fragments.inline_fragment_for_node(text_node),
            Some(text_child)
        );
    }

    #[test]
    fn oof_inserts_in_box_tree_order_and_expands_scroll_overflow() {
        let mut boxes = BoxTree::new();
        let cb_box = alloc(
            &mut boxes,
            BoxKind::Block,
            style! {
                position: PositionKind::Relative,
                width: px(200.0),
                height: px(100.0),
                overflow_y: OverflowMode::Auto,
            },
            BoxMetadata::default(),
        );
        boxes.set_root(cb_box);
        let indicator = alloc(
            &mut boxes,
            BoxKind::Block,
            BoxStyle {
                position: PositionKind::Absolute,
                width: px(50.0),
                height: px(50.0),
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.inset = [px(250.0), LengthPctAuto::Auto, LengthPctAuto::Auto, px(0.0)];
            }),
            BoxMetadata::default(),
        );
        let sticky = alloc(
            &mut boxes,
            BoxKind::Block,
            style! {
                position: PositionKind::Sticky,
                width: px(50.0),
                height: px(50.0),
            },
            BoxMetadata::default(),
        );
        boxes.append_child(cb_box, indicator);
        boxes.append_child(cb_box, sticky);
        let mut text = TextContext::new();
        let mut fragments = FragmentTree::new();
        let mut cache = LayoutCache::new();
        let mut ctx = LayoutCtx::new(None, &boxes, &mut text, &mut fragments, &mut cache);
        let cb_frag = ctx.layout_child(cb_box, &viewport_space(), &mut ExclusionSpace::new());
        let children: Vec<BoxId> = ctx
            .fragments
            .children(cb_frag)
            .filter_map(|id| ctx.fragments.get(id).map(|f| f.box_id))
            .collect();
        assert_eq!(children, vec![indicator, sticky]);
        let scroll = ctx
            .fragments
            .get(cb_frag)
            .expect("cb")
            .scroll_overflow(ctx.fragments);
        close(scroll.height, 300.0);
    }

    #[test]
    fn sticky_percentage_inset_reads_unallocated_scroll_container_content_box() {
        let mut boxes = BoxTree::new();
        let scroller = alloc(
            &mut boxes,
            BoxKind::Block,
            BoxStyle {
                width: px(250.0),
                height: px(150.0),
                overflow_x: OverflowMode::Auto,
                overflow_y: OverflowMode::Hidden,
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.padding = [LengthPct::Px(10.0); 4];
            }),
            BoxMetadata::default(),
        );
        let sticky = alloc(
            &mut boxes,
            BoxKind::Block,
            BoxStyle {
                position: PositionKind::Sticky,
                width: px(100.0),
                height: px(100.0),
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.inset = [
                    LengthPctAuto::Auto,
                    LengthPctAuto::Auto,
                    LengthPctAuto::Auto,
                    LengthPctAuto::Percent(0.4),
                ];
            }),
            BoxMetadata::default(),
        );
        boxes.append_child(scroller, sticky);
        let mut text = TextContext::new();
        let mut fragments = FragmentTree::new();
        let mut cache = LayoutCache::new();
        let rect = PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 100.0,
        };
        let frag = fragments.alloc_fragment(FragmentInit::new(sticky, None, rect));
        let style = boxes.style(sticky).expect("style").clone();
        let mut ctx = LayoutCtx::new(None, &boxes, &mut text, &mut fragments, &mut cache);
        let cb_rect = PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: 300.0,
            height: 150.0,
        };
        record_sticky_constraint(&mut ctx, frag, &style, cb_rect, None);
        let FragmentPayload::Sticky(idx) = ctx.fragments.get(frag).expect("sticky").payload()
        else {
            panic!("expected sticky payload");
        };
        let stored = ctx.fragments.sticky(idx).expect("constraint");
        close(stored.left.expect("left"), 100.0);
    }
}
