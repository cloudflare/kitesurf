// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! What is in a block besides blocks that the sweep lays out: lines, floats, and islands.

use style::selector_parser::PseudoElement;
use wave_dom::{NodeId, NodeKind};
use wave_text::bidi_segment::WhiteSpaceMode;

use super::flat;
use super::floats::MarginBox;
use super::flow::{
    resolve, Ending, Strut, FRAME_END_TAKEN, FRAME_FLAT, FRAME_HAS_BLOCKS, FRAME_MARKER,
    FRAME_PLACED, FRAME_SOLID, FRAME_TOP_OPEN,
};
use super::island::{Island, Reason};
use super::kept::Ask;
use super::lines::{AtomicRange, ExclusionRange};
use super::record::{BlockRecord, ParagraphRecord, RECORD_CUT, RECORD_ISLAND};
use super::replaced;
use super::styles::{
    block_key, inline_key, is_special, Role, STYLE_BIDI, STYLE_CLEARS, STYLE_FIRST,
};
use super::walk::{Sweep, Top};
use crate::box_tree::BoxKind;
use crate::context::{overlaps_band, ConstraintSpace};
use crate::fc::block::{bound_content, logical_inline_extent, resolve_edges};
use crate::fc::inline::{AtomicLayout, AtomicPos, AtomicSpec, LineOof, Piece, Pieces};
use crate::geometry::Direction;
use crate::style_extract::{DisplayMode, FloatSide, PositionKind};
use crate::BoxId;

/// How many inline elements may be open around a block inside one.
const MAX_SPLIT_DEPTH: usize = 8;

/// Lines between two blocks, or all that a block holds.
struct Run {
    first: Option<NodeId>,
    /// The first sibling behind the lines.
    next: Option<NodeId>,
    has_content: bool,
    /// Whether floats and out-of-flow boxes stay in the line, as they do behind text.
    joins: bool,
    /// The first of those that would not, which only matters beside blocks.
    split: Option<NodeId>,
    /// A block in an inline element splits the lines.
    has_block: bool,
    /// The block inside an inline element where the lines end.
    split_at: Option<NodeId>,
    has_float: bool,
    /// Why the old engine has to lay out the lines.
    obstacle: Option<Reason>,
    /// Out-of-flow boxes in the run, in document order.
    positioned: Vec<NodeId>,
    /// Generated text pieces of the lines, in document order.
    pieces: Vec<Piece>,
    /// A child of the run needs the flat tree.
    flat: bool,
    /// Atomic boxes in the run that the line breaker places, in document order.
    atomics: Vec<(NodeId, u32)>,
}

fn is_blank(text: &str, white_space: WhiteSpaceMode) -> bool {
    let keeps_newlines = white_space.preserves_newlines();
    let mut bytes = text.bytes();
    white_space.collapses_spaces()
        && bytes.all(|byte| match byte {
            b' ' | b'\t' | 0x0C => true,
            b'\n' | b'\r' => !keeps_newlines,
            _ => false,
        })
}

impl Sweep<'_, '_> {
    /// The inline elements around `node` up to `container`, outermost first, when they may be
    /// split by a block. `Err` refuses the run.
    fn split_chain(
        &mut self,
        container: NodeId,
        node: NodeId,
        style: u32,
    ) -> Result<Vec<NodeId>, ()> {
        let (mode, dir) = {
            let own = &self.styles.get(style).style;
            (own.writing_mode, own.direction)
        };
        let doc = self.doc;
        let mut chain = Vec::new();
        let mut at = doc.links(node).and_then(|links| links.parent);
        while let Some(parent) = at {
            if parent == container {
                break;
            }
            let el = doc.element(parent).ok_or(())?;
            let id = self.styles.of(el).ok_or(())?;
            match self.styles.get(id).role {
                Role::Contents => {}
                Role::Inline => {
                    if chain.len() >= MAX_SPLIT_DEPTH {
                        return Err(());
                    }
                    let bad = {
                        let own = &self.styles.get(id).style;
                        own.position != PositionKind::Static
                            || own.z_index.is_some()
                            || own.opacity != 1.0
                            || own.has_transform()
                            || own.has_will_change_stacking()
                            || own.is_multicol()
                            || own.writing_mode != mode
                            || own.direction != dir
                    };
                    if bad
                        || self.styles.has_first_styles(parent)
                        || self
                            .styles
                            .pseudo_of(id, parent, PseudoElement::Before)
                            .is_some()
                        || self
                            .styles
                            .pseudo_of(id, parent, PseudoElement::After)
                            .is_some()
                    {
                        return Err(());
                    }
                    chain.push(parent);
                }
                _ => return Err(()),
            }
            at = doc.links(parent).and_then(|links| links.parent);
        }
        chain.reverse();
        Ok(chain)
    }

    /// `Some(true)` for a block inside open inline elements, `Some(false)` for one outside them,
    /// and `None` when the inline chain cannot be split.
    fn block_inside_inline(&mut self, container: NodeId, node: NodeId, style: u32) -> Option<bool> {
        let Some(el) = self.doc.element(node) else {
            return Some(false);
        };
        let Some(id) = self.styles.of(el) else {
            return Some(false);
        };
        if self.styles.get(id).role != Role::Block {
            return Some(false);
        }
        self.split_chain(container, node, style)
            .map(|chain| !chain.is_empty())
            .ok()
    }

    /// Whether `run` ends at or starts inside a split inline, and the first node of its old box.
    fn split_run_info(
        &mut self,
        container: NodeId,
        run: &Run,
        style: u32,
    ) -> Result<Option<Option<NodeId>>, ()> {
        if let Some(block) = run.split_at {
            let chain = self.split_chain(container, block, style)?;
            return Ok((!chain.is_empty()).then_some(run.first));
        }
        let Some(first) = run.first else {
            return Ok(None);
        };
        let chain = self.split_chain(container, first, style)?;
        Ok(chain.first().copied().map(Some))
    }

    /// What a split run may hold: nothing the old anonymous block cannot lay out on its own.
    fn split_allowed(&self, run: &Run) -> bool {
        run.split.is_none()
            && !run.has_float
            && run.positioned.is_empty()
            && run.atomics.is_empty()
            && run.pieces.is_empty()
            && run.obstacle.is_none()
            && !run.flat
    }

