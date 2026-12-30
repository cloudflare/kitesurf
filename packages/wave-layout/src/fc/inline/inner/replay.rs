// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Replay of unchanged inline fragments.

use crate::{BoxId, FragmentId};
use crate::box_tree::BoxKind;
use crate::context::{ConstraintSpace, ExclusionSpace};
use crate::fc::block::logical_place;
use crate::fc::LayoutCtx;
use crate::fragment::{FragmentInit, FragmentPayload};
use crate::geometry::{Direction, PhysicalRect, PhysicalSize, WritingMode};
use crate::style_extract::{BoxStyle, DisplayMode, extract_box_style, FloatSide, PositionKind};
use smallvec::SmallVec;
use super::{Edges, FIT_SLACK, is_bidi_control_char, NodeId, oof};
use super::collect::is_element;
use super::shape::is_collapsible_space;
use wave_dom::flat_tree::for_each_flat_child;
use wave_dom::NodeKind;
use wave_text::bidi_segment::WhiteSpaceMode;

#[derive(Clone, Copy)]
pub(super) struct ReplayInline<'a> {
    pub(super) style: &'a BoxStyle,
    pub(super) space: &'a ConstraintSpace,
    pub(super) exclusions: &'a ExclusionSpace,
    pub(super) mode: WritingMode,
    pub(super) direction: Direction,
    pub(super) inline: f32,
    pub(super) pb_inline: f32,
    pub(super) is_root_box: bool,
    pub(super) definite_block: Option<f32>,
    pub(super) establishes_bfc: bool,
    pub(super) edges: &'a Edges,
}
/// Lay out a text from the sizes that freeing its block recorded, without shaping it.
#[inline(never)]
pub(super) fn replay_inline(
    ctx: &mut LayoutCtx<'_>,
    box_id: BoxId,
    node_id: Option<NodeId>,
    input: ReplayInline<'_>,
) -> Option<FragmentId> {
    let ReplayInline {
        style,
        space,
        exclusions,
        mode,
        direction,
        inline,
        pb_inline,
        is_root_box,
        definite_block,
        establishes_bfc,
        edges,
    } = input;
    let record = crate::fc::text_sizes::lookup(&ctx.text_sizes, box_id)?;
    if !record.first_baseline.is_finite() {
        return None;
    }
    if ctx.columns_depth > 0
        || ctx.column_trial.is_some()
        || mode.is_vertical()
        || style.writing_mode.is_vertical()
    {
        return None;
    }
    if ctx.doc.is_none()
        || space.quirks_mode
        || ctx
            .doc
            .is_some_and(|doc| doc.quirks_mode() != style::context::QuirksMode::NoQuirks)
    {
        return None;
    }
    if style.line_clamp().is_some()
        || style.anchor_rare().is_some()
        || ctx.first_line_sources.contains_key(&box_id)
    {
        return None;
    }
    let (trim_start, trim_end) = crate::fc::text_box::asks(style, space);
    if trim_start
        || trim_end
        || !style.height.is_auto()
        || !style.min_height().is_auto()
        || !style.max_height().is_auto()
    {
        return None;
    }
    if style.has_size_containment()
        || style
            .aspect_ratio()
            .is_some_and(|ratio| ratio.is_finite() && ratio > 0.0)
    {
        return None;
    }
    if space.used_block.is_some()
        || definite_block.is_some()
        || space.span_inline.is_some()
        || space.fragmentainer_block_size.is_some()
    {
        return None;
    }
    let border_inline = inline + pb_inline;
    if (record.border_width - border_inline).abs() > FIT_SLACK {
        return None;
    }
    let border_block = record.height;
    let block_origin = if establishes_bfc {
        0.0
    } else {
        space.fragmentainer_offset + edges.logical.block_start
    };
    let inline_origin = if establishes_bfc {
        0.0
    } else {
        space.bfc_inline_offset + edges.logical.inline_start
    };
    let own_band = (inline_origin, inline_origin + inline);
    let band = exclusions.available_band(block_origin, border_block, own_band);
    if band.0 > own_band.0 + FIT_SLACK || band.1 < own_band.1 - FIT_SLACK {
        return None;
    }
    let mut texts = ReplayTexts::default();
    let root = ctx.boxes.get(box_id).copied()?;
    if root.kind == BoxKind::Text {
        if let Some(node) = root.node_id {
            let is_blank = !has_text_content(ctx.box_text(box_id), style.white_space);
            texts.push_text(node, is_blank);
        } else if record.text_count != 0 {
            return None;
        }
    } else if root.is_inline_dom_direct() {
        let root_space = ctx.boxes.style_by_id(root.style_id).white_space;
        let doc = ctx.doc?;
        replay_dom_nodes(doc, node_id?, root_space, &mut texts)?;
    } else {
        replay_box_nodes(ctx, box_id, &mut texts)?;
    }
    let seen = texts.into_seen(record.text_count)?;
    let mut rect = PhysicalRect {
        x: 0.0,
        y: 0.0,
        width: border_inline,
        height: border_block,
    };
    if is_root_box {
        let placed = logical_place(
            PhysicalSize {
                width: space.available.inline,
                height: space.available.block,
            },
            (0.0, 0.0),
            mode,
            direction,
            edges.margin_logical.inline_start,
            edges.margin_logical.block_start,
            border_inline,
            border_block,
        );
        rect.x = placed.x;
        rect.y = placed.y;
    }
    let baseline = |value: f32| (!value.is_nan()).then_some(value);
    let border = PhysicalRect {
        x: 0.0,
        y: 0.0,
        width: border_inline,
        height: border_block,
    };
    let stacking = ctx.creates_stacking_context(box_id);
    let fragment = ctx.fragments.alloc_fragment(
        FragmentInit::new(box_id, node_id, rect)
            .padding(edges.padding)
            .border(edges.border)
            .margin(edges.margin)
            .scroll_overflow(PhysicalSize {
                width: border_inline,
                height: border_block,
            })
            .baselines(
                baseline(record.first_baseline),
                baseline(record.last_baseline),
            )
            .z_index(style.z_index())
            .stacking_context(stacking)
            .positioned(style.position != PositionKind::Static)
            .float(matches!(style.float, FloatSide::Left | FloatSide::Right) && !oof(style))
            .ink_overflow(border)
            .clips_overflow(
                crate::fc::clips_own_overflow(ctx, box_id, style) || style.clips_paint_contain(),
            )
            .payload(FragmentPayload::EvictedInline {
                line_count: record.line_count,
            }),
    );
    if let Some(fragment) = ctx.fragments.get_mut(fragment) {
        fragment.set_evicted_text_count(record.text_count);
    }
    let (start, len) = (record.piece_start as usize, record.piece_len as usize);
    let end = start
        .saturating_add(len)
        .min(ctx.fragments.pending_inline_pieces.len());
    for index in start..end {
        let piece = ctx.fragments.pending_inline_pieces[index];
        let piece_id = ctx.fragments.alloc_fragment(FragmentInit::new(
            box_id,
            Some(piece.node_id),
            piece.rect,
        ));
        if let Some(piece_fragment) = ctx.fragments.get_mut(piece_id) {
            piece_fragment.parent = Some(fragment);
        }
        ctx.fragments.marks_above(piece_id);
    }
    if start < end {
        ctx.fragments.mark_stand_in_parent(fragment);
    }
    if space.keep_inline_band.0 > f32::NEG_INFINITY {
        ctx.fragments
            .keep_evicted_layout(fragment, space, border_block - edges.logical.block_end);
    }
    if ctx.boxes.has_ruby() {
        ctx.fragments.set_inline_bottom_gap(fragment, 0.0);
    }
    for node in seen {
        ctx.fragments.register_inline_node(node, fragment);
    }
    Some(fragment)
}

