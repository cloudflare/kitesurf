// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Ruby container layout: base and annotation containers on one line.

use wave_text::fonts::FontId;

use crate::box_tree::BoxTree;
use crate::context::{ConstraintSpace, ExclusionSpace};
use crate::fc::LayoutCtx;
use crate::fragment::{FragmentInit, FragmentPayload, LineItem};
use crate::geometry::{IntrinsicSizes, PhysicalRect};
use crate::style_extract::DisplayMode;
use crate::{BoxId, FragmentId};

struct AnnotationLayout {
    frag: FragmentId,
    x: f32,
    margin_block: f32,
    em_ascent: f32,
    em_descent: f32,
    box_ascent: f32,
}

struct GroupLayout {
    base_frag: Option<FragmentId>,
    base_baseline: f32,
    base_em_ascent: f32,
    base_em_descent: f32,
    annotations: Vec<AnnotationLayout>,
    width: f32,
}

struct Group {
    base: Option<BoxId>,
    annotations: Vec<BoxId>,
}

fn ruby_groups(boxes: &BoxTree, ruby: BoxId) -> Vec<Group> {
    let mut groups: Vec<Group> = Vec::new();
    for child in boxes.children(ruby) {
        let Some(node) = boxes.get(child) else {
            continue;
        };
        match boxes.style_by_id(node.style_id).display {
            DisplayMode::RubyBaseContainer => groups.push(Group {
                base: Some(child),
                annotations: Vec::new(),
            }),
            DisplayMode::RubyTextContainer => {
                let annotations: Vec<BoxId> = boxes
                    .children(child)
                    .filter(|&id| {
                        boxes.get(id).is_some_and(|node| {
                            boxes.style_by_id(node.style_id).display == DisplayMode::RubyText
                        })
                    })
                    .collect();
                if let Some(last) = groups.last_mut() {
                    last.annotations.extend(annotations);
                } else {
                    groups.push(Group {
                        base: None,
                        annotations,
                    });
                }
            }
            _ => {}
        }
    }
    groups
}

fn annotation_margins(ctx: &LayoutCtx<'_>, id: BoxId, space: &ConstraintSpace) -> [f32; 4] {
    let Some(style) = ctx.boxes.style(id) else {
        return [0.0; 4];
    };
    let basis = space.pct_inline.unwrap_or(space.available.inline).max(0.0);
    style
        .margin
        .map(|value| value.resolve(Some(basis)).unwrap_or(0.0))
}

fn group_naturals(
    ctx: &mut LayoutCtx<'_>,
    groups: &[Group],
    space: &ConstraintSpace,
) -> (Vec<f32>, Vec<Vec<f32>>) {
    let mut base_widths = Vec::with_capacity(groups.len());
    let mut naturals = Vec::with_capacity(groups.len());
    for group in groups {
        let base_width = group
            .base
            .map_or(0.0, |base| ctx.measure_intrinsic(base, space).max_content);
        let annotations: Vec<f32> = group
            .annotations
            .iter()
            .map(|&text| {
                let margins = annotation_margins(ctx, text, space);
                ctx.measure_intrinsic(text, space).max_content + margins[1] + margins[3]
            })
            .collect();
        base_widths.push(base_width);
        naturals.push(annotations);
    }
    (base_widths, naturals)
}

fn first_annotation(annotations: &[f32]) -> f32 {
    annotations.first().copied().unwrap_or(0.0)
}

fn extra_annotations(annotations: &[f32]) -> f32 {
    annotations.iter().skip(1).sum()
}

/// Estimated overhang for intrinsic sizing, before the annotation is laid out.
pub(crate) fn measure_overhang(
    ctx: &mut LayoutCtx<'_>,
    box_id: BoxId,
    space: &ConstraintSpace,
) -> f32 {
    let groups = ruby_groups(ctx.boxes, box_id);
    let Some(group) = groups.first() else {
        return 0.0;
    };
    let Some(&first) = group.annotations.first() else {
        return 0.0;
    };
    let base_width = group
        .base
        .map_or(0.0, |base| ctx.measure_intrinsic(base, space).max_content);
    let margins = annotation_margins(ctx, first, space);
    let ann_width = ctx.measure_intrinsic(first, space).max_content + margins[1] + margins[3];
    let excess = (ann_width - base_width).max(0.0);
    if excess <= 0.0 {
        return 0.0;
    }
    let content_height = ctx.boxes.style(first).map_or(0.0, |style| style.font_size);
    if content_height <= 0.0 {
        return 0.0;
    }
    (excess * 0.5).min(content_height * 0.5)
}

