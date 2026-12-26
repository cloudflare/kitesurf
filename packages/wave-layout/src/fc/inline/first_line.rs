// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Map each inline host that owns a first formatted line to the element's `::first-line` style,
//! and resolve that style for the content of the line.

use rustc_hash::FxHashMap;
use smallvec::SmallVec;
use style::properties::ComputedValues;
use style::selector_parser::PseudoElement;
use style::servo_arc::Arc as ServoArc;
use wave_dom::flat_tree::flat_parent;
use wave_dom::{Document, NodeId};

use super::inner::{style_by_id, InlineScratch, Item, Raw};
use crate::box_tree::{is_inline_level_box, BoxKind, BoxTree, StyleId, BOX_FLAG_INLINE_CONTENT};
use crate::fc::LayoutCtx;
use crate::style_extract::{extract_box_style, BoxStyle, FloatSide, PositionKind};
use crate::BoxId;

/// The `::first-line` source of a block container that lays out inline content on its first
/// formatted line.
#[derive(Clone)]
pub struct FirstLineSource {
    pub origin: NodeId,
    pub target: Option<NodeId>,
    pub style: ServoArc<ComputedValues>,
    pub pseudo_box: BoxId,
}

impl std::fmt::Debug for FirstLineSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut fields = f.debug_struct("FirstLineSource");
        fields.field("origin", &self.origin).finish_non_exhaustive()
    }
}

#[derive(Clone)]
pub(super) struct FirstLineRun {
    pub(super) origin: NodeId,
    pub(super) target: Option<NodeId>,
    pub(super) pseudo: ServoArc<ComputedValues>,
    pub(super) pseudo_style: StyleId,
    pub(super) pseudo_box: BoxId,
    pub(super) cutoff: u32,
    /// Text from this offset on is too far away to reach the first line, so it is not restyled.
    pub(super) style_limit: u32,
    pub(super) break_style: StyleId,
}

/// Bytes of text that are restyled per pixel of line width while measuring the first line, and
/// the least that is always restyled.
const MEASURED_BYTES_PER_PIXEL: f32 = 4.0;
const MIN_MEASURED_BYTES: f32 = 4096.0;

impl FirstLineRun {
    pub(super) fn new(
        origin: NodeId,
        target: Option<NodeId>,
        pseudo: ServoArc<ComputedValues>,
        pseudo_style: StyleId,
        pseudo_box: BoxId,
        break_style: StyleId,
    ) -> Self {
        Self {
            origin,
            target,
            pseudo,
            pseudo_style,
            pseudo_box,
            cutoff: u32::MAX,
            style_limit: u32::MAX,
            break_style,
        }
    }

    /// The same line, for the pass that only finds where it ends.
    pub(super) fn measuring(&self, inline: f32) -> Self {
        Self {
            style_limit: (inline * MEASURED_BYTES_PER_PIXEL).max(MIN_MEASURED_BYTES) as u32,
            ..self.clone()
        }
    }

    pub(super) fn marker_at(&self, offset: u32) -> Option<BoxId> {
        (offset < self.cutoff).then_some(self.pseudo_box)
    }
}

/// Collect the `::first-line` source for every block container that has inline content on its
/// first formatted line. A block child with its own rule stops the ancestor's search.
pub fn collect_first_line_sources(
    doc: &Document,
    boxes: &BoxTree,
) -> FxHashMap<BoxId, FirstLineSource> {
    let mut map = FxHashMap::default();
    if !doc.may_have_pseudo_rules(&PseudoElement::FirstLine) {
        return map;
    }
    let Some(root) = boxes.root() else {
        return map;
    };
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        let Some(node) = boxes.get(id) else {
            continue;
        };
        if let Some(node_id) = node.node_id {
            if let (Some(style), Some(pseudo_box)) =
                (doc.first_line_style(node_id), boxes.first_line_box(node_id))
            {
                if let Some(target_box) = first_line_target(doc, boxes, id, node_id) {
                    let target = boxes.get(target_box).and_then(|node| node.node_id);
                    map.insert(
                        target_box,
                        FirstLineSource {
                            origin: node_id,
                            target,
                            style,
                            pseudo_box,
                        },
                    );
                }
            }
        }
        let mut child = node.first_child;
        while let Some(cid) = child {
            if let Some(c) = boxes.get(cid) {
                stack.push(cid);
                child = c.next_sibling;
            } else {
                break;
            }
        }
    }
    map
}

