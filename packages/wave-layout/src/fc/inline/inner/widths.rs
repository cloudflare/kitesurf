// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Min-content and max-content widths of one paragraph, from the quick items or the full path.

use wave_dom::Document;
use wave_text::TextContext;

use super::*;
use super::plain::Lines;
use super::quick::{self, Kind, Para, QItem, Quick, RareItem};
use crate::fragment::{FragmentTree, LayoutCache};
/// What `LineFinder::widths` is asked for one paragraph.
pub(crate) type Answer<'a> = &'a mut dyn FnMut(NodeId, &ConstraintSpace) -> Option<(f32, f32)>;
pub(crate) type IsAtomic<'a> = &'a mut dyn FnMut(NodeId, &BoxStyle) -> bool;

/// What `LineFinder::widths` is asked for one paragraph.
pub(crate) struct Request<'a, 'b> {
    pub(crate) doc: &'a Document,
    pub(crate) style: &'a BoxStyle,
    pub(crate) style_addr: usize,
    pub(crate) text_style: StyleId,
    pub(crate) nodes: &'a [NodeId],
    pub(crate) container: Option<NodeId>,
    pub(crate) pieces: &'a [Piece],
    pub(crate) buffer: &'a str,
    pub(crate) space: &'a ConstraintSpace,
    pub(crate) answer: Answer<'b>,
    pub(crate) is_atomic: IsAtomic<'b>,
}

/// Buffers that the full path uses for one paragraph.
pub(super) struct Full<'a, 'b> {
    pub(super) scratch: &'a mut Option<Box<InlineScratch>>,
    pub(super) fragments: &'a mut FragmentTree,
    pub(super) cache: &'a mut LayoutCache,
    pub(super) space: &'a ConstraintSpace,
    pub(super) answer: Answer<'b>,
    pub(super) is_atomic: IsAtomic<'b>,
}
/// Measure the content widths of a paragraph. `None` means it holds a box of its own.
#[inline(never)]
pub(super) fn widths(
    quick: &mut Quick,
    text: &mut TextContext,
    boxes: &mut BoxTree,
    para: Para<'_>,
    full: Full<'_, '_>,
) -> Option<(IntrinsicSizes, Option<Lines>)> {
    if let Some(result) = quick_widths(quick, text, boxes, para) {
        return Some(result);
    }
    let Para {
        doc,
        style,
        text_style,
        nodes,
        container,
        pieces,
        buffer,
        ..
    } = para;
    full_widths(
        text, boxes, doc, style, text_style, nodes, container, pieces, buffer, full,
    )
    .map(|sizes| (sizes, None))
}

fn quick_widths(
    quick: &mut Quick,
    text: &mut TextContext,
    boxes: &mut BoxTree,
    para: Para<'_>,
) -> Option<(IntrinsicSizes, Option<Lines>)> {
    let Para {
        doc,
        style,
        style_addr,
        text_style,
        nodes,
        inline,
        container,
        pieces,
        buffer,
        atomics,
    } = para;
    let block_qs = match quick::ensure_style(
        quick,
        boxes,
        style_addr,
        |boxes| quick::block_style_id(boxes, style),
        &text.fonts,
        quick::R_BLOCK_STYLE,
    ) {
        Ok(index) => index,
        Err(reason) => {
            quick.fail(doc, nodes, reason);
            return None;
        }
    };
    let text_qs = match quick::ensure_style(
        quick,
        boxes,
        style_addr | 1,
        |_| text_style,
        &text.fonts,
        quick::R_INLINE_STYLE,
    ) {
        Ok(index) => index,
        Err(reason) => {
            quick.fail(doc, nodes, reason);
            return None;
        }
    };
    let mut flow = std::mem::take(&mut quick.flow);
    let mut events = std::mem::take(&mut quick.events);
    let mut breaks = std::mem::take(&mut quick.breaks);
    let walk = quick::Walk {
        doc,
        nodes,
        text_style,
        text_qs,
        inline,
        container,
        pieces,
        buffer,
        atomics,
        base_rtl: style.direction == Direction::Rtl,
    };
    let outcome = (|| -> Result<u64, u8> {
        let bytes = quick::collect_events(quick, text, boxes, &walk, &mut flow, &mut events)?;
        quick::segment_events(
            quick,
            text,
            boxes,
            &flow,
            &events,
            &mut breaks,
            style.direction == Direction::Rtl,
        )?;
        Ok(bytes)
    })();
    quick.flow = flow;
    quick.events = events;
    quick.breaks = breaks;
    let bytes = match outcome {
        Ok(bytes) => bytes,
        Err(reason) => {
            quick.fail(doc, nodes, reason);
            return None;
        }
    };
    if quick::overflow_refused(quick, style, inline) {
        quick.fail(doc, nodes, quick::R_OVERFLOW);
        return None;
    }
    quick.quick_paragraphs += 1;
    quick.quick_bytes += bytes;
    let indent = match style.text_indent() {
        LengthPct::Px(px) => px,
        _ => 0.0,
    };
    let (min, max) = if quick.rare.is_empty() {
        intrinsic_widths::<false>(&quick.items, &quick.rare, indent)
    } else {
        intrinsic_widths::<true>(&quick.items, &quick.rare, indent)
    };
    let sizes = IntrinsicSizes {
        min_content: ceil_to_layout_unit(min),
        max_content: ceil_to_layout_unit(max),
    };
    let line = (style.display == DisplayMode::TableCell)
        .then(|| quick::line_from_items(quick, style, block_qs, f32::INFINITY));
    Some((sizes, line))
}