    /// The old anonymous block that holds this piece of a split inline, when it has one.
    fn split_wrapper(&self, container: NodeId, run: &Run, first: NodeId) -> Option<BoxId> {
        let layout = self.islands.layout;
        let boxes = layout.boxes;
        let container_box = layout.box_id(container)?;
        let outer_split = run.split_at.and_then(|block| {
            let mut outer = layout.box_id(block)?;
            for _ in 0..64 {
                let found = boxes.get(outer)?;
                if found.parent == Some(container_box) {
                    return Some(outer);
                }
                outer = found.parent?;
            }
            None
        });
        if run.split_at.is_some() && outer_split.is_none() {
            return None;
        }
        for index in 0..boxes.len() {
            let Some(id) = BoxId::from_index(index as u32) else {
                continue;
            };
            let Some(node) = boxes.get(id) else {
                continue;
            };
            if node.node_id != Some(first) {
                continue;
            }
            let mut at = id;
            let mut wrapper = None;
            for _ in 0..64 {
                let Some(cur) = boxes.get(at) else { break };
                let Some(parent) = cur.parent else { break };
                if parent == container_box {
                    wrapper = Some(at);
                    break;
                }
                at = parent;
            }
            let Some(w) = wrapper else { continue };
            let Some(wnode) = boxes.get(w) else { continue };
            if wnode.kind != BoxKind::AnonymousBlock {
                continue;
            }
            let Some(start) = wnode.first_child.and_then(|child| boxes.get(child)) else {
                continue;
            };
            if start.node_id != Some(first) {
                continue;
            }
            let fits = if let Some(outer) = outer_split {
                if outer == w {
                    false
                } else {
                    let mut at = wnode.next_sibling;
                    let mut before = false;
                    while let Some(sibling) = at {
                        if sibling == outer {
                            before = true;
                            break;
                        }
                        at = boxes.get(sibling)?.next_sibling;
                    }
                    before
                }
            } else {
                let mut prev = None;
                let mut before_w = None;
                for child in boxes.children(container_box) {
                    if child == w {
                        before_w = prev;
                        break;
                    }
                    prev = Some(child);
                }
                before_w.is_some_and(|p| boxes.split_block_node(p) == Some(first))
            };
            if fits {
                return Some(w);
            }
        }
        None
    }

    /// The lines from `first` on, and `is_generated` if text of the block itself comes before it.
    pub(super) fn lines(&mut self, index: usize, first: Option<NodeId>, is_generated: bool) {
        let container = self.state.frames[index].node;
        let run = self.scan(index, first, is_generated);
        self.state.frames[index].next = run.next;
        if run.has_content {
            self.open_wrap = None;
        }
        if run.has_block {
            self.place_atomic_islands(&run.atomics);
            self.cut(index);
            return;
        }
        if !run.has_content {
            let style = self.state.frames[index].style;
            if let Some(next) = run.next {
                match self.block_inside_inline(container, next, style) {
                    Some(true) => self.split_block = Some(next),
                    Some(false) => {}
                    None => {
                        self.cut(index);
                        return;
                    }
                }
            }
            return;
        }
        let frame_style = self.state.frames[index].style;
        let split = self.split_run_info(container, &run, frame_style);
        let split = match split {
            Ok(split) => split,
            Err(()) => {
                self.place_atomic_islands(&run.atomics);
                self.cut(index);
                return;
            }
        };
        if split.is_some() && !self.split_allowed(&run) {
            self.place_atomic_islands(&run.atomics);
            self.cut(index);
            return;
        }
        if split.is_some() {
            let mut block = run.split_at;
            if block.is_none() {
                if let Some(next) = run.next {
                    match self.block_inside_inline(container, next, frame_style) {
                        Some(true) => block = Some(next),
                        Some(false) => {}
                        None => {
                            self.place_atomic_islands(&run.atomics);
                            self.cut(index);
                            return;
                        }
                    }
                }
            }
            if let Some(block) = block {
                self.split_block = Some(block);
            }
        }
        let is_all = run.next.is_none()
            && !self.state.frames[index].has(FRAME_HAS_BLOCKS)
            && !(self.depth != 0
                && matches!(
                    self.styles
                        .pseudo_of(frame_style, container, PseudoElement::After),
                    Some(Role::Block | Role::Island)
                ));
        let mut why = if split.is_some() {
            Some(Reason::Split)
        } else if run.has_float {
            Some(Reason::FloatInText)
        } else if !is_all && !run.positioned.is_empty() {
            // Beside blocks the old engine puts these boxes into the block flow, not into a line.
            Some(Reason::Positioned)
        } else {
            run.obstacle.or_else(|| self.line_obstacle(index))
        };
        let mut placed = Vec::new();
        let mut mark = None;
        if !run.atomics.is_empty() && why.is_none() {
            let parent = self.state.frames[index].record;
            let width = self.state.frames[index].used.width;
            let height = self.state.frames[index].used.height;
            mark = Some(self.records.mark());
            let style = self.state.frames[index].style;
            match self.inline_atomics(&run.atomics, parent, width, height, style) {
                Ok(list) => placed = list,
                Err(_) => {
                    if let Some(mark) = mark.take() {
                        self.records.rollback(mark);
                    }
                    self.place_atomic_islands(&run.atomics);
                    why = Some(Reason::Atomic("inline-block"));
                }
            }
        } else if !run.atomics.is_empty() {
            self.place_atomic_islands(&run.atomics);
        }
        if why.is_none() && self.text_lines(index, &run, is_all, first, &placed) {
            return;
        }
        if !placed.is_empty() {
            if let Some(mark) = mark.take() {
                self.records.rollback(mark);
            }
            self.place_atomic_islands(&run.atomics);
        }
        let why = why.unwrap_or(Reason::Generated);
        let old = if let Some(first) = split {
            let Some(first) = first else {
                return;
            };
            if self.split_wrapper(container, &run, first).is_none() {
                return;
            }
            if self.depth != 0 {
                let Some(old) = self.live_lines(index, Some(first), is_all, why) else {
                    self.split_block = None;
                    self.cut_for(index, why);
                    return;
                };
                old
            } else {
                self.islands.run(container, Some(first), why)
            }
        } else if self.depth != 0 {
            let Some(old) = self.live_lines(index, run.first, is_all, why) else {
                if run.has_float || why == Reason::Floated {
                    self.cut_float_context(index, why);
                } else {
                    self.cut_for(index, why);
                }
                return;
            };
            old
        } else if is_all {
            self.islands.block(container, why)
        } else {
            self.islands.run(container, run.first, why)
        };
        let used = &self.state.frames[index].used;
        let edges = if is_all { used.edges_y } else { 0.0 };
        let height = old.rect.height - edges;
        if is_all {
            self.state.frames[index].old_height = Some(old.rect.height);
        }
        if run.has_float {
            if let Some(floats) = self.floats_of_mut(index) {
                floats.note_old();
            }
        }
        if height <= 0.0 {
            return;
        }
        let placed = self.place_lines(index);
        let frame = &mut self.state.frames[index];
        let y = frame.used.edge_top + placed;
        let origin = if is_all { 0.0 } else { y };
        frame.cursor = placed + height;
        frame.note_baselines(origin + old.first_baseline, origin + old.last_baseline);
        frame.note_reach(y, y + height);
        let paragraph = self.records.paragraphs.push(ParagraphRecord {
            block: frame.record,
            first: run.first.unwrap_or(container),
            lines: 0,
            y,
            height,
            first_baseline: old.first_baseline,
            last_top: 0.0,
            last_ascent: old.last_baseline,
            widths: [frame.used.width; 2],
        });
        self.position_run(&run, paragraph, &[]);
    }