/// The nodes of an inline root that is laid out from its sizes. A space between two elements can
/// be a part of a line or collapse, and only the number of texts in the old layout tells which.
#[derive(Default)]
struct ReplayTexts {
    seen: SmallVec<[NodeId; 8]>,
    blank: SmallVec<[NodeId; 8]>,
    shown: u32,
}

impl ReplayTexts {
    fn push_text(&mut self, node: NodeId, is_blank: bool) {
        if is_blank {
            self.blank.push(node);
            return;
        }
        self.seen.push(node);
        self.shown += 1;
    }

    /// Every node that shows up in the text, or `None` if only some of the blank ones do.
    fn into_seen(mut self, text_count: u32) -> Option<SmallVec<[NodeId; 8]>> {
        if self.blank.is_empty() {
            return Some(self.seen);
        }
        if text_count == 0 {
            return None;
        }
        if text_count == self.shown + self.blank.len() as u32 {
            self.seen.extend(self.blank);
            return Some(self.seen);
        }
        (text_count == self.shown).then_some(self.seen)
    }
}

fn has_text_content(text: &str, white_space: WhiteSpaceMode) -> bool {
    text.chars()
        .any(|c| !is_collapsible_space(c) && !is_bidi_control_char(c))
        || (!white_space.collapses_spaces() && text.chars().any(|c| !is_bidi_control_char(c)))
}

