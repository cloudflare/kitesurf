// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Lines of one paragraph with their line items and glyphs, for the sweep. It runs the full inline
//! path that `LineFinder` falls back to and then places each line, so no second shaper or breaker.

use super::*;
use crate::fragment::{FragmentGlyph, FragmentTree, LayoutCache, LineBox, LineItem};
use wave_dom::Document;
use wave_text::TextContext;

/// What a paragraph's lines need from the finder. All of it outlives one call.
pub(crate) struct Pass<'a> {
    pub(crate) text: &'a mut TextContext,
    pub(crate) boxes: &'a mut BoxTree,
    pub(crate) fragments: &'a mut FragmentTree,
    pub(crate) cache: &'a mut LayoutCache,
    pub(crate) scratch: &'a mut Option<Box<InlineScratch>>,
}

/// The lines of one paragraph, in the border box of its block. Item and glyph indices are local.
pub(crate) struct ShapedLines {
    pub(crate) lines: Vec<LineBox>,
    pub(crate) items: Vec<LineItem>,
    pub(crate) glyphs: Vec<FragmentGlyph>,
    /// Atomic boxes in the border box of the block, and the range of each line.
    pub(crate) atomics: Vec<AtomicPos>,
    pub(crate) atomic_ranges: Vec<(u32, u32)>,
    /// The bottom of the last line from the top of the first one.
    pub(crate) height: f32,
    /// What the lines add to the scroll overflow of the block.
    pub(crate) scroll: PhysicalSize,
    /// What the visible lines add to the ink overflow of the block.
    pub(crate) ink: PhysicalRect,
}