    /// Whether an inline-level box can be laid out as an atomic item of the lines.
    fn atomic_candidate(&mut self, node: NodeId, style: Option<u32>) -> bool {
        let Some(style_id) = style else {
            return false;
        };
        let Some(el) = self.doc.element(node) else {
            return false;
        };
        let own = &self.styles.get(style_id).style;
        if self.styles.get(style_id).flags & STYLE_FIRST != 0 {
            return false;
        }
        let replaced = replaced::is_replaced(self.doc, node, own);
        let button = el.ns.is_html() && &*el.local_name == "button";
        if is_special(el) && !replaced && !button {
            return false;
        }
        let display_ok = if replaced {
            matches!(
                own.display,
                DisplayMode::Inline
                    | DisplayMode::InlineBlock
                    | DisplayMode::InlineFlex
                    | DisplayMode::InlineGrid
                    | DisplayMode::InlineTable
            )
        } else if button {
            own.display == DisplayMode::InlineBlock
        } else {
            matches!(
                own.display,
                DisplayMode::InlineBlock
                    | DisplayMode::InlineFlex
                    | DisplayMode::InlineGrid
                    | DisplayMode::InlineTable
            )
        };
        display_ok
            && (replaced || own.width.is_auto() || own.width.resolve(Some(0.0)).is_some())
            && !own.writing_mode.is_vertical()
            && matches!(own.position, PositionKind::Static | PositionKind::Relative)
    }

    fn inline_atomic_candidate(&mut self, node: NodeId, style: Option<u32>, run: &mut Run) {
        if self.atomic_candidate(node, style) {
            if let Some(style_id) = style {
                run.atomics.push((node, style_id));
                return;
            }
        }
        let el = self.doc.element(node);
        let display = style.map(|id| self.styles.get(id).style.display);
        run.obstacle = run
            .obstacle
            .or(Some(Reason::Atomic(inline_key(el, display))));
        self.inline_block(node, style);
    }

    fn place_atomic_islands(&mut self, atomics: &[(NodeId, u32)]) {
        for &(node, style) in atomics {
            self.inline_block(node, Some(style));
        }
    }

    /// Record the out-of-flow boxes of a run until their containing block has its size.
    fn position_run(&mut self, run: &Run, paragraph: u32, oofs: &[LineOof]) {
        for &node in &run.positioned {
            let Some(el) = self.doc.element(node) else {
                continue;
            };
            let Some(style) = self.styles.of(el) else {
                continue;
            };
            let line = oofs
                .iter()
                .find(|entry| entry.node == node)
                .map(|entry| (entry.line, entry.offset, entry.position));
            self.position_box(node, style, paragraph, line);
        }
    }

    pub(super) fn position_box(
        &mut self,
        node: NodeId,
        style: u32,
        paragraph: u32,
        line: Option<(u32, f32, crate::context::OofStaticPosition)>,
    ) {
        self.note_positioned(node, style, paragraph, line);
    }

    /// What keeps the sweep from laying out lines in a block, whatever they hold.
    fn line_obstacle(&self, index: usize) -> Option<Reason> {
        let frame = &self.state.frames[index];
        let is_plain = self.styles.get(frame.style).flags & STYLE_BIDI == 0;
        if !is_plain
            || self
                .state
                .frames
                .iter()
                .any(|frame| self.styles.get(frame.style).flags & STYLE_FIRST != 0)
        {
            return Some(Reason::Lines);
        }
        self.floats_of(index)
            .is_some_and(|floats| floats.has_old())
            .then_some(Reason::Floated)
    }

    /// Take the generated text piece of `node`'s `::before` or `::after` for the lines.
    fn add_piece(
        &mut self,
        node: NodeId,
        style: u32,
        before: bool,
        pieces: &mut Vec<Piece>,
    ) -> bool {
        let Some(piece) = self.styles.piece(style, node, before) else {
            return false;
        };
        let Some(text_style) = self.styles.generated_style(piece.style) else {
            return false;
        };
        if text_style.display != DisplayMode::Inline {
            return false;
        }
        if piece.reads_counter {
            let start = piece.start as usize;
            let end = piece.end as usize;
            self.records.counter_pieces.insert(
                node,
                before,
                &self.styles.generated_buffer()[start..end],
            );
        }
        self.finder.note_style(piece.address, text_style);
        pieces.push(Piece {
            node,
            after: !before,
            start: piece.start,
            end: piece.end,
            style: piece.address,
        });
        true
    }

    /// The line of a block's inline `::after` behind its blocks, in a paragraph of its own.
    pub(super) fn end_lines(&mut self, index: usize) -> bool {
        let container = self.state.frames[index].node;
        let mut run = Run {
            first: None,
            next: None,
            has_content: true,
            joins: false,
            split: None,
            has_block: false,
            split_at: None,
            has_float: false,
            obstacle: None,
            positioned: Vec::new(),
            pieces: Vec::new(),
            flat: false,
            atomics: Vec::new(),
        };
        let style = self.state.frames[index].style;
        if !self.add_piece(container, style, false, &mut run.pieces) {
            return false;
        }
        self.text_lines(index, &run, false, None, &[])
    }