/// Potential inline overhang of the first annotation over the base, in pixels.
pub(crate) fn overhang_amount(
    ctx: &mut LayoutCtx<'_>,
    box_id: BoxId,
    fragment: FragmentId,
    space: &ConstraintSpace,
) -> f32 {
    let groups = ruby_groups(ctx.boxes, box_id);
    let Some(group) = groups.first() else {
        return 0.0;
    };
    let Some(&first) = group.annotations.first() else {
        return 0.0;
    };
    let base_width = group
        .base
        .map_or(0.0, |base| ctx.measure_intrinsic(base, space).max_content);
    let margins = annotation_margins(ctx, first, space);
    let ann_width = ctx.measure_intrinsic(first, space).max_content + margins[1] + margins[3];
    let excess = (ann_width - base_width).max(0.0);
    if excess <= 0.0 {
        return 0.0;
    }
    let Some(ann_frag) = ctx
        .fragments
        .children(fragment)
        .find(|&id| ctx.fragments.get(id).is_some_and(|f| f.box_id == first))
    else {
        return 0.0;
    };
    let items = fragment_items(ctx, ann_frag);
    let (_, content_height) = content_metrics(ctx, &items);
    if content_height <= 0.0 {
        return 0.0;
    }
    (excess * 0.5).min(content_height * 0.5)
}

fn fragment_items(ctx: &LayoutCtx<'_>, frag: FragmentId) -> Vec<LineItem> {
    let Some(fragment) = ctx.fragments.get(frag) else {
        return Vec::new();
    };
    let mut items = Vec::new();
    for line in ctx.fragments.lines_for(fragment) {
        items.extend(ctx.fragments.line_items(line).iter().cloned());
    }
    items
}

fn text_run_height(ctx: &LayoutCtx<'_>, font_id: u32, font_size_px: f32) -> f32 {
    let metrics = FontId::from_index(font_id)
        .and_then(|id| ctx.text.fonts.metrics(id, font_size_px))
        .unwrap_or_else(|| wave_text::fonts::FontRegistry::fallback_metrics(font_size_px));
    metrics.ascent.round() + metrics.descent.round()
}

fn content_metrics(ctx: &LayoutCtx<'_>, items: &[LineItem]) -> (f32, f32) {
    let mut top = f32::INFINITY;
    let mut height = 0.0f32;
    for item in items {
        match item {
            LineItem::TextRun {
                font_id,
                font_size_px,
                y,
                ..
            } => {
                top = top.min(*y);
                height = height.max(text_run_height(ctx, *font_id, *font_size_px));
            }
            LineItem::AtomicBox { fragment_id, y, .. } => {
                top = top.min(*y);
                let child_height = ctx
                    .fragments
                    .get(*fragment_id)
                    .map_or(0.0, |fragment| fragment.border_rect.height);
                height = height.max(child_height);
            }
            LineItem::InlineBoxDecoration { .. } => {}
        }
    }
    (if top.is_finite() { top } else { 0.0 }, height)
}

/// Em box of a laid out box: the tallest text em box and the tallest atomic box around the
/// fragment's baseline. A box without content has no em box of its own.
fn content_em_box(ctx: &LayoutCtx<'_>, frag: FragmentId) -> Option<(f32, f32)> {
    let items = fragment_items(ctx, frag);
    if items.is_empty() {
        return None;
    }
    let baseline = ctx
        .fragments
        .get(frag)
        .and_then(|fragment| fragment.first_baseline())
        .unwrap_or(0.0);
    let mut ascent = 0.0f32;
    let mut descent = 0.0f32;
    let mut found = false;
    for item in &items {
        match item {
            LineItem::TextRun {
                font_id,
                font_size_px,
                ..
            } => {
                if let Some(id) = FontId::from_index(*font_id) {
                    let (run_ascent, run_descent) = ctx.text.fonts.em_box(id, *font_size_px);
                    ascent = ascent.max(run_ascent);
                    descent = descent.max(run_descent);
                    found = true;
                }
            }
            LineItem::AtomicBox { fragment_id, y, .. } => {
                let height = ctx
                    .fragments
                    .get(*fragment_id)
                    .map_or(0.0, |fragment| fragment.border_rect.height);
                ascent = ascent.max((baseline - *y).max(0.0));
                descent = descent.max((*y + height - baseline).max(0.0));
                found = true;
            }
            LineItem::InlineBoxDecoration { .. } => {}
        }
    }
    found.then_some((ascent, descent))
}