fn intrinsic_widths<const RARE: bool>(
    items: &[QItem],
    rare_items: &[RareItem],
    indent: f32,
) -> (f32, f32) {
    let (mut min, mut max) = (0.0f32, 0.0f32);
    let (mut segment, mut line) = (0.0f32, indent);
    let (mut trailing, mut kept) = (0.0f32, 0.0f32);
    let mut leading = indent;
    let mut rare_index = 0usize;
    for (index, item) in items.iter().enumerate() {
        let rare = if RARE {
            let entry = rare_items
                .get(rare_index)
                .filter(|entry| entry.index as usize == index)
                .copied();
            if entry.is_some() {
                rare_index += 1;
            }
            entry
        } else {
            None
        };
        if item.kind == Kind::Break {
            min = min.max((segment + leading - trailing - kept).max(0.0));
            (segment, kept) = (0.0, 0.0);
            max = max.max((line - trailing).max(0.0));
            (line, trailing) = (0.0, 0.0);
            leading = 0.0;
            continue;
        }
        let width = if item.kind == Kind::Text {
            (line + item.width) - line
        } else {
            item.width
        };
        line += width;
        if let Some(entry) = rare.filter(|entry| entry.cluster_widest >= 0.0) {
            if item.kind == Kind::Text {
                min = min
                    .max(segment + entry.cluster_first + leading)
                    .max(entry.cluster_widest);
                segment = entry.cluster_last;
                leading = 0.0;
            } else {
                segment += width;
            }
        } else {
            segment += width;
        }
        if item.kind != Kind::Text {
            continue;
        }
        let kept_space = item.kept_space;
        trailing = item.trailing;
        let before = if width > 0.0 && kept_space >= width {
            kept
        } else {
            0.0
        };
        kept = before + kept_space;
        if kept > 0.0 {
            trailing = 0.0;
        }
        if item.break_after {
            min = min.max((segment + leading - trailing - kept).max(0.0));
            (segment, kept) = (0.0, 0.0);
            leading = 0.0;
        }
    }
    min = min.max((segment + leading - trailing - kept).max(0.0));
    let line = (line - trailing).max(0.0);
    (min, max.max(line).max(min))
}

#[inline(never)]
fn plaintext_root(doc: &Document, nodes: &[NodeId], container: Option<NodeId>) -> bool {
    let root = nodes
        .first()
        .and_then(|&node| doc.links(node))
        .and_then(|links| links.parent)
        .or(container);
    matches!(
        computed_unicode_bidi(Some(doc), root),
        UnicodeBidi::Plaintext
    )
}

#[inline(never)]
fn push_node_stack(s: &mut InlineScratch, nodes: &[NodeId], text_style: StyleId) {
    s.dom_stack.extend(
        nodes
            .iter()
            .rev()
            .map(|&node| DomVisit::Enter(node, text_style, 0.0, 0.0, BaselineShift::default())),
    );
}