    /// Lines of an anonymous block item, from its first text node up to `next`.
    pub(super) fn anonymous_lines(
        &mut self,
        index: usize,
        first: NodeId,
        next: Option<NodeId>,
    ) -> bool {
        let run = Run {
            first: Some(first),
            next,
            has_content: true,
            joins: false,
            split: None,
            has_block: false,
            split_at: None,
            has_float: false,
            obstacle: None,
            positioned: Vec::new(),
            pieces: Vec::new(),
            flat: false,
            atomics: Vec::new(),
        };
        self.line_obstacle(index).is_none() && self.text_lines(index, &run, true, Some(first), &[])
    }

    /// Lines of text and inline elements only. False when the quick path refused the pieces.
    fn text_lines(
        &mut self,
        index: usize,
        run: &Run,
        is_all: bool,
        first: Option<NodeId>,
        atomics: &[(u32, AtomicSpec)],
    ) -> bool {
        let frame = &self.state.frames[index];
        let (container, style, width) = (frame.node, frame.style, frame.used.width);
        let flat = frame.flags & FRAME_FLAT != 0;
        let (edge_top, edge_left, edges_x) = (
            frame.used.edge_top,
            frame.used.edge_left,
            frame.used.edges_x,
        );
        let border_inline = if is_all { width + edges_x } else { width };
        let block_basis = if is_all {
            frame.used.height
        } else {
            frame.used.pct_height
        };
        let provisional = frame.bfc_top + frame.cursor + frame.pending.sum();
        let first_node = run.first.unwrap_or(container);
        let clear_of_floats = self.floats_of(index).is_none_or(|floats| {
            !floats.has_old() && (floats.is_empty() || floats.end() <= provisional)
        });
        let reason = if !atomics.is_empty() || !run.atomics.is_empty() {
            1
        } else if !run.positioned.is_empty() {
            2
        } else {
            0
        };
        let float = run.has_float || !clear_of_floats;
        let ask = Ask {
            first: first_node,
            block: container,
            width,
            hash: self.styles.get(style).hash,
            generation: self.finder.text.fonts.generation(),
            reason,
            float,
            marks: self.marks,
        };
        let kept = self
            .kept
            .as_deref_mut()
            .and_then(|kept| kept.paragraph(&ask));
        if let Some(old) = kept {
            return self.kept_lines(index, run, first_node, old, is_all);
        }
        let mut specs = Vec::new();
        if !atomics.is_empty() {
            specs.extend(atomics.iter().map(|&(_, spec)| spec));
        }
        let mut positions: Vec<AtomicPos> = Vec::new();
        let mut oofs: Vec<LineOof> = Vec::new();
        let direction = self.styles.get(style).style.direction;
        let inline_start = if direction == Direction::Ltr {
            edge_left
        } else {
            edges_x - edge_left
        };
        let box_edges = (inline_start, edge_top, width + edges_x);
        let provisional = frame.bfc_top + frame.cursor + frame.pending.sum();
        let floats_end = self
            .floats_of(index)
            .filter(|floats| !floats.is_empty() && !floats.has_old())
            .map(|floats| floats.end());
        let placed_early = (run.pieces.is_empty()
            && floats_end.is_some_and(|end| provisional < end))
        .then(|| self.place_lines(index));
        let layout_origin = if is_all {
            (edge_left, edge_top + placed_early.unwrap_or(0.0))
        } else {
            (0.0, 0.0)
        };
        self.nodes.clear();
        let mut next = run.first.or(first);
        while let Some(node) = next.filter(|_| next != run.next) {
            let mut is_oof = false;
            if let Some(el) = self.doc.element(node) {
                if let Some(style) = self.styles.of(el) {
                    is_oof = self.styles.get(style).role == Role::OutOfFlow;
                }
            }
            if !is_oof || run.positioned.contains(&node) {
                self.nodes.push(node);
            }
            next = self.after(container, node, flat);
        }
        let (text, role) = {
            let entry = self.styles.get_mut(style);
            let text = *entry
                .text
                .get_or_insert_with(|| self.finder.text_style(&entry.style));
            (text, entry.role)
        };
        let mut seen = None;
        let lines =
            if run.pieces.is_empty() || !run.positioned.is_empty() || !run.atomics.is_empty() {
                let placed = placed_early.unwrap_or(0.0);
                let frame = &self.state.frames[index];
                let block_origin = frame.bfc_top + placed;
                let inline_origin = frame.bfc_inline;
                let context = frame.context as usize;
                let needs = floats_end.is_some_and(|end| block_origin < end);
                let entry = self.styles.get(style);
                let pieces: &[Piece] = &run.pieces;
                let container_node = (!pieces.is_empty()).then_some(container);
                let buffer = if pieces.is_empty() {
                    ""
                } else {
                    self.styles.generated_buffer()
                };
                if needs {
                    let Some(floats) = self.state.floats.get_mut(context).and_then(|f| f.as_mut())
                    else {
                        return false;
                    };
                    seen = Some((context, inline_origin, block_origin));
                    self.finder.find(
                        self.doc,
                        &entry.style,
                        entry.address,
                        text,
                        &self.nodes,
                        width,
                        Some((floats.space_mut(), inline_origin, block_origin)),
                        (!atomics.is_empty()).then(|| AtomicLayout {
                            specs: &specs,
                            origin: layout_origin,
                            border_inline,
                            positions: &mut positions,
                            block_basis,
                        }),
                        &run.positioned,
                        box_edges,
                        &mut oofs,
                        container_node,
                        pieces,
                        buffer,
                    )
                } else {
                    self.finder.find(
                        self.doc,
                        &entry.style,
                        entry.address,
                        text,
                        &self.nodes,
                        width,
                        None,
                        (!atomics.is_empty()).then(|| AtomicLayout {
                            specs: &specs,
                            origin: layout_origin,
                            border_inline,
                            positions: &mut positions,
                            block_basis,
                        }),
                        &run.positioned,
                        box_edges,
                        &mut oofs,
                        container_node,
                        pieces,
                        buffer,
                    )
                }
            } else {
                let entry = self.styles.get(style);
                let Some(lines) = self.finder.find_pieces(Pieces {
                    doc: self.doc,
                    style: &entry.style,
                    style_addr: entry.address,
                    text_style: text,
                    nodes: &self.nodes,
                    inline: width,
                    container: Some(container),
                    pieces: &run.pieces,
                    buffer: self.styles.generated_buffer(),
                }) else {
                    return false;
                };
                lines
            };
        // A shrink-to-fit float can wrap differently at the reconstructed content width.
        if self.depth != 0 && lines.count > 1 && role == Role::Float {
            self.refusal = Some(Reason::Lines);
            return false;
        }
        if lines.height <= 0.0 {
            if !positions.is_empty() {
                let top = edge_top + placed_early.unwrap_or(0.0);
                let (left, top) = if is_all { (0.0, 0.0) } else { (edge_left, top) };
                self.place_atomics(atomics, &positions, left, top);
            }
            return true;
        }
        let placed = placed_early.unwrap_or_else(|| self.place_lines(index));
        let y = edge_top + placed;
        if !positions.is_empty() {
            let (left, top) = if is_all { (0.0, 0.0) } else { (edge_left, y) };
            self.place_atomics(atomics, &positions, left, top);
        }
        let frame = &mut self.state.frames[index];
        // The old engine puts the lines between two blocks into a block of their own.
        let (origin, start) = if is_all { (0.0, y) } else { (y, 0.0) };
        let baseline = |(top, ascent): (f32, f32)| origin + ((start + top) + ascent);
        frame.cursor = placed + lines.height;
        frame.note_baselines(baseline(lines.first), baseline(lines.last));
        frame.note_reach(y, y + lines.height);
        let paragraph = self.records.paragraphs.push(ParagraphRecord {
            block: frame.record,
            first: run.first.unwrap_or(container),
            lines: lines.count,
            y,
            height: lines.height,
            first_baseline: lines.first.0 + lines.first.1,
            last_top: lines.last.0,
            last_ascent: lines.last.1,
            widths: lines.widths,
        });
        if !atomics.is_empty() {
            let start = self.records.atomics.len() as u32;
            self.records
                .atomics
                .extend(atomics.iter().map(|&(_, spec)| spec));
            self.records.atomic_ranges.push(AtomicRange {
                paragraph,
                start,
                len: atomics.len() as u32,
                block_basis,
            });
        }
        if let Some((context, inline_origin, block_origin)) = seen {
            let block_end = block_origin + lines.height;
            let exclusions = self
                .state
                .floats
                .get(context)
                .and_then(|floats| floats.as_ref())
                .map_or(&[][..], |floats| floats.exclusions());
            let start = self.records.exclusions.len() as u32;
            for exclusion in exclusions {
                if !overlaps_band(exclusion, block_origin, block_end) {
                    continue;
                }
                let mut moved = *exclusion;
                moved.rect.origin.inline -= inline_origin;
                moved.rect.origin.block -= block_origin;
                self.records.exclusions.push(moved);
            }
            let len = self.records.exclusions.len() as u32 - start;
            if len > 0 {
                self.records.exclusion_ranges.push(ExclusionRange {
                    paragraph,
                    start,
                    len,
                });
            }
        }
        self.position_run(run, paragraph, &oofs);
        true
    }