fn replay_box_nodes(ctx: &mut LayoutCtx<'_>, box_id: BoxId, texts: &mut ReplayTexts) -> Option<()> {
    let mut stack: SmallVec<[BoxId; 8]> = ctx.boxes.children(box_id).collect();
    while let Some(id) = stack.pop() {
        let node = ctx.boxes.get(id).copied()?;
        let style = ctx.boxes.style_by_id(node.style_id);
        if ctx.boxes.split_block_node(id).is_some()
            || ctx.boxes.made_by(id).is_some_and(|p| {
                p.is_first_letter() || p == style::selector_parser::PseudoElement::FirstLine
            })
            || node
                .node_id
                .is_some_and(|n| ctx.boxes.first_line_box(n).is_some())
        {
            return None;
        }
        match node.kind {
            BoxKind::Text => {
                if let Some(nid) = node.node_id {
                    let is_blank = !has_text_content(ctx.box_text(id), style.white_space);
                    texts.push_text(nid, is_blank);
                }
            }
            BoxKind::Inline => {
                if matches!(
                    style.position,
                    PositionKind::Sticky | PositionKind::Absolute | PositionKind::Fixed
                ) || style.float != FloatSide::None
                    || style.display.is_ruby_part()
                    || style.display == DisplayMode::BlockRuby
                {
                    return None;
                }
                if node.node_id.is_some_and(|n| is_element(ctx, Some(n), "br")) {
                    texts.seen.extend(node.node_id);
                    continue;
                }
                if node
                    .node_id
                    .is_some_and(|n| is_element(ctx, Some(n), "wbr"))
                {
                    continue;
                }
                if let Some(nid) = node.node_id {
                    texts.seen.push(nid);
                }
                stack.extend(ctx.boxes.children(id));
            }
            _ => return None,
        }
    }
    Some(())
}

fn replay_dom_nodes(
    doc: &wave_dom::Document,
    root: NodeId,
    white_space: WhiteSpaceMode,
    texts: &mut ReplayTexts,
) -> Option<()> {
    let mut stack: SmallVec<[(NodeId, WhiteSpaceMode); 8]> = SmallVec::new();
    for_each_flat_child(doc, root, |child| stack.push((child, white_space)));
    while let Some((nid, white_space)) = stack.pop() {
        let links = doc.links(nid)?;
        match links.kind {
            NodeKind::Text => {
                let text = doc.text(nid).filter(|text| !text.is_empty());
                let Some(text) = text else { continue };
                texts.push_text(nid, !has_text_content(text, white_space));
            }
            NodeKind::Element => {
                let el = doc.element(nid)?;
                let tag = &**doc.tag_name(el);
                if tag == "wbr" {
                    continue;
                }
                if tag == "br" {
                    texts.seen.push(nid);
                    continue;
                }
                let style = doc.with_computed_style(nid, extract_box_style)?;
                if style.display == DisplayMode::None
                    || crate::box_builder::is_unused_embed(doc, nid, el)
                {
                    continue;
                }
                if style.display != DisplayMode::Inline
                    || style.position != PositionKind::Static
                    || style.float != FloatSide::None
                {
                    return None;
                }
                texts.seen.push(nid);
                for_each_flat_child(doc, nid, |child| stack.push((child, style.white_space)));
            }
            NodeKind::Comment | NodeKind::DocumentType | NodeKind::ProcessingInstruction => {}
            NodeKind::Document | NodeKind::ShadowRoot => return None,
        }
    }
    Some(())
}