/// Lay out `nodes` as the lines of a block whose border box is `border_inline` wide and whose
/// content box is that minus its padding and border. `None` when the content has a box of its own.
#[inline(never)]
pub(crate) fn shape(
    pass: Pass<'_>,
    doc: &Document,
    style: &BoxStyle,
    text_style: StyleId,
    nodes: &[NodeId],
    border_inline: f32,
    exclusions: &mut ExclusionSpace,
    specs: &[AtomicSpec],
    block_basis: Option<f32>,
    pieces: &[Piece],
    buffer: &str,
) -> Option<ShapedLines> {
    let Pass {
        text,
        boxes,
        fragments,
        cache,
        scratch,
    } = pass;
    let mut s = scratch.take().unwrap_or_else(new_inline_scratch);
    s.clear_for_pass();
    s.central_baseline = style.uses_central_baseline();
    let mut ctx = LayoutCtx::new(Some(doc), boxes, text, fragments, cache);
    s.dom_stack.extend(
        nodes
            .iter()
            .rev()
            .map(|&node| DomVisit::Enter(node, text_style, 0.0, 0.0, BaselineShift::default())),
    );
    let mode = WritingMode::HorizontalTb;
    let raw_edges = edges(style, border_inline, mode, style.direction);
    let inline =
        (border_inline - raw_edges.logical.inline_start - raw_edges.logical.inline_end).max(0.0);
    let mut is_atomic = |node: NodeId, _: &BoxStyle| specs.iter().any(|spec| spec.node == node);
    collect_direct_dom(
        &mut ctx,
        doc,
        inline,
        block_basis,
        mode,
        false,
        false,
        &mut is_atomic,
        pieces,
        buffer,
        &mut s,
    );
    shape_items(
        &mut ctx,
        &mut s,
        false,
        Some(inline),
        false,
        style.direction == Direction::Rtl,
    );
    let atomic_nodes =
        atomic::make_atomics(&mut ctx, &mut s, doc, style, inline, specs, block_basis);
    let has_box = s
        .items
        .iter()
        .any(|item| matches!(item, Item::Oof(..) | Item::OofBlock(..) | Item::Float(_)));
    if has_box {
        *scratch = Some(s);
        return None;
    }
    let quirk = doc.quirks_mode() != style::context::QuirksMode::NoQuirks;
    make_plans(
        PlanInput {
            items: &s.items,
            parts_pool: &s.parts_pool,
            atomics: &s.atomics_pool,
            edges: &s.edges_pool,
            advances: &s.item_advances,
            flags: &s.item_flags,
            clone_start: &s.clone_start,
            clone_end: &s.clone_end,
            fonts: &ctx.text.fonts,
            style,
            inline,
            block_origin: 0.0,
            exclusion_inline_origin: 0.0,
            indent: style.text_indent().resolve_or_zero(Some(inline)),
            strut_height: strut_line_height(style, &ctx.text.fonts),
            first_line_style: None,
            wrap: style.white_space.allows_wrap(),
            quirks: quirk,
            para_base: &s.para_base,
            annotation_space: 0.0,
            track_ruby: false,
            holds_annotations: false,
            line_ends: &[],
            trim_start: false,
        },
        &mut s.alignment,
        &mut s.floats,
        exclusions,
        &mut s.plans,
    );
    clamp(&mut s.plans, style.line_clamp());
    let container = PhysicalSize {
        width: border_inline,
        height: 0.0,
    };
    let mut scroll = container;
    let has_atomics = !atomic_nodes.is_empty();
    let mut out = ShapedLines {
        lines: Vec::with_capacity(s.plans.len()),
        items: Vec::with_capacity(s.items.len()),
        glyphs: Vec::with_capacity(s.shaped.glyphs.len()),
        atomics: Vec::with_capacity(if has_atomics { atomic_nodes.len() } else { 0 }),
        atomic_ranges: Vec::with_capacity(if has_atomics { s.plans.len() } else { 0 }),
        height: 0.0,
        scroll,
        ink: PhysicalRect::default(),
    };
    let mut plan_atomics: Vec<(bool, u32)> =
        Vec::with_capacity(if has_atomics { s.plans.len() } else { 0 });
    for index in 0..s.plans.len() {
        let plan = s.plans[index];
        let count = if has_atomics {
            s.items
                .get(plan.start..plan.end)
                .unwrap_or_default()
                .iter()
                .filter(|item| matches!(item, Item::Atomic(_)))
                .count() as u32
        } else {
            0
        };
        let line = render_line(
            &mut ctx,
            &mut s,
            LineRenderInput {
                plan,
                style,
                edges: raw_edges,
                container,
                height: plan.height,
                quirks: quirk,
                retain_lines: true,
                offset: (0.0, 0.0),
            },
            &mut scroll,
        );
        if has_atomics {
            plan_atomics.push((line.is_some(), count));
        }
        let Some(mut line) = line else { continue };
        if !plan.hidden {
            out.ink = union_rect(out.ink, line.rect);
        }
        out.height = out.height.max(plan.block + plan.height);
        let item_start = out.items.len() as u32;
        let old_glyphs = ctx.fragments.glyphs();
        for source in ctx.fragments.line_items(&line) {
            let mut item = source.clone();
            if let LineItem::TextRun {
                glyph_start,
                glyph_len,
                ..
            } = &mut item
            {
                let start = out.glyphs.len() as u32;
                let from = *glyph_start as usize;
                let to = from.saturating_add(*glyph_len as usize);
                out.glyphs
                    .extend_from_slice(old_glyphs.get(from..to).unwrap_or_default());
                *glyph_start = start;
            }
            out.items.push(item);
        }
        line.item_start = item_start;
        line.item_len = out.items.len() as u32 - item_start;
        out.lines.push(line);
    }
    if has_atomics {
        let mut positions = Vec::new();
        atomic::place_atomics(
            &mut ctx,
            &mut s,
            style,
            AtomicLayout {
                specs,
                origin: (0.0, 0.0),
                border_inline,
                positions: &mut positions,
                block_basis,
            },
            &atomic_nodes,
        );
        let mut pos_index = 0usize;
        for &(visible, count) in &plan_atomics {
            let end = pos_index.saturating_add(count as usize);
            if visible {
                let start = out.atomics.len() as u32;
                for pos in positions.get(pos_index..end).unwrap_or_default() {
                    out.atomics.push(AtomicPos {
                        node: pos.node,
                        x: pos.x + raw_edges.logical.inline_start,
                        y: pos.y + raw_edges.logical.block_start,
                    });
                }
                let len = out.atomics.len() as u32 - start;
                out.atomic_ranges.push((start, len));
            }
            pos_index = end;
        }
    }
    out.scroll = scroll;
    *scratch = Some(s);
    Some(out)
}