    /// Place the lines of a kept paragraph and write its record with the new y.
    fn kept_lines(
        &mut self,
        index: usize,
        run: &Run,
        first: NodeId,
        old: ParagraphRecord,
        is_all: bool,
    ) -> bool {
        let placed = self.place_lines(index);
        let frame = &mut self.state.frames[index];
        let y = frame.used.edge_top + placed;
        frame.cursor = placed + old.height;
        let last = if is_all {
            (y + old.last_top) + old.last_ascent
        } else {
            y + (old.last_top + old.last_ascent)
        };
        frame.note_baselines(y + old.first_baseline, last);
        frame.note_reach(y, y + old.height);
        let paragraph = self.records.paragraphs.push(ParagraphRecord {
            block: frame.record,
            first,
            lines: old.lines,
            y,
            height: old.height,
            first_baseline: old.first_baseline,
            last_top: old.last_top,
            last_ascent: old.last_ascent,
            widths: old.widths,
        });
        self.position_run(run, paragraph, &[]);
        true
    }

    fn place_atomics(
        &mut self,
        atomics: &[(u32, AtomicSpec)],
        positions: &[AtomicPos],
        left: f32,
        top: f32,
    ) {
        for pos in positions {
            if let Some(&(record, _)) = atomics.iter().find(|(_, spec)| spec.node == pos.node) {
                if let Some(block) = self.records.blocks.get_mut(record) {
                    block.x = left + pos.x;
                    block.y = top + pos.y;
                }
            }
        }
    }

    /// Lines close the top of their block. Returns where they start in the content box.
    fn place_lines(&mut self, index: usize) -> f32 {
        let line = Some(self.state.frames[index].style);
        let placed = self.place_top(
            index,
            Top {
                node: None,
                margin: 0.0,
                is_bfc: false,
                clears: false,
                clear: crate::style_extract::ClearSide::None,
                line,
                width: 0.0,
                height: 0.0,
                margins: (0.0, 0.0),
                child: None,
                auto_inline: false,
            },
        );
        let frame = &mut self.state.frames[index];
        frame.pending = Strut::default();
        frame.flags |= FRAME_SOLID;
        placed
    }