fn is_block_container(kind: BoxKind) -> bool {
    matches!(
        kind,
        BoxKind::Block
            | BoxKind::AnonymousBlock
            | BoxKind::InlineBlock
            | BoxKind::TableCell
            | BoxKind::TableCaption
    )
}

fn in_flow(boxes: &BoxTree, id: BoxId) -> bool {
    let Some(node) = boxes.get(id) else {
        return false;
    };
    let style = boxes.style_by_id(node.style_id);
    !matches!(style.position, PositionKind::Absolute | PositionKind::Fixed)
        && style.float == FloatSide::None
}

fn has_own_first_line(boxes: &BoxTree, id: BoxId, origin: NodeId) -> bool {
    boxes
        .get(id)
        .and_then(|node| node.node_id)
        .is_some_and(|node| node != origin && boxes.first_line_box(node).is_some())
}

fn box_has_visible_content(doc: &Document, boxes: &BoxTree, id: BoxId) -> bool {
    let Some(node) = boxes.get(id) else {
        return false;
    };
    if node.is_outside_marker() {
        return false;
    }
    let style = boxes.style_by_id(node.style_id);
    match node.kind {
        BoxKind::Text => {
            let text = boxes
                .text(id, doc)
                .or_else(|| boxes.synthetic_text_of(node))
                .unwrap_or("");
            // An ASCII byte that is not whitespace is visible, so most text stops on the first
            // byte. Only a text of ASCII spaces and non-ASCII characters needs to decode.
            text.bytes().any(|b| b < 0x80 && !b.is_ascii_whitespace())
                || text.chars().any(|ch| !ch.is_whitespace())
        }
        BoxKind::Inline => {
            if node.flags & BOX_FLAG_INLINE_CONTENT != 0 || style.has_inline_edges() {
                return true;
            }
            if node
                .node_id
                .is_some_and(|id| doc.element(id).is_some_and(|el| &*el.local_name == "br"))
            {
                return true;
            }
            let mut child = node.first_child;
            while let Some(cid) = child {
                if box_has_visible_content(doc, boxes, cid) {
                    return true;
                }
                child = boxes.get(cid).and_then(|c| c.next_sibling);
            }
            false
        }
        _ => true,
    }
}

fn first_line_target(
    doc: &Document,
    boxes: &BoxTree,
    start: BoxId,
    origin: NodeId,
) -> Option<BoxId> {
    let mut current = start;
    loop {
        let node = boxes.get(current)?;
        if !is_block_container(node.kind) {
            return None;
        }
        let dom_direct = node.is_inline_dom_direct();
        let mut child = node.first_child;
        let mut next_block = None;
        let mut saw_inline = false;
        while let Some(cid) = child {
            let c = boxes.get(cid)?;
            child = c.next_sibling;
            if c.is_outside_marker() || !in_flow(boxes, cid) {
                continue;
            }
            let style = boxes.style_by_id(c.style_id);
            if is_inline_level_box(c.kind, style.display) {
                if box_has_visible_content(doc, boxes, cid) {
                    saw_inline = true;
                }
            } else if is_block_container(c.kind) && !has_own_first_line(boxes, cid, origin) {
                if !saw_inline {
                    next_block = Some(cid);
                }
                break;
            } else {
                return None;
            }
        }
        if saw_inline || dom_direct {
            return Some(current);
        }
        current = next_block?;
    }
}