fn stretch_annotation(ctx: &mut LayoutCtx<'_>, frag: FragmentId, width: f32, offset: f32) {
    let Some(fragment) = ctx.fragments.get(frag) else {
        return;
    };
    let lines: Vec<(crate::fragment::LineBox, Vec<LineItem>)> = ctx
        .fragments
        .lines_for(fragment)
        .iter()
        .map(|&line| (line, ctx.fragments.line_items(&line).to_vec()))
        .collect();
    if lines.is_empty() {
        return;
    }
    let mut new_items = Vec::new();
    let mut new_lines = Vec::with_capacity(lines.len());
    let mut shifted_fragments = Vec::new();
    for (mut line, items) in lines {
        let start = new_items.len();
        for mut item in items {
            match &mut item {
                LineItem::InlineBoxDecoration { rect, .. } => {
                    rect.x = 0.0;
                    rect.width = width;
                }
                LineItem::TextRun { x, .. } => *x += offset,
                LineItem::AtomicBox { fragment_id, x, .. } => {
                    *x += offset;
                    shifted_fragments.push(*fragment_id);
                }
            }
            new_items.push(item);
        }
        line.item_start = u32::try_from(start).unwrap_or(u32::MAX);
        line.item_len = u32::try_from(new_items.len() - start).unwrap_or(u32::MAX);
        new_lines.push(line);
    }
    for id in shifted_fragments {
        if let Some(child) = ctx.fragments.get_mut(id) {
            child.border_rect.x += offset;
        }
    }
    let (item_base, _) = ctx.fragments.push_line_items(&new_items);
    for line in &mut new_lines {
        line.item_start = line.item_start.saturating_add(item_base);
    }
    let (line_start, line_len) = ctx.fragments.push_lines(new_lines);
    if let Some(fragment) = ctx.fragments.get_mut(frag) {
        fragment.set_payload(FragmentPayload::LineRange {
            start: line_start,
            len: line_len,
        });
    }
}

/// Measure a ruby container's min-content and max-content inline sizes.
pub fn measure_ruby(
    ctx: &mut LayoutCtx<'_>,
    box_id: BoxId,
    space: &ConstraintSpace,
) -> IntrinsicSizes {
    let groups = ruby_groups(ctx.boxes, box_id);
    if groups.is_empty() {
        return crate::fc::inline::measure_inline(ctx, box_id, space);
    }
    let (base_widths, naturals) = group_naturals(ctx, &groups, space);
    let mut min_content = 0.0f32;
    let mut max_content = 0.0f32;
    for (base, annotations) in base_widths.iter().zip(naturals.iter()) {
        let width = base.max(first_annotation(annotations)) + extra_annotations(annotations);
        min_content = min_content.max(width);
        max_content += width;
    }
    IntrinsicSizes {
        min_content,
        max_content,
    }
}