    /// Find the end of the lines that start at `first`.
    fn scan(&mut self, index: usize, first: Option<NodeId>, is_generated: bool) -> Run {
        let frame = &self.state.frames[index];
        let container = frame.node;
        let container_style = frame.style;
        let container_flat = frame.flags & FRAME_FLAT != 0;
        let white_space = self.styles.get(container_style).style.white_space;
        let mut run = Run {
            first: None,
            next: first,
            has_content: is_generated,
            joins: false,
            split: None,
            has_block: false,
            split_at: None,
            has_float: false,
            obstacle: is_generated.then_some(Reason::Generated),
            positioned: Vec::new(),
            pieces: Vec::new(),
            flat: container_flat,
            atomics: Vec::new(),
        };
        if is_generated && self.add_piece(container, container_style, true, &mut run.pieces) {
            run.obstacle = None;
        }
        // As `has_inline_content` in the old engine: only an empty inline ::before is no content.
        run.joins = is_generated
            && !self
                .styles
                .piece(container_style, container, true)
                .is_some_and(|piece| {
                    piece.start == piece.end
                        && self
                            .styles
                            .generated_style(piece.style)
                            .is_some_and(|style| {
                                style.display == DisplayMode::Inline && !style.has_inline_edges()
                            })
                });
        let mut is_found = is_generated;
        while let Some(node) = run.next {
            let Some(links) = self.doc.links(node) else {
                break;
            };
            let mut inside = None;
            if links.kind == NodeKind::Text {
                let text = self.doc.text(node).unwrap_or_default();
                let has_text = !text.is_empty() && !is_blank(text, white_space);
                run.has_content |= has_text;
                run.joins |= has_text;
                if !is_found && !text.is_empty() {
                    (run.first, is_found) = (Some(node), true);
                }
            } else if let Some(el) = self.doc.element(node) {
                let style = self.styles.of(el);
                let role = style.map_or(Role::None, |style| self.styles.get(style).role);
                match role {
                    Role::None => {}
                    Role::Contents => {
                        run.obstacle = run.obstacle.or(Some(Reason::Lines));
                        let flat = style.is_some_and(|id| self.styles.get(id).flat);
                        if flat
                            && (flat::is_details_island(self.doc, node)
                                || flat::is_closed(self.doc, node))
                        {
                            run.has_block = true;
                        }
                        inside = flat::first_child(self.doc, node, flat);
                    }
                    Role::Inline => {
                        run.has_content = true;
                        if !is_found {
                            (run.first, is_found) = (Some(node), true);
                        }
                        self.scan_inline(node, style, &mut run);
                        if run.split_at.is_some() {
                            break;
                        }
                    }
                    Role::OutOfFlow if run.joins || run.has_content => {
                        if !run.joins && run.has_content {
                            run.split = run.split.or(Some(node));
                        }
                        run.positioned.push(node);
                    }
                    Role::Float if run.joins => run.has_float = true,
                    _ => break,
                }
            }
            run.next = inside.or_else(|| self.after(container, node, container_flat));
        }
        // Behind generated text or an empty element, the old engine ends the line in front of an
        // out-of-flow box. That shows only if there are blocks, which put lines into boxes.
        let has_blocks = run.next.is_some() || self.state.frames[index].has(FRAME_HAS_BLOCKS);
        if let Some(split) = run.split.filter(|_| has_blocks) {
            run.next = Some(split);
        }
        let after = self
            .styles
            .pseudo_of(container_style, container, PseudoElement::After);
        if after == Some(Role::Inline) {
            run.has_content = true;
            if run.next.is_some() {
                // Behind blocks the ::after has a line of its own after the last one.
                run.obstacle = run.obstacle.or(Some(Reason::Generated));
            } else if self.add_piece(container, container_style, false, &mut run.pieces) {
                self.state.frames[index].flags |= FRAME_END_TAKEN;
            } else {
                run.obstacle = run.obstacle.or(Some(Reason::Generated));
            }
        }
        run
    }

    /// Look for blocks and floats in an inline element.
    fn scan_inline(&mut self, root: NodeId, style: Option<u32>, run: &mut Run) {
        let display = style.map(|id| self.styles.get(id).style.display);
        if display != Some(DisplayMode::Inline) || self.atomic_candidate(root, style) {
            self.inline_atomic_candidate(root, style, run);
            run.joins = true;
            return;
        }
        let obstacle = self.inline_obstacle(root, style, run);
        run.obstacle = run.obstacle.or(obstacle);
        let white_space = style.map(|style| self.styles.get(style).style.white_space);
        let root_flat = style.is_some_and(|id| self.styles.get(id).flat);
        run.flat |= root_flat;
        let mut next = self.first_child(root, root_flat);
        while let Some(node) = next {
            let mut goes_inside = false;
            let mut child_flat = false;
            if let Some(el) = self.doc.element(node) {
                let style = self.styles.of(el);
                let (role, child_display) = match style {
                    Some(id) => {
                        let entry = self.styles.get(id);
                        child_flat = entry.flat;
                        (entry.role, entry.style.display)
                    }
                    None => (Role::None, DisplayMode::Inline),
                };
                run.flat |= child_flat;
                match role {
                    Role::Contents => {
                        goes_inside = true;
                        run.obstacle = run.obstacle.or(Some(Reason::Lines));
                    }
                    Role::Inline => {
                        goes_inside = child_display == DisplayMode::Inline
                            && !self.atomic_candidate(node, style);
                        if goes_inside {
                            let obstacle = self.inline_obstacle(node, style, run);
                            run.obstacle = run.obstacle.or(obstacle);
                        } else {
                            self.inline_atomic_candidate(node, style, run);
                        }
                        run.joins |= !goes_inside;
                    }
                    Role::Float => run.has_float = true,
                    Role::Block => {
                        run.split_at = Some(node);
                        run.next = Some(node);
                        return;
                    }
                    Role::Island => {
                        run.has_block = true;
                    }
                    Role::OutOfFlow => {
                        run.positioned.push(node);
                    }
                    Role::None => {}
                }
            } else if let Some(text) = self.doc.text(node).filter(|_| !run.joins) {
                run.joins = !is_blank(text, white_space.unwrap_or_default());
            }
            let inside = goes_inside
                .then(|| self.first_child(node, child_flat))
                .flatten();
            next = inside.or_else(|| self.after(root, node, run.flat));
        }
    }

    /// Why the old engine has to lay out lines with this inline element. Without a reason, its
    /// style is noted for the lines.
    fn inline_obstacle(
        &mut self,
        node: NodeId,
        style: Option<u32>,
        run: &mut Run,
    ) -> Option<Reason> {
        let el = self.doc.element(node);
        let (display, flat) = style.map_or((DisplayMode::Inline, false), |id| {
            let entry = self.styles.get(id);
            (entry.style.display, entry.flat)
        });
        let is_text =
            display == DisplayMode::Inline && !flat && el.is_some_and(|el| !is_special(el));
        let Some(style) = style.filter(|_| is_text) else {
            return Some(Reason::Atomic(inline_key(el, Some(display))));
        };
        // Both roles at once: with none there is nothing to ask the walker for.
        let before = self.styles.pseudo_of(style, node, PseudoElement::Before);
        let after = self.styles.pseudo_of(style, node, PseudoElement::After);
        if before.is_some() || after.is_some() {
            let ok_before = match before {
                None => true,
                Some(Role::Inline) => self.add_piece(node, style, true, &mut run.pieces),
                Some(Role::Block | Role::Island) => {
                    run.has_block = true;
                    false
                }
                Some(_) => false,
            };
            let ok_after = match after {
                None => true,
                Some(Role::Inline) => self.add_piece(node, style, false, &mut run.pieces),
                Some(Role::Block | Role::Island) => {
                    run.has_block = true;
                    false
                }
                Some(_) => false,
            };
            if !ok_before || !ok_after {
                return Some(Reason::Generated);
            }
        }
        let entry = self.styles.get(style);
        self.finder.note_style(entry.address, &entry.style);
        None
    }