fn first_line_overlay(base: &BoxStyle, line: &BoxStyle) -> BoxStyle {
    let mut style = base.clone();
    style.font_size = line.font_size;
    style.line_height = line.line_height;
    style.font_families = line.font_families.clone();
    style.generic_family = line.generic_family;
    style.font_weight = line.font_weight;
    style.font_style = line.font_style;
    style.line_break = line.line_break;
    style.border = line.border;
    style.margin = line.margin;
    style.set_rare(|rare| {
        rare.font_stretch = line.font_stretch();
        rare.letter_spacing = line.letter_spacing();
        rare.word_spacing = line.word_spacing();
        rare.tab_size = line.tab_size();
        rare.ruby_align = line.ruby_align();
        rare.ruby_overhang = line.ruby_overhang();
        rare.padding = line.padding();
    });
    style.set_font_kerning(line.font_kerning());
    style.set_font_ligatures(line.font_ligatures());
    style.set_tab_size_is_length(line.tab_size_is_length());
    style.set_visibility_hidden(line.visibility_hidden());
    style.set_ruby_under(line.ruby_under());
    let text_flags = crate::style_extract::FLAG_TEXT_TRANSFORM_UPPERCASE
        | crate::style_extract::FLAG_TEXT_TRANSFORM_LOWERCASE
        | crate::style_extract::FLAG_TEXT_TRANSFORM_CAPITALIZE;
    style.flags = (style.flags & !text_flags) | (line.flags & text_flags);
    style
}

fn element_of(doc: &Document, node: NodeId) -> Option<NodeId> {
    if doc.element(node).is_some() {
        Some(node)
    } else {
        flat_parent(doc, node).filter(|&parent| doc.element(parent).is_some())
    }
}

fn reparented_style(
    doc: &Document,
    line: &FirstLineRun,
    element: NodeId,
    cache: &mut FxHashMap<NodeId, ServoArc<ComputedValues>>,
) -> Option<ServoArc<ComputedValues>> {
    let known = |node: NodeId, cache: &FxHashMap<NodeId, ServoArc<ComputedValues>>| {
        if node == line.origin || Some(node) == line.target {
            return Some(line.pseudo.clone());
        }
        cache.get(&node).cloned()
    };
    let mut pending: SmallVec<[NodeId; 8]> = SmallVec::new();
    let mut current = element;
    let mut style = loop {
        if let Some(style) = known(current, cache) {
            break style;
        }
        pending.push(current);
        current = flat_parent(doc, current)?;
    };
    while let Some(node) = pending.pop() {
        let layout_parent = doc.computed_style(current);
        style = doc.style_with_parent(node, &style, layout_parent.as_ref())?;
        cache.insert(node, style.clone());
        current = node;
    }
    Some(style)
}

#[inline]
pub(super) fn first_line_style_at(
    ctx: &LayoutCtx<'_>,
    s: &mut InlineScratch,
    node: Option<NodeId>,
    original: StyleId,
    offset: u32,
) -> StyleId {
    let Some(line) = s.first_line.as_ref() else {
        return original;
    };
    if offset >= line.cutoff.min(line.style_limit) {
        return original;
    }
    first_line_style_for(ctx, s, node, original)
}

/// The style of one element on the first formatted line. Outlined: a document without a
/// `::first-line` rule only runs the two tests above at each node.
#[cold]
#[inline(never)]
fn first_line_style_for(
    ctx: &LayoutCtx<'_>,
    s: &mut InlineScratch,
    node: Option<NodeId>,
    original: StyleId,
) -> StyleId {
    let Some(doc) = ctx.doc else {
        return original;
    };
    let Some(line) = s.first_line.as_ref() else {
        return original;
    };
    let Some(node) = node else {
        return original;
    };
    let Some(element) = element_of(doc, node) else {
        return original;
    };
    if let Some(style) = s.first_line_styles.get(&element) {
        return *style;
    }
    let line_style = if element == line.origin || Some(element) == line.target {
        style_by_id(ctx.boxes, &s.dom_styles, line.pseudo_style).clone()
    } else {
        let Some(cv) = reparented_style(doc, line, element, &mut s.first_line_computed) else {
            return original;
        };
        extract_box_style(&cv)
    };
    let base = style_by_id(ctx.boxes, &s.dom_styles, original);
    let effective = first_line_overlay(base, &line_style);
    let id = s.push_dom_style(ctx.boxes, effective);
    s.first_line_styles.insert(element, id);
    id
}