/// Lay out a ruby container and return its fragment.
pub fn layout_ruby(
    ctx: &mut LayoutCtx<'_>,
    box_id: BoxId,
    space: &ConstraintSpace,
    exclusions: &mut ExclusionSpace,
) -> FragmentId {
    let Some(node) = ctx.boxes.get(box_id) else {
        return ctx.alloc_empty_fragment(box_id);
    };
    let node_id = node.node_id;
    let style = ctx.boxes.style_by_id(node.style_id).clone();
    let groups = ruby_groups(ctx.boxes, box_id);
    if groups.is_empty() {
        return crate::fc::inline::layout_inline(ctx, box_id, space, exclusions);
    }
    let (base_naturals, naturals) = group_naturals(ctx, &groups, space);
    let mut widths = Vec::with_capacity(groups.len());
    for (base_width, annotations) in base_naturals.iter().zip(naturals.iter()) {
        widths.push(
            base_width.max(first_annotation(annotations)).max(0.0) + extra_annotations(annotations),
        );
    }
    let natural: f32 = widths.iter().sum();
    let used_inline = space
        .used_inline
        .map(|value| value.max(0.0))
        .unwrap_or(natural);
    let scale = if natural > 0.0 {
        used_inline / natural
    } else {
        1.0
    };
    let mut child_space = space.clone();
    child_space.used_inline = None;
    child_space.used_block = None;
    child_space.definite_block = false;
    child_space.annotation_space = 0.0;
    child_space.available.inline = used_inline;
    child_space.pct_inline = Some(used_inline);
    child_space.fixed_inline = Some(used_inline);
    // Annotations are placed by the glyphs in both boxes, so far offscreen the lines stay too.
    // Without them the paragraph around the ruby would be shorter than it is on screen.
    child_space.keep_inline_band = (f32::NEG_INFINITY, f32::INFINITY);
    let mut layouts = Vec::with_capacity(groups.len());
    for (index, group) in groups.iter().enumerate() {
        let extra = extra_annotations(&naturals[index]);
        let width = (widths[index] - extra * scale).max(0.0);
        let mut base_frag = None;
        let mut base_baseline = 0.0f32;
        let mut base_em = (0.0f32, 0.0f32);
        if let Some(base) = group.base {
            let mut bspace = child_space.clone();
            bspace.available.inline = width;
            bspace.pct_inline = Some(width);
            bspace.fixed_inline = Some(width);
            bspace.used_inline = Some(width);
            let frag = ctx.layout_child(base, &bspace, exclusions);
            base_frag = Some(frag);
            let height = ctx
                .fragments
                .get(frag)
                .map_or(0.0, |fragment| fragment.border_rect.height);
            base_baseline = ctx
                .fragments
                .get(frag)
                .and_then(|fragment| fragment.first_baseline())
                .unwrap_or(height);
            base_em = content_em_box(ctx, frag).unwrap_or_else(|| {
                let base_style = ctx
                    .boxes
                    .get(base)
                    .map(|node| ctx.boxes.style_by_id(node.style_id).clone())
                    .unwrap_or_else(|| style.clone());
                crate::fc::inline::style_em_box(&ctx.text.fonts, &base_style)
            });
            let offset = (width - base_naturals[index]).max(0.0) * 0.5;
            if offset > 0.0 {
                stretch_annotation(ctx, frag, base_naturals[index], offset);
            }
        }
        let mut annotations = Vec::with_capacity(group.annotations.len());
        let mut cursor = 0.0f32;
        for (text_index, &text) in group.annotations.iter().enumerate() {
            let margins = annotation_margins(ctx, text, space);
            let margin_inline = margins[1] + margins[3];
            let ann_natural = naturals[index].get(text_index).copied().unwrap_or(0.0);
            let target = if text_index == 0 {
                width
            } else {
                (ann_natural * scale).max(0.0)
            };
            let content_target = (target - margin_inline).max(0.0);
            let content_natural = (ann_natural - margin_inline).max(0.0);
            let mut tspace = child_space.clone();
            tspace.available.inline = content_target;
            tspace.pct_inline = Some(content_target);
            tspace.fixed_inline = Some(content_target);
            tspace.used_inline = Some(content_target);
            let text_frag = ctx.layout_child(text, &tspace, exclusions);
            let content_em = content_em_box(ctx, text_frag);
            let (em_ascent, em_descent) = content_em.unwrap_or((0.0, 0.0));
            let (box_ascent, box_descent) = match content_em {
                Some(_) => {
                    let text_style = ctx
                        .boxes
                        .get(text)
                        .map(|node| ctx.boxes.style_by_id(node.style_id).clone());
                    text_style.map_or((em_ascent, em_descent), |text_style| {
                        crate::fc::inline::style_font_box(&ctx.text.fonts, &text_style)
                    })
                }
                None => (0.0, 0.0),
            };
            let old_baseline = ctx
                .fragments
                .get(text_frag)
                .and_then(|fragment| fragment.first_baseline())
                .unwrap_or(0.0);
            ctx.fragments.shift_lines_and_items(
                text_frag,
                box_ascent - old_baseline,
                style.writing_mode,
            );
            if let Some(fragment) = ctx.fragments.get_mut(text_frag) {
                fragment.border_rect.height = box_ascent + box_descent;
                fragment.set_first_baseline(Some(box_ascent));
                fragment.set_last_baseline(Some(box_ascent));
            }
            let offset = if style.ruby_align_start {
                0.0
            } else {
                (content_target - content_natural * scale).max(0.0) * 0.5
            };
            stretch_annotation(ctx, text_frag, content_target, offset);
            annotations.push(AnnotationLayout {
                frag: text_frag,
                x: cursor + margins[3],
                margin_block: margins[0],
                em_ascent,
                em_descent,
                box_ascent,
            });
            cursor += target;
        }
        layouts.push(GroupLayout {
            base_frag,
            base_baseline,
            base_em_ascent: base_em.0,
            base_em_descent: base_em.1,
            annotations,
            width,
        });
    }
    let (own_ascent, own_descent) = crate::fc::inline::style_font_box(&ctx.text.fonts, &style);
    let baseline = own_ascent;
    let under = style.ruby_under;
    let total_width = used_inline.max(natural);
    let rect = PhysicalRect {
        x: 0.0,
        y: 0.0,
        width: total_width,
        height: own_ascent + own_descent,
    };
    let ruby_frag = ctx.fragments.alloc_fragment(
        FragmentInit::new(box_id, node_id, rect).baselines(Some(baseline), Some(baseline)),
    );
    let mut annotation_over = 0.0f32;
    let mut annotation_under = 0.0f32;
    let mut cursor = 0.0f32;
    for layout in layouts {
        if let Some(base_frag) = layout.base_frag {
            if let Some(child) = ctx.fragments.get_mut(base_frag) {
                child.border_rect.x = cursor;
                child.border_rect.y = baseline - layout.base_baseline;
            }
            ctx.fragments.append_child(ruby_frag, base_frag);
        }
        if under {
            let mut reach = layout.base_em_descent;
            for annotation in layout.annotations {
                let wanted = baseline + reach + annotation.em_ascent;
                let y = wanted - annotation.box_ascent + annotation.margin_block;
                if let Some(child) = ctx.fragments.get_mut(annotation.frag) {
                    child.border_rect.x = cursor + annotation.x;
                    child.border_rect.y = y;
                }
                ctx.fragments.append_child(ruby_frag, annotation.frag);
                reach = (wanted - baseline) + annotation.em_descent;
                annotation_under = annotation_under.max(reach);
            }
        } else {
            let mut reach = layout.base_em_ascent;
            for annotation in layout.annotations {
                let wanted = baseline - reach - annotation.em_descent;
                let y = wanted - annotation.box_ascent - annotation.margin_block;
                if let Some(child) = ctx.fragments.get_mut(annotation.frag) {
                    child.border_rect.x = cursor + annotation.x;
                    child.border_rect.y = y;
                }
                ctx.fragments.append_child(ruby_frag, annotation.frag);
                reach = (baseline - wanted) + annotation.em_ascent;
                annotation_over = annotation_over.max(reach);
            }
        }
        cursor += layout.width;
    }
    ctx.fragments
        .set_ruby_annotations(ruby_frag, annotation_over, annotation_under);
    ruby_frag
}