    /// Leave the rest of a block to the old engine.
    pub(super) fn cut(&mut self, index: usize) {
        self.cut_for(index, Reason::Cut);
    }

    pub(super) fn cut_for(&mut self, index: usize, why: Reason) {
        let node = self.state.frames[index].node;
        let old = if self.depth == 0 {
            self.islands.block(node, why)
        } else if let Some(old) = self.live_cut(index, why) {
            old
        } else {
            self.refusal = Some(why);
            return;
        };
        let frame = &mut self.state.frames[index];
        frame.next = None;
        frame.old_height = Some(old.rect.height);
        frame.flags |= FRAME_SOLID;
        frame.flags &= !(FRAME_TOP_OPEN | FRAME_MARKER);
        frame.pending = Strut::of(old.margin_bottom);
        frame.used.margin_bottom = old.margin_bottom;
        frame.note_baselines(old.first_baseline, old.last_baseline);
        if !frame.has(FRAME_PLACED) {
            frame.collapsed_top = Strut::of(old.margin_top);
        }
        let record = frame.record;
        if let Some(record) = self.records.blocks.get_mut(record) {
            record.flags |= RECORD_CUT;
        }
        self.settle(index, None);
    }

    fn old_float(&mut self, index: usize, node: NodeId) {
        let old = self.islands.block(node, Reason::Float);
        if let Some(floats) = self.floats_of_mut(index) {
            floats.note_old();
        }
        let parent = self.state.frames[index].record;
        self.outer(parent, node, &old);
    }

    pub(super) fn float(&mut self, index: usize, node: NodeId) {
        let Some(style_id) = self.doc.element(node).and_then(|el| self.styles.of(el)) else {
            return;
        };
        let (vertical, is_float) = {
            let style = &self.styles.get(style_id).style;
            (
                style.writing_mode.is_vertical(),
                style.float != FloatSide::None,
            )
        };
        if vertical || !is_float {
            if self.depth != 0 {
                self.cut_float_context(index, Reason::Float);
            } else {
                self.old_float(index, node);
            }
            return;
        }
        let frame = &self.state.frames[index];
        let (parent, parent_width, parent_height) =
            (frame.record, frame.used.width, frame.used.height);
        let parent_dir = self.styles.get(frame.style).style.direction;
        let (bfc_top, cursor, pending, open, top_open) = (
            frame.bfc_top,
            frame.cursor,
            frame.pending,
            frame.open,
            frame.has(FRAME_TOP_OPEN),
        );
        let (edge_left, edge_top) = (frame.used.edge_left, frame.used.edge_top);
        let (used, pb_inline, ms, me, mb_start, mb_end) =
            self.float_size(node, style_id, parent_width, parent_height, parent_dir);
        let anon = self.float_anonymous(index, node);
        let laid = self.float_box(parent, node, style_id, used);
        let (record, border_width, border_height) = match laid {
            Ok(record) => {
                let root = self.records.blocks.get(record);
                let (width, height) =
                    root.map_or((used.width + pb_inline, 0.0), |r| (r.width, r.height));
                (record, width, height)
            }
            Err(reason) => {
                self.records.stats.leaf(reason);
                let old = if self.depth == 0 {
                    self.islands.block(node, Reason::Float)
                } else {
                    match self.live_float(index, node, &used, Reason::Float) {
                        Some(old) => old,
                        None => {
                            self.cut_float_context(index, Reason::Float);
                            return;
                        }
                    }
                };
                let record = self.push_island_at(parent, node, &old);
                (record, old.rect.width, old.rect.height)
            }
        };
        let margin_box = MarginBox {
            inline: border_width + ms + me,
            block: border_height + mb_start + mb_end,
            inline_start: ms,
            block_start: mb_start,
        };
        self.set_band(index);
        let top_shift = if top_open {
            open.with(pending).sum() - open.sum()
        } else {
            0.0
        };
        let context = self.state.frames[index].context as usize;
        let style = &self.styles.get(style_id).style;
        let Some(floats) = self.state.floats.get_mut(context).and_then(|f| f.as_mut()) else {
            return;
        };
        let (x, y) = if top_open {
            let open_margin = open.with(pending).sum();
            // The margins since the last float move the ones before this one, too.
            floats.move_open_floats(open_margin);
            floats.place_open(style, margin_box, bfc_top + cursor, top_shift, open_margin)
        } else {
            floats.place(style, margin_box, bfc_top + cursor, pending.sum())
        };
        let block_origin = y - bfc_top - top_shift;
        let phys = super::flow::physical_x(parent_dir, parent_width, x, border_width);
        let (dx, dy) = if let Some(anon_id) = anon {
            let end = self.records.blocks.len();
            if let Some(root) = self.records.blocks.get_mut(record) {
                root.parent = anon_id;
            }
            if let Some(anon) = self.records.blocks.get_mut(anon_id) {
                anon.end = end;
            }
            (0.0, 0.0)
        } else {
            (edge_left, edge_top)
        };
        if let Some(root) = self.records.blocks.get_mut(record) {
            root.flags |= super::record::RECORD_FLOATED;
            root.x = dx + phys + used.shift.0;
            root.y = dy + block_origin + used.shift.1;
        }
    }

    /// The content width of a box that its style sizes at the basis `basis`.
    pub(super) fn content_width(
        &mut self,
        node: NodeId,
        style_id: u32,
        basis: f32,
        height_basis: Option<f32>,
        dir: Direction,
        (pb_inline, ms, me): (f32, f32, f32),
    ) -> f32 {
        let (min_w, max_w, explicit, mode) = {
            let style = &self.styles.get(style_id).style;
            let min_w = bound_content(style.min_width, Some(basis), pb_inline, style.box_sizing)
                .unwrap_or(0.0)
                .max(0.0);
            let max_w = bound_content(style.max_width, Some(basis), pb_inline, style.box_sizing)
                .unwrap_or(f32::INFINITY)
                .max(min_w);
            let explicit = bound_content(style.width, Some(basis), pb_inline, style.box_sizing);
            (min_w, max_w, explicit, style.writing_mode)
        };
        let content = match explicit {
            Some(width) => width,
            None => {
                let mut space = ConstraintSpace::for_viewport(
                    self.viewport_width(),
                    self.doc.viewport().height,
                    mode,
                    dir,
                    self.doc.is_quirks_mode(),
                );
                space.available.inline = basis;
                space.pct_inline = Some(basis);
                space.fixed_inline = Some(basis);
                space.pct_block = height_basis;
                space.fixed_block = None;
                space.definite_block = false;
                space.is_new_bfc = false;
                let intrinsic = self.intrinsic_widths(node, &space);
                let available = (basis - ms - me - pb_inline).max(0.0);
                let max_content = intrinsic.max_content.max(intrinsic.min_content);
                max_content.min(available).max(intrinsic.min_content)
            }
        };
        content.max(min_w).min(max_w).max(0.0)
    }

