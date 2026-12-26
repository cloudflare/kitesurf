// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! What is in a block besides blocks that the sweep lays out: lines, floats, and islands.

use smallvec::SmallVec;
use style::selector_parser::PseudoElement;
use wave_dom::{Document, NodeId, NodeKind};
use wave_text::bidi_segment::WhiteSpaceMode;

use super::flat;
use super::floats::MarginBox;
use super::flow::{
    resolve, Ending, Strut, FRAME_END_TAKEN, FRAME_FLAT, FRAME_HAS_BLOCKS, FRAME_MARKER,
    FRAME_PLACED, FRAME_SOLID, FRAME_TOP_OPEN,
};
use super::generated::{HAS_AFTER, HAS_BEFORE};
use super::island::{Island, Reason};
use super::kept::Ask;
use super::walk::nested::Mark;
use super::lines::{AtomicRange, ExclusionRange};
use super::record::{
    BlockCold, BlockRecord, ParagraphRecord, RECORD_CUT, RECORD_FLOATED, RECORD_FLOATS_IN,
    RECORD_ISLAND, RECORD_THROUGH,
};
use super::replaced;
use super::styles::{
    block_key, fits_content_width, inline_key, is_special, Role, STYLE_CLEARS, STYLE_FIRST,
};
use super::walk::{Sweep, Top, FRAME_BIDI, FRAME_FIRST};
use crate::context::{overlaps_band, ConstraintSpace};
use crate::fc::block::{align_inline_margins, bound_content, logical_inline_extent, resolve_edges};
use crate::box_tree::StyleId;
use crate::fc::inline::{AtomicLayout, AtomicPos, AtomicSpec, LineOof, Lines, Piece, Pieces};
use crate::geometry::{Direction, WritingMode};
use crate::style_extract::{AlignValue, DisplayMode, FloatSide, LengthPctAuto, PositionKind};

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
    positioned: SmallVec<[NodeId; 4]>,
    /// Generated text pieces of the lines, in document order.
    pieces: SmallVec<[Piece; 2]>,
    /// A child of the run needs the flat tree.
    flat: bool,
    /// The first node of the run sits inside an inline element, not in the block itself.
    first_nested: bool,
    /// The scan walked the run, so out-of-flow boxes of it are all in `positioned`.
    from_scan: bool,
    /// Atomic boxes in the run that the line breaker places, in document order.
    atomics: SmallVec<[(NodeId, u32); 4]>,
}

enum InlineRole {
    Descend,
    Continue,
    Return,
}

/// Bit 0 marks blanks in every collapsing mode; bit 1 marks the line breaks.
const BLANK: [u8; 256] = {
    let mut table = [0u8; 256];
    table[b' ' as usize] = 1;
    table[b'\t' as usize] = 1;
    table[0x0C] = 1;
    table[b'\n' as usize] = 2;
    table[b'\r' as usize] = 2;
    table
};

fn is_blank(text: &str, white_space: WhiteSpaceMode) -> bool {
    if !white_space.collapses_spaces() {
        return false;
    }
    let allowed = if white_space.preserves_newlines() {
        1
    } else {
        3
    };
    text.bytes().all(|byte| BLANK[byte as usize] & allowed != 0)
}