#[cfg(test)]
mod tests {
    use crate::query::{bounding_client_rect, ScrollState};
    use crate::{LayoutEngine, FragmentTree};
    use wave_dom::{Document, NodeId, Viewport};
    use wave_text::TextContext;

    fn rect(tree: &FragmentTree, doc: &Document, selector: &str) -> [f32; 4] {
        let node: NodeId = doc
            .query_selector(doc.root(), selector)
            .expect("selector")
            .expect("element");
        let r = bounding_client_rect(tree, node, &ScrollState::default()).expect("rect");
        [r.x, r.y, r.width, r.height]
    }

    #[test]
    fn ruby_annotation_above_base_and_width_max() {
        let html = "<!DOCTYPE html><style>\
            body{margin:0;font:16px/20px monospace}\
            div{margin:0}\
            </style>\
            <div id=d style=\"line-height:20px\"><ruby id=r>\
            <span id=b style=\"display:inline-block;width:30px;height:10px\"></span>\
            <rt id=t style=\"line-height:10px\">\
            <span id=an style=\"display:inline-block;width:20px;height:5px\"></span>\
            </rt></ruby></div>";
        let mut doc = Document::parse_html(
            html,
            Document::new().base_url().clone(),
            Viewport::default(),
        );
        doc.resolve_styles();
        let mut text = TextContext::new();
        let mut engine = LayoutEngine::new();
        let tree = engine.layout_document(&doc, &mut text);
        let d = rect(tree, &doc, "#d");
        let r = rect(tree, &doc, "#r");
        let b = rect(tree, &doc, "#b");
        let t = rect(tree, &doc, "#t");
        let an = rect(tree, &doc, "#an");
        assert!((r[2] - 30.0).abs() < 0.02, "ruby width {r:?}");
        assert!((an[0] - 5.0).abs() < 0.02, "annotation x {an:?}");
        assert!(
            t[1] < b[1] && (t[1] + t[3]) <= b[1] + 2.5,
            "annotation {t:?} above base {b:?}"
        );
        assert!((d[3] - 20.0).abs() < 0.02, "line height {d:?}");
    }
}