    fn float_size(
        &mut self,
        node: NodeId,
        style_id: u32,
        parent_width: f32,
        parent_height: Option<f32>,
        parent_dir: Direction,
    ) -> (super::flow::Used, f32, f32, f32, f32, f32) {
        let (pb_inline, ms, me, mb_start, mb_end) = {
            let style = &self.styles.get(style_id).style;
            let edges = resolve_edges(style, parent_width, style.writing_mode, parent_dir);
            let pb_inline = logical_inline_extent(&edges);
            let margin = edges.logical.margin;
            (
                pb_inline,
                margin.inline_start.unwrap_or(0.0),
                margin.inline_end.unwrap_or(0.0),
                margin.block_start.unwrap_or(0.0),
                margin.block_end.unwrap_or(0.0),
            )
        };
        let content_width = self.content_width(
            node,
            style_id,
            parent_width,
            parent_height,
            parent_dir,
            (pb_inline, ms, me),
        );
        let style = &self.styles.get(style_id).style;
        let mut used =
            super::flow::resolve_in(style, parent_width, parent_height, parent_dir, None);
        used.width = content_width;
        used.margin_left = ms;
        used.margin_top = mb_start;
        used.margin_bottom = mb_end;
        (used, pb_inline, ms, me, mb_start, mb_end)
    }

    fn push_island(&mut self, index: usize, node: NodeId, old: &Island) -> u32 {
        let parent = self.state.frames[index].record;
        self.push_island_at(parent, node, old)
    }

    pub(super) fn push_island_at(&mut self, parent: u32, node: NodeId, old: &Island) -> u32 {
        let end = self.records.blocks.len() + 1;
        self.records.blocks.push(BlockRecord {
            node,
            parent,
            end,
            flags: RECORD_ISLAND,
            x: old.rect.x,
            y: old.rect.y,
            width: old.rect.width,
            height: old.rect.height,
            first_baseline: old.first_baseline,
            last_baseline: old.last_baseline,
            margin_top: old.margin_top,
            margin_bottom: old.margin_bottom,
            reach_top: 0.0,
            reach_bottom: old.rect.height,
            key: [0; 2],
        })
    }

    /// A block in flow that the old engine lays out. Its place still comes from the sweep.
    pub(super) fn island(&mut self, index: usize, node: NodeId, style: u32) {
        if self.replaced_block(index, node, style) {
            return;
        }
        self.island_with_reason(index, node, style, None);
    }

    pub(super) fn island_with_reason(
        &mut self,
        index: usize,
        node: NodeId,
        style: u32,
        reason: Option<Reason>,
    ) {
        let flowed = self.flow_container(index, node, style);
        let is_flow_container = flowed.is_some();
        let (record, old) = if let Some(result) = flowed {
            result
        } else {
            let key = {
                let own = &self.styles.get(style).style;
                self.doc
                    .element(node)
                    .map_or("other", |el| block_key(el, own))
            };
            let reason = reason.unwrap_or(Reason::Block(key));
            let old = if self.depth == 0 {
                self.islands.block(node, reason)
            } else if let Some(old) = self.live_block(index, node, style, key) {
                old
            } else {
                self.cut_for(index, reason);
                return;
            };
            (self.push_island(index, node, &old), old)
        };
        let entry = self.styles.get(style);
        let is_flow = matches!(
            entry.style.display,
            DisplayMode::Block | DisplayMode::ListItem
        );
        let is_bfc = !is_flow || self.is_bfc(node, entry.flags);
        let clears = entry.flags & STYLE_CLEARS != 0;
        let clear = entry.style.clear;
        let parent = &self.state.frames[index];
        let parent_width = parent.used.width;
        let parent_dir = self.styles.get(parent.style).style.direction;
        let shift = resolve(&entry.style, parent_width, parent.used.pct_height)
            .shift
            .1;
        let edges = resolve_edges(
            &entry.style,
            parent_width,
            crate::geometry::WritingMode::HorizontalTb,
            parent_dir,
        );
        let margins = (
            edges.logical.margin.inline_start.unwrap_or(0.0),
            edges.logical.margin.inline_end.unwrap_or(0.0),
        );
        let top = Top {
            node: Some(node),
            margin: old.margin_top,
            is_bfc,
            clears,
            clear,
            line: None,
            width: old.rect.width,
            height: old.rect.height,
            margins,
            child: None,
            auto_inline: is_flow_container && entry.style.width.is_auto(),
        };
        let hides_baselines = entry.style.hides_baselines();
        self.place_island(index, record, old, top, shift, hides_baselines);
    }

    pub(super) fn place_island(
        &mut self,
        index: usize,
        record: u32,
        old: Island,
        top: Top,
        shift: f32,
        hides_baselines: bool,
    ) {
        let edge_top = self.state.frames[index].used.edge_top;
        let ending = Ending {
            height: old.rect.height,
            margin_bottom: old.margin_bottom,
            through: old.through,
        };
        if ending.through.is_some() {
            let placed = self.collapse(index, ending);
            if let Some(record) = self.records.blocks.get_mut(record) {
                record.y = (edge_top + placed) + shift;
            }
            return;
        }
        let placed = self.place_top(index, top);
        let y = (edge_top + placed) + shift;
        if let Some(record) = self.records.blocks.get_mut(record) {
            record.y = y;
        }
        let frame = &mut self.state.frames[index];
        if !hides_baselines {
            frame.note_baselines(y + old.first_baseline, y + old.last_baseline);
        }
        frame.note_reach(y, y + old.rect.height);
        self.advance(index, placed, ending);
    }
}