#[inline]
pub(super) fn first_line_marker(s: &InlineScratch, offset: u32) -> Option<BoxId> {
    s.first_line.as_ref()?.marker_at(offset)
}

#[inline]
pub(super) fn first_line_break_before(s: &mut InlineScratch, offset: u32) {
    let Some(line) = s.first_line.as_ref() else {
        return;
    };
    if line.cutoff == u32::MAX || offset < line.cutoff || s.first_line_break_inserted {
        return;
    }
    let style = line.break_style;
    s.first_line_break_inserted = true;
    s.raw.push(Raw::FirstLineBreak(style));
}

#[inline]
pub(super) fn first_line_note_break(s: &mut InlineScratch, offset: u32) {
    let Some(line) = s.first_line.as_ref() else {
        return;
    };
    if line.cutoff != u32::MAX && offset >= line.cutoff {
        s.first_line_break_inserted = true;
    }
}

pub(super) fn first_line_cutoff(s: &InlineScratch, start: usize, end: usize) -> u32 {
    let mut end_offset = 0u32;
    for item in s.items.get(start..end).unwrap_or(&[]) {
        match item {
            Item::Text(text) => {
                for part in text.parts(&s.parts_pool) {
                    if !part.bidi_only && !part.soft_hyphen {
                        end_offset =
                            end_offset.max(part.text_base.saturating_add(part.run.source_end));
                    }
                }
            }
            Item::Atomic(index) => {
                if let Some(atom) = s.atomics_pool.get(*index as usize) {
                    end_offset = end_offset.max(atom.bidi_offset + 1);
                }
            }
            _ => {}
        }
    }
    // A line that breaks at a soft hyphen also has the character that allowed the break.
    let rest = s.collapsed_buf.get(end_offset as usize..);
    let ends_at_hyphen = rest.is_some_and(|rest| rest.starts_with('\u{ad}'));
    end_offset + if ends_at_hyphen { 2 } else { 0 }
}

#[inline]
pub(super) fn split_first_line_text(
    s: &mut InlineScratch,
    original_style: StyleId,
    push_start: usize,
) {
    let Some(line) = s.first_line.as_ref() else {
        return;
    };
    let cutoff = line.cutoff as usize;
    if cutoff <= push_start || cutoff >= s.collapsed_buf.len() {
        return;
    }
    split_first_line_text_at(s, original_style, cutoff);
}

/// Split the text item the cutoff falls in. Outlined: it runs once per first formatted line.
#[cold]
#[inline(never)]
fn split_first_line_text_at(s: &mut InlineScratch, original_style: StyleId, cutoff: usize) {
    let Some(line) = s.first_line.as_ref() else {
        return;
    };
    let Some(Raw::Text(text)) = s.raw.last().copied() else {
        return;
    };
    let start = text.start as usize;
    let end = start.saturating_add(text.len as usize);
    if !(start < cutoff && cutoff < end) {
        return;
    }
    let (pseudo_box, break_style) = (line.pseudo_box, line.break_style);
    let mut left = text;
    left.len = u32::try_from(cutoff - start).unwrap_or(u32::MAX);
    left.first_line = Some(pseudo_box);
    let mut right = text;
    right.start = u32::try_from(cutoff).unwrap_or(u32::MAX);
    right.len = u32::try_from(end - cutoff).unwrap_or(u32::MAX);
    right.style_id = original_style;
    right.first_line = None;
    let first = s
        .generated_texts
        .partition_point(|&(at, _)| at < text.start);
    let found = s.generated_texts.get(first).copied();
    if let Some((at, box_id)) = found {
        if at == text.start {
            let index = s
                .generated_texts
                .partition_point(|&(at, _)| at <= right.start);
            s.generated_texts.insert(index, (right.start, box_id));
        }
    }
    s.cut_source_offset(text.start, right.start);
    if let Some(last) = s.raw.last_mut() {
        *last = Raw::Text(left);
    }
    if !s.first_line_break_inserted {
        s.first_line_break_inserted = true;
        s.raw.push(Raw::FirstLineBreak(break_style));
    }
    s.raw.push(Raw::Text(right));
}