impl Sweep<'_, '_> {
    /// The lines from `first` on, and `is_generated` if text of the block itself comes before it.
    pub(super) fn lines(&mut self, index: usize, first: Option<NodeId>, is_generated: bool) {
        let (container, frame_style, container_flat, has_blocks) = {
            let frame = &self.state.frames[index];
            (
                frame.node,
                frame.style,
                frame.flags & FRAME_FLAT != 0,
                frame.has(FRAME_HAS_BLOCKS),
            )
        };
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
            positioned: SmallVec::new(),
            pieces: SmallVec::new(),
            flat: container_flat,
            first_nested: false,
            from_scan: true,
            atomics: SmallVec::new(),
        };
        self.scan(
            index,
            container,
            frame_style,
            container_flat,
            has_blocks,
            is_generated,
            &mut run,
        );
        self.state.frames[index].next = run.next;
        if run.has_content {
            self.open_wrap = None;
        }
        if run.has_block {
            self.cut_run(index, &run, "hasBlock");
            return;
        }
        let split_first = if run.split_at.is_none() && !run.first_nested {
            None
        } else {
            match self.split_run(container, &run, frame_style) {
                Ok(split) => split,
                Err(()) => {
                    self.cut_run(index, &run, "splitInline");
                    return;
                }
            }
        };
        if split_first.is_some() && !self.split_allowed(&run) {
            self.place_atomic_islands(&run.atomics);
            self.cut(index, "splitInline");
            return;
        }
        if !run.has_content {
            return;
        }
        let is_all = run.next.is_none()
            && !has_blocks
            && !(self.depth != 0 && self.end_generated_block(container, frame_style));
        let mut why = if split_first.is_some() {
            Some(Reason::Split)
        } else if run.has_float {
            Some(Reason::FloatInText)
        } else {
            run.obstacle.or_else(|| self.line_obstacle(index))
        };
        let mut placed = Vec::new();
        let mut mark = None;
        if !run.atomics.is_empty() {
            if why.is_none() {
                why = self.prepare_atomics(index, &run.atomics, &mut placed, &mut mark);
            } else {
                self.place_atomic_islands(&run.atomics);
            }
        }
        if why.is_none() && self.text_lines(index, &run, is_all, first, &placed) {
            return;
        }
        self.old_lines(
            index,
            &run,
            container,
            split_first,
            is_all,
            why,
            placed,
            mark,
        );
    }

    /// Whether an inline `::after` of the block makes a box of its own behind the lines.
    #[cold]
    #[inline(never)]
    fn end_generated_block(&mut self, container: NodeId, style: u32) -> bool {
        matches!(
            self.styles
                .pseudo_of(style, container, PseudoElement::After),
            Some(Role::Block | Role::Island)
        )
    }

    #[cold]
    #[inline(never)]
    fn cut_run(&mut self, index: usize, run: &Run, caller: &'static str) {
        self.place_atomic_islands(&run.atomics);
        self.cut(index, caller);
    }

    #[cold]
    #[inline(never)]
    fn prepare_atomics(
        &mut self,
        index: usize,
        atomics: &[(NodeId, u32)],
        placed: &mut Vec<(u32, AtomicSpec)>,
        mark: &mut Option<Mark>,
    ) -> Option<Reason> {
        let frame = &self.state.frames[index];
        let (parent, width, height, style) = (
            frame.record,
            frame.used.width,
            frame.used.height,
            frame.style,
        );
        *mark = Some(self.records.mark());
        match self.inline_atomics(atomics, parent, width, height, style) {
            Ok(list) => {
                *placed = list;
                None
            }
            Err(_) => {
                if let Some(mark) = mark.take() {
                    self.records.rollback(mark);
                }
                self.place_atomic_islands(atomics);
                Some(Reason::Atomic("inline-block"))
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn old_lines(
        &mut self,
        index: usize,
        run: &Run,
        container: NodeId,
        split_first: Option<NodeId>,
        is_all: bool,
        why: Option<Reason>,
        placed: Vec<(u32, AtomicSpec)>,
        mark: Option<Mark>,
    ) {
        if run.has_float && self.cut_float_run(index) {
            return;
        }
        if !placed.is_empty() {
            if let Some(mark) = mark {
                self.records.rollback(mark);
            }
            self.place_atomic_islands(&run.atomics);
        }
        let why = why.unwrap_or(Reason::Generated);
        let propagate = why == Reason::FloatInText
            && run.has_float
            && self
                .floats_of(index)
                .is_some_and(|floats| !floats.has_old());
        let old_first = split_first.or(run.first);
        let old = if split_first.is_some() {
            let stop = run
                .split_at
                .and_then(|block| self.split_block_box(container, block));
            // A split piece without an old anonymous block has no line to lay out.
            match self.live_lines(index, old_first, is_all, why, stop, false) {
                Some(old) => old,
                None => return,
            }
        } else {
            let Some(old) = self.live_lines(index, old_first, is_all, why, None, propagate) else {
                // The old engine lays out a block whose lines it cannot take from a run whole, so
                // a page with one such block keeps its records. Without a box, the page falls back.
                if run.has_float || why == Reason::Floated {
                    self.cut_float_context(index, why);
                } else {
                    self.cut_for(index, why);
                }
                return;
            };
            old
        };
        let used = &self.state.frames[index].used;
        let edges = if is_all { used.edges_y } else { 0.0 };
        let height = old.rect.height - edges;
        if is_all {
            self.state.frames[index].old_height = Some(old.rect.height);
        }
        if run.has_float && !propagate {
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
        self.position_run(run, paragraph, &[]);
    }

    /// The first node of the old anonymous block when the run is a piece of a split inline.
    #[cold]
    #[inline(never)]
    fn split_run(
        &mut self,
        container: NodeId,
        run: &Run,
        style: u32,
    ) -> Result<Option<NodeId>, ()> {
        let inside = |doc: &Document, node: NodeId| {
            doc.links(node).and_then(|links| links.parent) != Some(container)
        };
        let split = if let Some(block) = run.split_at {
            !self.split_chain(container, block, style)?.is_empty()
        } else if let Some(first) = run.first.filter(|&node| inside(self.doc, node)) {
            !self.split_chain(container, first, style)?.is_empty()
        } else {
            false
        };
        if !split {
            return Ok(None);
        }
        let Some(first) = run.first else {
            return Err(());
        };
        if !inside(self.doc, first) {
            return Ok(Some(first));
        }
        let chain = self.split_chain(container, first, style)?;
        chain.first().copied().map(Some).ok_or(())
    }

    /// What a split run may hold: nothing the old anonymous block cannot lay out on its own.
    #[cold]
    #[inline(never)]
    fn split_allowed(&self, run: &Run) -> bool {
        run.split.is_none()
            && !run.has_float
            && run.positioned.is_empty()
            && run.atomics.is_empty()
            && run.pieces.is_empty()
            && run.obstacle.is_none()
            && !run.flat
    }

    /// Whether an inline-level box can be laid out as an atomic item of the lines.
    #[cold]
    #[inline(never)]
    fn atomic_candidate(&self, node: NodeId, style: Option<u32>) -> bool {
        let Some(style_id) = style else {
            return false;
        };
        let entry = self.styles.get(style_id);
        let own = &entry.style;
        let display = own.display;
        if !matches!(
            display,
            DisplayMode::Inline
                | DisplayMode::InlineBlock
                | DisplayMode::InlineFlex
                | DisplayMode::InlineGrid
                | DisplayMode::InlineTable
        ) {
            return false;
        }
        let Some(el) = self.doc.element(node) else {
            return false;
        };
        let special = is_special(el);
        // A plain inline element is never atomic: only a special or replaced tag can be.
        if display == DisplayMode::Inline && !special {
            return false;
        }
        if entry.flags & STYLE_FIRST != 0 {
            return false;
        }
        let replaced_tag = crate::box_builder::is_replaced_tag(el);
        let replaced = replaced_tag && replaced::is_replaced(self.doc, node, own);
        let button = el.ns.is_html() && &*el.local_name == "button";
        if special && !replaced && !button {
            return false;
        }
        let display_ok = if replaced {
            matches!(
                display,
                DisplayMode::Inline
                    | DisplayMode::InlineBlock
                    | DisplayMode::InlineFlex
                    | DisplayMode::InlineGrid
                    | DisplayMode::InlineTable
            )
        } else if button {
            display == DisplayMode::InlineBlock
        } else {
            matches!(
                display,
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

    #[cold]
    #[inline(never)]
    fn inline_atomic_candidate(
        &mut self,
        node: NodeId,
        style: Option<u32>,
        is_atomic: bool,
        run: &mut Run,
    ) {
        if is_atomic {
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

    #[cold]
    #[inline(never)]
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
        if frame.flags & (FRAME_FIRST | FRAME_BIDI) != 0 {
            return Some(Reason::Lines);
        }
        self.state
            .floats
            .get(frame.context as usize)
            .and_then(|floats| floats.as_ref())
            .is_some_and(|floats| floats.has_old())
            .then_some(Reason::Floated)
    }

    /// Take the generated text piece of `node`'s `::before` or `::after` for the lines.
    fn add_piece(
        &mut self,
        node: NodeId,
        style: u32,
        before: bool,
        pieces: &mut SmallVec<[Piece; 2]>,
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
        self.finder.note_style(piece.address, text_style);
        if piece.reads_counter {
            self.record_counter_piece(node, before, piece.start as usize, piece.end as usize);
        }
        pieces.push(Piece {
            node,
            after: !before,
            start: piece.start,
            end: piece.end,
            style: piece.address,
        });
        true
    }

    #[cold]
    #[inline(never)]
    fn record_counter_piece(&mut self, node: NodeId, before: bool, start: usize, end: usize) {
        let text = self.styles.generated_buffer().get(start..end).unwrap_or("");
        self.records.counter_pieces.insert(node, before, text);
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
            positioned: SmallVec::new(),
            pieces: SmallVec::new(),
            flat: false,
            first_nested: false,
            from_scan: false,
            atomics: SmallVec::new(),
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
            positioned: SmallVec::new(),
            pieces: SmallVec::new(),
            flat: false,
            first_nested: false,
            from_scan: false,
            atomics: SmallVec::new(),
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
        let mut positions = std::mem::take(&mut self.line_positions);
        positions.clear();
        let mut oofs = std::mem::take(&mut self.line_oofs);
        oofs.clear();
        let ok = self.text_lines_scratch(
            index,
            run,
            is_all,
            first,
            atomics,
            &mut positions,
            &mut oofs,
        );
        self.line_positions = positions;
        self.line_oofs = oofs;
        ok
    }

    fn text_lines_scratch(
        &mut self,
        index: usize,
        run: &Run,
        is_all: bool,
        first: Option<NodeId>,
        atomics: &[(u32, AtomicSpec)],
        positions: &mut Vec<AtomicPos>,
        oofs: &mut Vec<LineOof>,
    ) -> bool {
        let (
            container,
            style,
            width,
            context,
            bfc_inline,
            flat,
            bfc_top,
            edge_top,
            edge_left,
            edges_x,
            border_inline,
            block_basis,
            provisional,
        ) = {
            let frame = &self.state.frames[index];
            let (container, style, width) = (frame.node, frame.style, frame.used.width);
            let (context, bfc_inline) = (frame.context as usize, frame.bfc_inline);
            let flat = frame.flags & FRAME_FLAT != 0;
            let (bfc_top, edge_top, edge_left, edges_x) = (
                frame.bfc_top,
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
            let provisional = bfc_top + frame.cursor + frame.pending.sum();
            (
                container,
                style,
                width,
                context,
                bfc_inline,
                flat,
                bfc_top,
                edge_top,
                edge_left,
                edges_x,
                border_inline,
                block_basis,
                provisional,
            )
        };
        let first_node = run.first.unwrap_or(container);
        let has_pieces = !run.pieces.is_empty();
        let has_positioned = !run.positioned.is_empty();
        let has_run_atomics = !run.atomics.is_empty();
        let (clear_of_floats, floats_end) =
            match self.state.floats.get(context).and_then(|f| f.as_ref()) {
                None => (true, None),
                Some(floats) if floats.has_old() => (false, None),
                Some(floats) if floats.is_empty() => (true, None),
                Some(floats) => {
                    let end = floats.end();
                    (end <= provisional, Some(end))
                }
            };
        let reason = if !atomics.is_empty() || has_run_atomics {
            1
        } else if has_positioned {
            2
        } else {
            0
        };
        let float = run.has_float || !clear_of_floats;
        let (hash, direction) = {
            let entry = self.styles.get(style);
            (entry.hash, entry.style.direction)
        };
        let ask = Ask {
            first: first_node,
            block: container,
            width,
            hash,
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
            return self.kept_lines(index, run, first_node, &old, is_all);
        }
        let inline_start = if direction == Direction::Ltr {
            edge_left
        } else {
            edges_x - edge_left
        };
        let box_edges = (inline_start, edge_top, width + edges_x);
        let placed_early = (!has_pieces && floats_end.is_some_and(|end| provisional < end))
            .then(|| self.place_lines(index));
        let layout_origin = if is_all {
            (edge_left, edge_top + placed_early.unwrap_or(0.0))
        } else {
            (0.0, 0.0)
        };
        self.nodes.clear();
        let mut next = run.first.or(first);
        let stop = run.next;
        // A scanned run lists every out-of-flow box it walked, so with none it holds none.
        if run.from_scan && !has_positioned {
            while let Some(node) = next {
                if stop == Some(node) {
                    break;
                }
                self.nodes.push(node);
                next = self.after(container, node, flat);
            }
        } else {
            while let Some(node) = next {
                if stop == Some(node) {
                    break;
                }
                let mut is_oof = false;
                if let Some(el) = self.doc.element(node) {
                    if let Some(style) = self.styles.of(el) {
                        is_oof = self.styles.get(style).role == Role::OutOfFlow;
                    }
                }
                if !is_oof || (has_positioned && run.positioned.contains(&node)) {
                    self.nodes.push(node);
                }
                next = self.after(container, node, flat);
            }
        }
        let (text, role) = {
            let entry = self.styles.get_mut(style);
            let text = *entry
                .text
                .get_or_insert_with(|| self.finder.text_style(&entry.style));
            (text, entry.role)
        };
        let block_origin = bfc_top + placed_early.unwrap_or(0.0);
        let needs = floats_end.is_some_and(|end| block_origin < end);
        let complex =
            has_pieces || has_positioned || has_run_atomics || !atomics.is_empty() || needs;
        let lines = if complex {
            let Some(lines) = self.find_lines_complex(
                index,
                run,
                style,
                text,
                width,
                atomics,
                placed_early,
                floats_end,
                box_edges,
                layout_origin,
                border_inline,
                block_basis,
                positions,
                oofs,
            ) else {
                return false;
            };
            lines
        } else {
            let entry = self.styles.get(style);
            self.finder.find(
                self.doc,
                &entry.style,
                entry.address,
                text,
                &self.nodes,
                width,
                None,
                None,
                &[],
                box_edges,
                oofs,
                None,
                &[],
                "",
            )
        };
        let find_pieces = has_pieces && !has_positioned && !has_run_atomics;
        let seen = (needs && !find_pieces).then(|| (context, bfc_inline, block_origin));
        // A shrink-to-fit float can wrap differently at the reconstructed content width.
        if self.depth != 0 && lines.count > 1 && role == Role::Float {
            self.refusal = Some(Reason::Lines);
            return false;
        }
        if lines.height <= 0.0 {
            if !positions.is_empty() {
                let top = edge_top + placed_early.unwrap_or(0.0);
                let (left, top) = if is_all { (0.0, 0.0) } else { (edge_left, top) };
                self.place_atomics(atomics, positions.as_slice(), left, top);
            }
            return true;
        }
        let placed = placed_early.unwrap_or_else(|| self.place_lines(index));
        let y = edge_top + placed;
        if !positions.is_empty() {
            let (left, top) = if is_all { (0.0, 0.0) } else { (edge_left, y) };
            self.place_atomics(atomics, positions.as_slice(), left, top);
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
        self.records.note_paragraph_overflow(
            paragraph,
            lines.scroll,
            lines.ink,
            width,
            lines.height,
        );
        if !atomics.is_empty() {
            self.record_atomics(paragraph, atomics, block_basis);
        }
        if let Some(seen) = seen {
            self.record_exclusions(paragraph, seen, lines.height);
        }
        if has_positioned {
            self.position_run(run, paragraph, oofs.as_slice());
        }
        true
    }

    #[cold]
    #[inline(never)]
    fn find_lines_complex(
        &mut self,
        index: usize,
        run: &Run,
        style: u32,
        text: StyleId,
        width: f32,
        atomics: &[(u32, AtomicSpec)],
        placed_early: Option<f32>,
        floats_end: Option<f32>,
        box_edges: (f32, f32, f32),
        layout_origin: (f32, f32),
        border_inline: f32,
        block_basis: Option<f32>,
        positions: &mut Vec<AtomicPos>,
        oofs: &mut Vec<LineOof>,
    ) -> Option<Lines> {
        let (container, bfc_top, bfc_inline, context) = {
            let frame = &self.state.frames[index];
            (
                frame.node,
                frame.bfc_top,
                frame.bfc_inline,
                frame.context as usize,
            )
        };
        let placed = placed_early.unwrap_or(0.0);
        let block_origin = bfc_top + placed;
        let needs = floats_end.is_some_and(|end| block_origin < end);
        let entry = self.styles.get(style);
        if run.pieces.is_empty() || !run.positioned.is_empty() || !run.atomics.is_empty() {
            let mut specs: SmallVec<[AtomicSpec; 4]> = SmallVec::new();
            if !atomics.is_empty() {
                specs.extend(atomics.iter().map(|&(_, spec)| spec));
            }
            let pieces: &[Piece] = &run.pieces;
            let container_node = (!pieces.is_empty()).then_some(container);
            let buffer = if pieces.is_empty() {
                ""
            } else {
                self.styles.generated_buffer()
            };
            let band = if needs {
                let Some(floats) = self.state.floats.get_mut(context).and_then(|f| f.as_mut())
                else {
                    return None;
                };
                Some((floats.space_mut(), bfc_inline, block_origin))
            } else {
                None
            };
            Some(self.finder.find(
                self.doc,
                &entry.style,
                entry.address,
                text,
                &self.nodes,
                width,
                band,
                (!atomics.is_empty()).then(|| AtomicLayout {
                    specs: &specs,
                    origin: layout_origin,
                    border_inline,
                    positions: &mut *positions,
                    block_basis,
                }),
                &run.positioned,
                box_edges,
                oofs,
                container_node,
                pieces,
                buffer,
            ))
        } else {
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
                return None;
            };
            Some(lines)
        }
    }

    #[cold]
    #[inline(never)]
    fn record_atomics(
        &mut self,
        paragraph: u32,
        atomics: &[(u32, AtomicSpec)],
        block_basis: Option<f32>,
    ) {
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

    #[cold]
    #[inline(never)]
    fn record_exclusions(&mut self, paragraph: u32, seen: (usize, f32, f32), height: f32) {
        let (context, inline_origin, block_origin) = seen;
        let Some(floats) = self.state.floats.get(context).and_then(|f| f.as_ref()) else {
            return;
        };
        let list = floats.exclusions();
        if list.is_empty() {
            return;
        }
        let block_end = block_origin + height;
        // The band is one paragraph tall, so most floats of the context miss it.
        let out = &mut self.records.exclusions;
        let start = out.len() as u32;
        let mut len = 0u32;
        for exclusion in list {
            if !overlaps_band(exclusion, block_origin, block_end) {
                continue;
            }
            let mut moved = *exclusion;
            moved.rect.origin.inline -= inline_origin;
            moved.rect.origin.block -= block_origin;
            out.push(moved);
            len += 1;
        }
        if len > 0 {
            self.records.exclusion_ranges.push(ExclusionRange {
                paragraph,
                start,
                len,
            });
        }
    }

    /// Place the lines of a kept paragraph and write its record with the new y.
    #[inline(never)]
    fn kept_lines(
        &mut self,
        index: usize,
        run: &Run,
        first: NodeId,
        old: &ParagraphRecord,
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
        if !run.positioned.is_empty() {
            self.position_run(run, paragraph, &[]);
        }
        true
    }

    #[cold]
    #[inline(never)]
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
    #[inline(never)]
    fn place_lines(&mut self, index: usize) -> f32 {
        let line = Some(self.state.frames[index].style);
        let placed = self.place_top(
            index,
            Top {
                node: None,
                margin: 0.0,
                margin_strut: None,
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
    #[inline(never)]
    fn scan(
        &mut self,
        index: usize,
        container: NodeId,
        container_style: u32,
        container_flat: bool,
        has_blocks_flag: bool,
        is_generated: bool,
        run: &mut Run,
    ) {
        let white_space = self.styles.get(container_style).style.white_space;
        if is_generated {
            self.scan_generated(container, container_style, run);
        }
        let mut is_found = is_generated;
        let plain_tree = !container_flat && !self.doc.has_shadow_roots();
        while let Some(node) = run.next {
            let Some(links) = self.doc.links(node) else {
                break;
            };
            let (kind, next_sibling, parent) = (links.kind, links.next_sibling, links.parent);
            let mut inside = None;
            if kind == NodeKind::Text {
                if let Some(text) = self.doc.text(node).filter(|text| !text.is_empty()) {
                    if !is_found {
                        run.first = Some(node);
                        run.first_nested = parent != Some(container);
                        is_found = true;
                    }
                    if !is_blank(text, white_space) {
                        run.has_content = true;
                        run.joins = true;
                    }
                }
            } else if let Some(el) = self.doc.element(node) {
                let style = self.styles.of(el);
                let role = style.map_or(Role::None, |style| self.styles.get(style).role);
                if role == Role::Inline {
                    run.has_content = true;
                    if !is_found {
                        run.first = Some(node);
                        run.first_nested = parent != Some(container);
                        is_found = true;
                    }
                    self.scan_inline(node, style, run);
                    if run.split_at.is_some() {
                        break;
                    }
                } else {
                    let (step, brk) = self.scan_role(node, style, role, run);
                    inside = step;
                    if brk {
                        break;
                    }
                }
            }
            let next = if let Some(inside) = inside {
                Some(inside)
            } else if plain_tree {
                if next_sibling.is_some() {
                    next_sibling
                } else {
                    self.after_plain(container, parent)
                }
            } else {
                self.after(container, node, container_flat)
            };
            run.next = next;
        }
        // Behind generated text or an empty element, the old engine ends the line in front of an
        // out-of-flow box. That shows only if there are blocks, which put lines into boxes.
        let has_blocks = run.next.is_some() || has_blocks_flag;
        if let Some(split) = run.split.filter(|_| has_blocks) {
            run.next = Some(split);
        }
        if self
            .styles
            .pseudo_of(container_style, container, PseudoElement::After)
            == Some(Role::Inline)
        {
            self.scan_after(index, container, container_style, run);
        }
    }

    /// Next node behind a subtree of a plain tree, from the parent links of the node.
    fn after_plain(&self, container: NodeId, parent: Option<NodeId>) -> Option<NodeId> {
        let mut up = parent;
        while let Some(node) = up {
            if node == container {
                return None;
            }
            let links = self.doc.links(node)?;
            if links.next_sibling.is_some() {
                return links.next_sibling;
            }
            up = links.parent;
        }
        None
    }

    #[cold]
    #[inline(never)]
    fn scan_generated(&mut self, container: NodeId, style: u32, run: &mut Run) {
        if self.add_piece(container, style, true, &mut run.pieces) {
            run.obstacle = None;
        }
        // As `has_inline_content` in the old engine: only an empty inline ::before is no content.
        run.joins = !self
            .styles
            .piece(style, container, true)
            .is_some_and(|piece| {
                piece.start == piece.end
                    && self
                        .styles
                        .generated_style(piece.style)
                        .is_some_and(|style| {
                            style.display == DisplayMode::Inline && !style.has_inline_edges()
                        })
            });
    }

    #[cold]
    #[inline(never)]
    fn scan_role(
        &mut self,
        node: NodeId,
        style: Option<u32>,
        role: Role,
        run: &mut Run,
    ) -> (Option<NodeId>, bool) {
        match role {
            Role::Contents => {
                run.obstacle = run.obstacle.or(Some(Reason::Lines));
                let flat = style.is_some_and(|id| self.styles.get(id).flat);
                if flat
                    && (flat::is_details_island(self.doc, node) || flat::is_closed(self.doc, node))
                {
                    run.has_block = true;
                }
                (flat::first_child(self.doc, node, flat), false)
            }
            Role::Block => {
                run.split_at = Some(node);
                (None, true)
            }
            Role::OutOfFlow if run.joins || run.has_content => {
                if !run.joins && run.has_content {
                    run.split = run.split.or(Some(node));
                }
                run.positioned.push(node);
                (None, false)
            }
            Role::Float if run.joins => {
                run.has_float = true;
                (None, false)
            }
            _ => (None, true),
        }
    }

    #[cold]
    #[inline(never)]
    fn scan_after(&mut self, index: usize, container: NodeId, style: u32, run: &mut Run) {
        run.has_content = true;
        if run.next.is_some() {
            // Behind blocks the ::after has a line of its own after the last one.
            run.obstacle = run.obstacle.or(Some(Reason::Generated));
        } else if self.add_piece(container, style, false, &mut run.pieces) {
            self.state.frames[index].flags |= FRAME_END_TAKEN;
        } else {
            run.obstacle = run.obstacle.or(Some(Reason::Generated));
        }
    }

    /// Look for blocks and floats in an inline element.
    #[inline(never)]
    fn scan_inline(&mut self, root: NodeId, style: Option<u32>, run: &mut Run) {
        let Some(style_id) = style else {
            self.inline_atomic_candidate(root, None, false, run);
            run.joins = true;
            return;
        };
        let (display, flat, white_space) = {
            let entry = self.styles.get(style_id);
            (entry.style.display, entry.flat, entry.style.white_space)
        };
        // A missing or special element is never a plain inline box.
        let special = self.doc.element(root).is_none_or(is_special);
        let is_atomic = if display == DisplayMode::Inline {
            special && self.atomic_candidate(root, Some(style_id))
        } else {
            self.atomic_candidate(root, Some(style_id))
        };
        if display != DisplayMode::Inline || is_atomic {
            self.inline_atomic_candidate(root, Some(style_id), is_atomic, run);
            run.joins = true;
            return;
        }
        let obstacle = self.note_inline(root, style_id, display, flat, special, run);
        run.obstacle = run.obstacle.or(obstacle);
        run.flat |= flat;
        let mut next = self.first_child(root, flat);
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
                if role == Role::Inline {
                    if let Some(child_style) = style {
                        let special = is_special(el);
                        goes_inside = self.inline_child(
                            node,
                            child_style,
                            child_display,
                            child_flat,
                            special,
                            run,
                        );
                    }
                } else {
                    match Self::scan_inline_role(node, role, run) {
                        InlineRole::Descend => goes_inside = true,
                        InlineRole::Continue => {}
                        InlineRole::Return => return,
                    }
                }
            } else if let Some(text) = self.doc.text(node).filter(|_| !run.joins) {
                run.joins = !is_blank(text, white_space);
            }
            let inside = goes_inside
                .then(|| self.first_child(node, child_flat))
                .flatten();
            next = inside.or_else(|| self.after(root, node, run.flat));
        }
    }

    #[cold]
    #[inline(never)]
    fn scan_inline_role(node: NodeId, role: Role, run: &mut Run) -> InlineRole {
        match role {
            Role::Contents => {
                run.obstacle = run.obstacle.or(Some(Reason::Lines));
                InlineRole::Descend
            }
            Role::Float => {
                run.has_float = true;
                InlineRole::Continue
            }
            Role::Block => {
                run.split_at = Some(node);
                run.next = Some(node);
                InlineRole::Return
            }
            Role::Island => {
                run.has_block = true;
                InlineRole::Continue
            }
            Role::OutOfFlow => {
                run.positioned.push(node);
                InlineRole::Continue
            }
            _ => InlineRole::Continue,
        }
    }

    /// Handle an inline child of an inline element and say whether the scan descends into it.
    fn inline_child(
        &mut self,
        node: NodeId,
        child_style: u32,
        child_display: DisplayMode,
        child_flat: bool,
        special: bool,
        run: &mut Run,
    ) -> bool {
        let is_atomic = if child_display == DisplayMode::Inline && !special {
            false
        } else {
            self.atomic_candidate(node, Some(child_style))
        };
        let goes_inside = child_display == DisplayMode::Inline && !is_atomic;
        if goes_inside {
            let obstacle =
                self.note_inline(node, child_style, child_display, child_flat, special, run);
            run.obstacle = run.obstacle.or(obstacle);
        } else {
            self.inline_atomic_candidate(node, Some(child_style), is_atomic, run);
        }
        run.joins |= !goes_inside;
        goes_inside
    }

    /// Why the old engine has to lay out lines with this inline element. Without a reason, its
    /// style is noted for the lines. The caller has checked the display of `style`.
    fn note_inline(
        &mut self,
        node: NodeId,
        style: u32,
        display: DisplayMode,
        flat: bool,
        special: bool,
        run: &mut Run,
    ) -> Option<Reason> {
        if flat || special {
            return Some(Reason::Atomic(inline_key(
                self.doc.element(node),
                Some(display),
            )));
        }
        let entry = self.styles.get(style);
        if entry.pseudos & (HAS_BEFORE | HAS_AFTER) == 0 {
            self.finder.note_style(entry.address, &entry.style);
            return None;
        }
        if let Some(reason) = self.inline_pseudo_obstacle(node, style, run) {
            return Some(reason);
        }
        let entry = self.styles.get(style);
        self.finder.note_style(entry.address, &entry.style);
        None
    }

    /// The `::before` and `::after` of an inline element, asked only when it has one.
    #[cold]
    #[inline(never)]
    fn inline_pseudo_obstacle(
        &mut self,
        node: NodeId,
        style: u32,
        run: &mut Run,
    ) -> Option<Reason> {
        let before = self.styles.pseudo_of(style, node, PseudoElement::Before);
        let after = self.styles.pseudo_of(style, node, PseudoElement::After);
        if before.is_none() && after.is_none() {
            return None;
        }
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
        (!ok_before || !ok_after).then_some(Reason::Generated)
    }

    /// Leave the rest of a block to the old engine.
    pub(super) fn cut(&mut self, index: usize, caller: &'static str) {
        self.cut_for(index, Reason::Cut(caller));
    }

    pub(super) fn cut_for(&mut self, index: usize, why: Reason) {
        let Some(old) = self.live_cut(index, why) else {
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
        let Some(id) = self.islands.layout.box_id(node) else {
            self.refusal = Some(Reason::Float);
            return;
        };
        let record = self.records.blocks.len() as u32;
        let Some(old) = self.live_flow(index, id, Reason::Float, Some(record)) else {
            self.refusal = Some(Reason::Float);
            return;
        };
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
        let (parent, parent_width, parent_height, context) = (
            frame.record,
            frame.used.width,
            frame.used.height,
            frame.context as usize,
        );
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
            Err(reason) => match self.old_float_box(index, parent, node, &used, reason) {
                Some(found) => found,
                None => return,
            },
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
            self.records.has_floats = true;
        }
    }

    /// A float the sweep cannot lay out itself, placed from the old engine's box.
    #[cold]
    #[inline(never)]
    fn old_float_box(
        &mut self,
        index: usize,
        parent: u32,
        node: NodeId,
        used: &super::flow::Used,
        reason: String,
    ) -> Option<(u32, f32, f32)> {
        self.records.stats.leaf(reason);
        let old = match self.live_float(index, node, used, Reason::Float) {
            Some(old) => old,
            None => {
                if self.depth == 0 {
                    self.refusal = Some(Reason::Float);
                } else {
                    self.cut_float_context(index, Reason::Float);
                }
                return None;
            }
        };
        let record = self.push_island_at(parent, node, &old);
        Some((record, old.rect.width, old.rect.height))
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
        let (min_w, max_w, width_style, explicit, mode, sizing, available) = {
            let style = &self.styles.get(style_id).style;
            let min_w = bound_content(style.min_width(), Some(basis), pb_inline, style.box_sizing)
                .unwrap_or(0.0)
                .max(0.0);
            let max_w = bound_content(style.max_width(), Some(basis), pb_inline, style.box_sizing)
                .unwrap_or(f32::INFINITY)
                .max(min_w);
            let available = (basis - ms - me - pb_inline).max(0.0);
            let explicit = style
                .width
                .stretch_size(available, Some(basis))
                .or_else(|| bound_content(style.width, Some(basis), pb_inline, style.box_sizing));
            (
                min_w,
                max_w,
                style.width,
                explicit,
                style.writing_mode,
                style.box_sizing,
                available,
            )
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
                let max_content = intrinsic.max_content.max(intrinsic.min_content);
                let shrink = max_content.min(available).max(intrinsic.min_content);
                if width_style.is_auto_basis_calc() {
                    width_style.calc_size_auto(shrink, pb_inline, sizing, Some(basis))
                } else {
                    match width_style {
                        LengthPctAuto::MinContent => intrinsic.min_content,
                        LengthPctAuto::MaxContent => max_content,
                        LengthPctAuto::CalcSize { .. } => width_style
                            .calc_size_basis(
                                intrinsic.min_content,
                                max_content,
                                available,
                                Some(basis),
                            )
                            .unwrap_or(shrink),
                        _ => shrink,
                    }
                }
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
        self.records.blocks.push(
            BlockRecord {
                node,
                parent,
                end,
                flags: RECORD_ISLAND,
                x: old.rect.x,
                y: old.rect.y,
                width: old.rect.width,
                height: old.rect.height,
            },
            BlockCold {
                first_baseline: old.first_baseline,
                last_baseline: old.last_baseline,
                margin_top: old.margin_top,
                margin_bottom: old.margin_bottom,
                reach_top: 0.0,
                reach_bottom: old.rect.height,
                key: [0; 2],
            },
        )
    }

    /// Lay out a block whose width sizes from its content at that width, or `None` for the old
    /// engine. A float context, out-of-flow descendants and margins collapsing through stay with
    /// the old engine.
    fn fits_content_block(
        &mut self,
        index: usize,
        node: NodeId,
        style: u32,
    ) -> Option<(u32, Island)> {
        if self.doc.is_quirks_mode() || self.doc.is_terminal_mode() {
            return None;
        }
        let own = self.styles.get(style).style.clone();
        if !fits_content_width(&own)
            || self.doc.element(node).is_some_and(is_special)
            || flat::is_details_island(self.doc, node)
            || flat::is_closed(self.doc, node)
        {
            return None;
        }
        if self
            .floats_of(index)
            .is_some_and(|floats| !floats.is_empty() || floats.has_old())
        {
            return None;
        }
        let parent = &self.state.frames[index];
        let (parent_record, parent_width, parent_height) =
            (parent.record, parent.used.width, parent.used.pct_height);
        let parent_style = &self.styles.get(parent.style).style;
        let parent_dir = parent_style.direction;
        let align = parent_style.rare.as_ref().and_then(|rare| rare.block_align);
        let edges = resolve_edges(&own, parent_width, WritingMode::HorizontalTb, parent_dir);
        let (start, end) = (
            edges.logical.margin.inline_start,
            edges.logical.margin.inline_end,
        );
        let pb_inline = logical_inline_extent(&edges);
        let width = self.content_width(
            node,
            style,
            parent_width,
            parent_height,
            parent_dir,
            (pb_inline, start.unwrap_or(0.0), end.unwrap_or(0.0)),
        );
        let mut used =
            super::flow::resolve_in(&own, parent_width, parent_height, parent_dir, align);
        used.width = width;
        let (ms, me) = align_inline_margins(
            parent_width,
            width,
            used.edges_x,
            start,
            end,
            align.unwrap_or(AlignValue::Auto),
            true,
            WritingMode::HorizontalTb,
            parent_dir,
        );
        used.margin_left = match parent_dir {
            Direction::Ltr => ms,
            Direction::Rtl => me,
        };
        let edge_left = self.state.frames[index].used.edge_left;
        let mark = self.records.mark();
        let positioned = self.records.positioned.len();
        let record = match self.subtree(node, style, used) {
            Ok(record) => record,
            Err(_) => return None,
        };
        let Some(root) = self.records.blocks.get(record).copied() else {
            self.records.rollback(mark);
            return None;
        };
        let floats = (record + 1..root.end).any(|at| {
            self.records
                .blocks
                .get(at)
                .is_some_and(|block| block.flags & RECORD_FLOATED != 0)
        });
        if root.flags & (RECORD_THROUGH | RECORD_CUT | RECORD_ISLAND | RECORD_FLOATS_IN) != 0
            || floats
            || self.records.positioned.len() != positioned
        {
            self.records.rollback(mark);
            return None;
        }
        if let Some(root) = self.records.blocks.get_mut(record) {
            root.parent = parent_record;
            root.x = edge_left + used.margin_left + used.shift.0;
        }
        let root = self.records.blocks.get(record).copied()?;
        let cold = *self.records.blocks.cold(record)?;
        Some((
            record,
            Island {
                rect: root.rect(),
                margin_top: cold.margin_top,
                margin_bottom: cold.margin_bottom,
                through: None,
                first_baseline: cold.first_baseline,
                last_baseline: cold.last_baseline,
            },
        ))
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
        let mut flowed = self.flow_container(index, node, style);
        if flowed.is_none() && reason.is_none() {
            flowed = self.fits_content_block(index, node, style);
        }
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
            let Some(old) = self.live_block(index, node, style, key) else {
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
            margin_strut: None,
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