#[cold]
#[inline(never)]
fn push_piece_stack(
    ctx: &mut LayoutCtx<'_>,
    s: &mut InlineScratch,
    container: Option<NodeId>,
    pieces: &[Piece],
    after: bool,
    reverse: bool,
) -> Option<()> {
    let count = pieces.len();
    for step in 0..count {
        let index = if reverse { count - 1 - step } else { step };
        let piece = &pieces[index];
        if Some(piece.node) == container && piece.after == after {
            let sid = ctx.boxes.style_id_for_computed(piece.style)?;
            s.dom_stack.push(DomVisit::Piece(index as u32, sid));
        }
    }
    Some(())
}

#[cold]
#[inline(never)]
fn resolve_pending(
    s: &mut InlineScratch,
    doc: &Document,
    style: &BoxStyle,
    space: &ConstraintSpace,
    answer: &mut dyn FnMut(NodeId, &ConstraintSpace) -> Option<(f32, f32)>,
) -> Option<()> {
    let atomic_space = ConstraintSpace {
        pct_inline: None,
        available: crate::geometry::LogicalSize {
            inline: f32::INFINITY,
            ..space.available
        },
        ..space.clone()
    };
    for index in 0..s.items.len() {
        if let Item::Pending(_, owner, _, _, _) = s.items[index] {
            let node = owner?;
            let (min, max) = answer(node, &atomic_space)?;
            let break_after = doc
                .links(node)
                .and_then(|links| links.parent)
                .and_then(|parent| {
                    doc.with_computed_style(parent, |cv| {
                        extract_box_style(cv).white_space.allows_wrap()
                    })
                })
                .unwrap_or_else(|| style.white_space.allows_wrap());
            s.items[index] = super::atomic_item(&mut s.atomics_pool, min, max, break_after);
            s.refresh_item(index);
        }
    }
    Some(())
}

#[inline(never)]
fn full_widths(
    text: &mut TextContext,
    boxes: &mut BoxTree,
    doc: &Document,
    style: &BoxStyle,
    text_style: StyleId,
    nodes: &[NodeId],
    container: Option<NodeId>,
    pieces: &[Piece],
    buffer: &str,
    full: Full<'_, '_>,
) -> Option<IntrinsicSizes> {
    let Full {
        scratch,
        fragments,
        cache,
        space,
        answer,
        is_atomic,
    } = full;
    let mut s = scratch.take().unwrap_or_else(new_inline_scratch);
    s.clear_for_pass();
    s.central_baseline = style.uses_central_baseline();
    let plaintext = plaintext_root(doc, nodes, container);
    let mut ctx = LayoutCtx::new(Some(doc), boxes, text, fragments, cache);
    if !pieces.is_empty() {
        push_piece_stack(&mut ctx, &mut s, container, pieces, true, false)?;
    }
    push_node_stack(&mut s, nodes, text_style);
    if !pieces.is_empty() {
        push_piece_stack(&mut ctx, &mut s, container, pieces, false, true)?;
    }
    let mode = WritingMode::HorizontalTb;
    let quirks = doc.quirks_mode() != style::context::QuirksMode::NoQuirks;
    collect_direct_dom(
        &mut ctx, doc, 0.0, None, mode, quirks, false, is_atomic, pieces, buffer, &mut s,
    );
    shape_items(
        &mut ctx,
        &mut s,
        false,
        None,
        plaintext,
        style.direction == Direction::Rtl,
    );
    if s.items
        .iter()
        .any(|item| matches!(item, Item::Pending(_, _, _, _, _)))
    {
        if resolve_pending(&mut s, doc, style, space, answer).is_none() {
            *scratch = Some(s);
            return None;
        }
    }
    if s.items
        .iter()
        .any(|item| !matches!(item, Item::Text(_) | Item::Edge(_) | Item::Atomic(_)))
    {
        *scratch = Some(s);
        return None;
    }
    let indent = style.text_indent().resolve_or_zero(space.pct_inline);
    let wrap = style.white_space.allows_wrap();
    let (sizes, _) = measure_items(
        &s.items,
        &s.parts_pool,
        &s.atomics_pool,
        &s.edges_pool,
        &s.item_advances,
        &s.item_flags,
        &s.clone_start,
        &s.clone_end,
        &s.float_sizes,
        &s.breakable,
        indent,
        wrap,
        0.0,
    );
    *scratch = Some(s);
    Some(IntrinsicSizes {
        min_content: ceil_to_layout_unit(sizes.min_content),
        max_content: ceil_to_layout_unit(sizes.max_content),
    })
}
