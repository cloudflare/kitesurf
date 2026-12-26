// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Intrinsic inline widths of a block container from the DOM and its styles, without boxes.

use rustc_hash::FxHashMap;
use style::selector_parser::PseudoElement;
use wave_dom::{Document, NodeId};

use super::flat;
use super::generated::PieceText;
use super::island::OldLayout;
use super::replaced;
use super::styles::{is_special, nested_key, Role, Styles, STYLE_BIDI};
use super::width_store;
use crate::box_builder::{is_replaced_tag, shows_alt_text};
use crate::box_tree::BoxKind;
use crate::fc::table::Columns;
use crate::context::ConstraintSpace;
use crate::fc::block::{
    beside_floats_of, explicit_block_size, finalize_intrinsic, intrinsic_block_basis, is_oof,
    logical_block_extent, logical_inline_extent, ratio_border_box, ratio_inline_from_block,
    reproject_space, resolve_edges, style_uses_room, IntrinsicAccum,
};
use crate::fc::inline::{LineFinder, Lines, Piece, WidthsRequest};
use crate::geometry::{Direction, IntrinsicSizes, WritingMode};
use crate::style_extract::{
    AlignValue, BoxStyle, DisplayMode, FloatSide, LengthPct, LengthPctAuto, OverflowWrap,
};

const MAX_DEPTH: u32 = 64;

/// Why a block's intrinsic widths are not computed.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(super) enum Reason {
    Float,
    Flex,
    Grid,
    Table,
    Replaced,
    Control,
    Generated,
    Vertical,
    InlineBlock,
    Contents,
    Multicol,
    Paragraph,
    Depth,
    Width,
    Unsupported,
    Missing,
}

impl Reason {
    pub(super) fn from_index(index: u8) -> Option<Self> {
        REASONS.get(index as usize).map(|(reason, _)| *reason)
    }
}

pub(super) const REASONS: [(Reason, &str); 16] = [
    (Reason::Float, "float"),
    (Reason::Flex, "flex"),
    (Reason::Grid, "grid"),
    (Reason::Table, "table"),
    (Reason::Replaced, "replaced"),
    (Reason::Control, "control"),
    (Reason::Generated, "generated"),
    (Reason::Vertical, "vertical"),
    (Reason::InlineBlock, "inline-block"),
    (Reason::Contents, "contents"),
    (Reason::Multicol, "multicol"),
    (Reason::Paragraph, "paragraph"),
    (Reason::Depth, "depth"),
    (Reason::Width, "width"),
    (Reason::Unsupported, "unsupported"),
    (Reason::Missing, "missing"),
];

/// The parts of a constraint space that intrinsic widths read.
pub(super) type SpaceKey = [u32; 8];

pub(super) fn space_key(space: &ConstraintSpace, width: bool) -> SpaceKey {
    let bits = |value: Option<f32>| {
        if width {
            value.map_or(u32::MAX, f32::to_bits)
        } else {
            u32::MAX
        }
    };
    [
        bits(space.pct_inline),
        if width {
            space.available.inline.to_bits()
        } else {
            u32::MAX
        },
        bits(space.pct_block),
        bits(space.fixed_block),
        u32::from(width && space.definite_block) | (u32::from(space.ignore_preferred_inline) << 1),
        space.writing_mode as u32,
        u32::from(space.direction == Direction::Rtl),
        u32::from(space.quirks_mode),
    ]
}

/// Results by block, style and constraint space. The store keeps them across layouts.
pub(super) type Cache = width_store::WidthStore;

pub(super) trait Containers {
    fn table<'a, 's, 'f, 'c, 'd>(
        &mut self,
        walk: &mut Walk<'a, 's, 'f, 'c, 'd>,
        node: NodeId,
        space: &ConstraintSpace,
    ) -> Option<IntrinsicSizes>;
    fn grid<'a, 's, 'f, 'c, 'd>(
        &mut self,
        walk: &mut Walk<'a, 's, 'f, 'c, 'd>,
        node: NodeId,
        space: &ConstraintSpace,
    ) -> Option<IntrinsicSizes>;
}

pub(super) struct Host<'a, 'd> {
    pub layout: OldLayout<'a>,
    pub containers: &'d mut dyn Containers,
    pub table_columns: Option<&'d mut FxHashMap<crate::BoxId, Columns>>,
}

pub(super) struct Walk<'a, 's, 'f, 'c, 'd> {
    doc: &'a Document,
    styles: &'s mut Styles<'a>,
    finder: &'f mut LineFinder<'c>,
    cache: &'f mut Cache,
    layout: Option<OldLayout<'a>>,
    containers: Option<&'d mut dyn Containers>,
    table_columns: Option<&'d mut FxHashMap<crate::BoxId, Columns>>,
    run: Vec<NodeId>,
    pending: Vec<NodeId>,
    inline_stack: Vec<NodeId>,
    /// Scratch of `flush`: the run's pieces, its atomics, and the atomic walk's stack.
    pieces: Vec<Piece>,
    atomics: Vec<(NodeId, f32, f32)>,
    atomics_stack: Vec<NodeId>,
    depth: u32,
    reads_room: bool,
    cell_line: Option<Lines>,
}

struct BlockInfo<'a> {
    node: NodeId,
    style_id: u32,
    address: usize,
    mode: WritingMode,
    dir: Direction,
    child_space: &'a ConstraintSpace,
}

struct FlexItems<'w, 'a, 's, 'f, 'c, 'd> {
    walk: &'w mut Walk<'a, 's, 'f, 'c, 'd>,
    nodes: Vec<NodeId>,
    ids: Vec<u32>,
    kinds: Vec<BoxKind>,
}

/// Content-box min-content and max-content inline widths of the block `node`.
pub(super) fn widths_with<'a>(
    doc: &'a Document,
    styles: &mut Styles<'a>,
    finder: &mut LineFinder<'_>,
    cache: &mut Cache,
    host: Option<Host<'a, '_>>,
    node: NodeId,
    space: &ConstraintSpace,
) -> Result<IntrinsicSizes, Reason> {
    widths_line(doc, styles, finder, cache, host, node, space).0
}

fn widths_line<'a>(
    doc: &'a Document,
    styles: &mut Styles<'a>,
    finder: &mut LineFinder<'_>,
    cache: &mut Cache,
    host: Option<Host<'a, '_>>,
    node: NodeId,
    space: &ConstraintSpace,
) -> (Result<IntrinsicSizes, Reason>, Option<Lines>, bool) {
    let (layout, containers, table_columns) = match host {
        Some(host) => (Some(host.layout), Some(host.containers), host.table_columns),
        None => (None, None, None),
    };
    let mut walk = Walk {
        doc,
        styles,
        finder,
        cache,
        layout,
        containers,
        table_columns,
        run: Vec::new(),
        pending: Vec::new(),
        inline_stack: Vec::new(),
        pieces: Vec::new(),
        atomics: Vec::new(),
        atomics_stack: Vec::new(),
        depth: 0,
        reads_room: false,
        cell_line: None,
    };
    let result = walk.at(node, space);
    (result, walk.cell_line, walk.reads_room)
}

type SavedLine = ((u32, u32), NodeId);
type CellWidths = (IntrinsicSizes, Option<SavedLine>, bool);

/// Content-box min-content and max-content inline widths of a table cell, as
/// `fc::table::measure_cell_content` finds them: a px width does not replace the content size.
/// Text and inline children, or plain in-flow block children, answer; the rest refuse.
pub(super) fn cell_widths<'a>(
    doc: &'a Document,
    styles: &mut Styles<'a>,
    finder: &mut LineFinder<'_>,
    cache: &mut Cache,
    node: NodeId,
    space: &ConstraintSpace,
) -> Result<CellWidths, Reason> {
    if space.quirks_mode {
        return Err(Reason::Unsupported);
    }
    let el = doc.element(node).ok_or(Reason::Unsupported)?;
    if is_replaced_tag(el) {
        return Err(Reason::Replaced);
    }
    let style_id = styles.of(el).ok_or(Reason::Missing)?;
    special_child(styles, node, style_id, el)?;
    let (display, mode, width, bounds, flat, aspect, contain) = {
        let entry = styles.get(style_id);
        let style = &entry.style;
        (
            style.display,
            style.writing_mode,
            style.width,
            matches!(
                style.min_width(),
                LengthPctAuto::Auto | LengthPctAuto::Px(_)
            ) && matches!(
                style.max_width(),
                LengthPctAuto::Auto | LengthPctAuto::Px(_)
            ),
            entry.flat,
            style.aspect_ratio().is_some(),
            style.has_inline_size_containment(),
        )
    };
    if display != DisplayMode::TableCell || !bounds || aspect || contain {
        return Err(Reason::Unsupported);
    }
    if mode.is_vertical() {
        return Err(Reason::Vertical);
    }
    // A percentage width takes the old child loop, which holds no children for a cell of inline
    // content.
    let ignore = match width {
        LengthPctAuto::Auto => false,
        LengthPctAuto::Px(_) | LengthPctAuto::Percent(_) => true,
        _ => return Err(Reason::Width),
    };
    let mut only_text = None;
    let mut child_count = 0usize;
    let mut next = flat::first_child(doc, node, flat);
    while let Some(child) = next {
        next = flat::after(doc, node, child, flat);
        child_count += 1;
        if let Some(text) = doc.text(child) {
            let visible = !text.is_empty()
                && !text
                    .bytes()
                    .all(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0c));
            only_text = (child_count == 1 && visible).then_some(child);
            continue;
        }
        only_text = None;
        let Some(child_el) = doc.element(child) else {
            continue;
        };
        if is_replaced_tag(child_el) {
            return Err(Reason::Replaced);
        }
        let child_id = styles.of(child_el).ok_or(Reason::Missing)?;
        special_child(styles, child, child_id, child_el)?;
        let entry = styles.get(child_id);
        if entry.flat {
            return Err(Reason::Unsupported);
        }
        let style = &entry.style;
        let (child_display, child_float, child_vertical, child_block_bad) = (
            style.display,
            style.float,
            style.writing_mode.is_vertical(),
            style.margin.iter().any(|value| value.has_percentage())
                || style
                    .padding()
                    .iter()
                    .any(|value| !matches!(value, LengthPct::Px(_)))
                || style.aspect_ratio().is_some(),
        );
        if child_display == DisplayMode::None || is_oof(style) {
            continue;
        }
        if child_float != FloatSide::None {
            return Err(Reason::Float);
        }
        if child_vertical {
            return Err(Reason::Vertical);
        }
        match child_display {
            DisplayMode::Inline | DisplayMode::InlineBlock | DisplayMode::InlineFlex => {}
            DisplayMode::Block | DisplayMode::FlowRoot | DisplayMode::ListItem => {
                // Percentages of a child count from the table, not from the cell.
                if child_block_bad {
                    return Err(Reason::Unsupported);
                }
            }
            DisplayMode::Flex => return Err(Reason::Flex),
            DisplayMode::Grid => return Err(Reason::Grid),
            DisplayMode::Contents => return Err(Reason::Contents),
            _ => return Err(Reason::Table),
        }
    }
    let mut own = space.clone();
    own.ignore_preferred_inline |= ignore;
    let (result, line, read) = widths_line(doc, styles, finder, cache, None, node, &own);
    let sizes = result?;
    let line = line.filter(|_| {
        only_text.is_some()
            && {
                let entry = styles.get(style_id);
                let style = &entry.style;
                !entry.flat
                    && entry.flags & STYLE_BIDI == 0
                    && nested_key(style).is_none()
                    && matches!(
                        style.align_content(),
                        AlignValue::Normal | AlignValue::LastBaseline
                    )
                    && !matches!(style.overflow_wrap, OverflowWrap::BreakWord)
            }
            && !flat::is_details_island(doc, node)
            && !flat::is_closed(doc, node)
    });
    let line = line.map(|_| (finder.save_cell_items(), only_text.unwrap_or(node)));
    Ok((sizes, line, read))
}

impl<'a, 's, 'f, 'c, 'd> Walk<'a, 's, 'f, 'c, 'd> {
    pub(super) fn layout(&self) -> Option<OldLayout<'a>> {
        self.layout
    }

    pub(super) fn doc(&self) -> &'a Document {
        self.doc
    }

    /// Whether a replaced element shows its alt text, which the old engine lays out.
    fn alt_refused(&self, node: NodeId, el: &wave_dom::element::ElementData) -> bool {
        is_replaced_tag(el) && shows_alt_text(self.doc, node, el)
    }

    pub(super) fn save_columns(&mut self, id: crate::BoxId, columns: Columns) {
        if let Some(cache) = self.table_columns.as_deref_mut() {
            cache.insert(id, columns);
        }
    }

    pub(super) fn at_node(
        &mut self,
        node: NodeId,
        space: &ConstraintSpace,
    ) -> Result<IntrinsicSizes, Reason> {
        self.nested(node, space)
    }

    pub(super) fn cell_widths_at(
        &mut self,
        node: NodeId,
        space: &ConstraintSpace,
    ) -> Result<(f32, f32), Reason> {
        let (sizes, _, read) = cell_widths(
            self.doc,
            &mut *self.styles,
            &mut *self.finder,
            &mut *self.cache,
            node,
            space,
        )?;
        self.reads_room |= read;
        Ok((sizes.min_content, sizes.max_content))
    }

    /// The inline basis of a space whose value a room-dependent property reads.
    fn basis(&mut self, space: &ConstraintSpace) -> f32 {
        match space.pct_inline {
            Some(value) => value.max(0.0),
            None => {
                self.reads_room = true;
                space.available.inline.max(0.0)
            }
        }
    }

    fn at(&mut self, node: NodeId, space: &ConstraintSpace) -> Result<IntrinsicSizes, Reason> {
        if self.depth >= MAX_DEPTH {
            return Err(Reason::Depth);
        }
        let doc = self.doc;
        let el = doc.element(node);
        let style_id = el.and_then(|el| self.styles.of(el));
        let style_hash = style_id.map(|id| self.styles.get(id).hash);
        if let Some(style_hash) = style_hash {
            let free = width_store::own_key(node, space, style_hash, false);
            if let Some(result) = self.cache.get(node, free) {
                self.cache.hits += 1;
                return result;
            }
            let full = width_store::own_key(node, space, style_hash, true);
            if let Some(result) = self.cache.get(node, full) {
                self.cache.hits += 1;
                self.reads_room = true;
                return result;
            }
        }
        self.cache.misses += 1;
        let saved = self.reads_room;
        self.reads_room = false;
        let result = self.compute(node, el, style_id, space);
        if let (Err(reason), Some(id)) = (&result, style_id) {
            let kind = refusal_kind(self.doc, self.styles, node, id);
            self.cache.note_refusal(kind, *reason);
        }
        let read = self.reads_room;
        self.reads_room = saved || read;
        if let (Some(style_hash), Ok(_)) = (style_hash, &result) {
            let key = width_store::own_key(node, space, style_hash, read);
            self.cache.put(node, key, result);
        }
        result
    }

    fn nested(&mut self, node: NodeId, space: &ConstraintSpace) -> Result<IntrinsicSizes, Reason> {
        self.depth += 1;
        let result = self.at(node, space);
        self.depth -= 1;
        result
    }

    fn has_shown_pseudo(&mut self, node: NodeId, style_id: u32) -> bool {
        [PseudoElement::Before, PseudoElement::After]
            .into_iter()
            .any(|pseudo| self.styles.pseudo_box(style_id, node, pseudo).is_some())
    }

    fn push_piece(
        &mut self,
        piece: PieceText,
        node: NodeId,
        after: bool,
        pieces: &mut Vec<Piece>,
    ) -> Result<(), Reason> {
        let Walk { styles, finder, .. } = self;
        let Some(text_style) = styles.generated_style(piece.style) else {
            return Err(Reason::Generated);
        };
        finder.note_style(piece.address, text_style);
        pieces.push(Piece {
            node,
            after,
            start: piece.start,
            end: piece.end,
            style: piece.address,
        });
        Ok(())
    }

    fn add_pseudo_piece(
        &mut self,
        node: NodeId,
        style_id: u32,
        pseudo: PseudoElement,
        pieces: &mut Vec<Piece>,
    ) -> Result<(), Reason> {
        let Some(info) = self.styles.pseudo_box(style_id, node, pseudo) else {
            return Ok(());
        };
        match info.role {
            Role::OutOfFlow => return Ok(()),
            Role::Inline => {}
            _ => return Err(Reason::Generated),
        }
        if info.edges || !matches!(info.display, DisplayMode::Inline | DisplayMode::InlineBlock) {
            return Err(Reason::Generated);
        }
        let after = pseudo == PseudoElement::After;
        let Some(piece) = self.styles.piece(style_id, node, !after) else {
            return if info.image {
                Err(Reason::Generated)
            } else {
                Ok(())
            };
        };
        if piece.reads_counter {
            return Err(Reason::Generated);
        }
        self.push_piece(piece, node, after, pieces)
    }

    fn add_marker_piece(
        &mut self,
        node: NodeId,
        style_id: u32,
        pieces: &mut Vec<Piece>,
    ) -> Result<(), Reason> {
        let (list_item, inside) = {
            let style = &self.styles.get(style_id).style;
            (
                style.display == DisplayMode::ListItem || style.is_inline_list_item(),
                style.list_style_inside()
                    || (style.is_inline_list_item() && style.display != DisplayMode::InlineBlock),
            )
        };
        if !list_item || !inside {
            return Ok(());
        }
        let piece = self
            .styles
            .marker_piece(node)
            .map_err(|_| Reason::Generated)?;
        piece.map_or(Ok(()), |piece| self.push_piece(piece, node, false, pieces))
    }

    fn container_pieces(
        &mut self,
        node: NodeId,
        style_id: u32,
        before: bool,
    ) -> Result<Vec<Piece>, Reason> {
        let mut pieces = Vec::new();
        if before {
            self.add_pseudo_piece(node, style_id, PseudoElement::Before, &mut pieces)?;
            self.add_marker_piece(node, style_id, &mut pieces)?;
        } else {
            self.add_pseudo_piece(node, style_id, PseudoElement::After, &mut pieces)?;
        }
        Ok(pieces)
    }

    fn collect_inline_element(
        &mut self,
        node: NodeId,
        style_id: u32,
        pieces: &mut Vec<Piece>,
    ) -> Result<(), Reason> {
        let (display, flat) = {
            let entry = self.styles.get(style_id);
            (entry.style.display, entry.flat)
        };
        if !matches!(display, DisplayMode::Inline | DisplayMode::Contents) {
            return Ok(());
        }
        if display == DisplayMode::Contents && self.has_shown_pseudo(node, style_id) {
            return Err(Reason::Generated);
        }
        if display == DisplayMode::Inline {
            self.add_pseudo_piece(node, style_id, PseudoElement::Before, pieces)?;
        }
        let mut next = flat::first_child(self.doc, node, flat);
        while let Some(child) = next {
            next = flat::after(self.doc, node, child, flat);
            let Some(el) = self.doc.element(child) else {
                continue;
            };
            let child_id = self.styles.of(el).ok_or(Reason::Missing)?;
            self.collect_inline_element(child, child_id, pieces)?;
        }
        if display == DisplayMode::Inline {
            self.add_pseudo_piece(node, style_id, PseudoElement::After, pieces)?;
        }
        Ok(())
    }

    fn replaced(
        &mut self,
        node: NodeId,
        style_id: u32,
        space: &ConstraintSpace,
    ) -> Result<IntrinsicSizes, Reason> {
        let Walk {
            doc,
            styles,
            finder,
            ..
        } = self;
        let style = &styles.get(style_id).style;
        let meta = replaced::meta(doc, node, style, finder.text).map_err(|_| Reason::Missing)?;
        let (min, max) = replaced::intrinsic(style, &meta, space);
        Ok(IntrinsicSizes {
            min_content: min,
            max_content: max,
        })
    }

    fn atomic_content(
        &mut self,
        node: NodeId,
        style_id: u32,
        space: &ConstraintSpace,
    ) -> Result<IntrinsicSizes, Reason> {
        if self.doc.element(node).is_some_and(is_replaced_tag) {
            self.replaced(node, style_id, space)
        } else {
            self.nested(node, space)
        }
    }

    fn atomic_margin_box(
        &mut self,
        node: NodeId,
        style_id: u32,
        space: &ConstraintSpace,
        mode: WritingMode,
        dir: Direction,
    ) -> Result<(f32, f32), Reason> {
        if self.doc.element(node).is_some_and(is_replaced_tag) {
            let Walk {
                doc,
                styles,
                finder,
                ..
            } = self;
            let style = &styles.get(style_id).style;
            let meta =
                replaced::meta(doc, node, style, finder.text).map_err(|_| Reason::Missing)?;
            let size = crate::fc::replaced_oof::natural_size_in(style, &meta, space);
            let logical = size.to_logical(mode);
            let (outer_pb, margins) = outer_inline(style, mode, dir);
            let max = logical.inline + margins[0] + margins[1];
            let saved = if crate::fc::replaced_oof::has_percent_inline_size(style, mode) {
                (logical.inline - outer_pb).max(0.0)
            } else {
                0.0
            };
            return Ok((max - saved, max));
        }
        let intrinsic = self.atomic_content(node, style_id, space)?;
        let style = &self.styles.get(style_id).style;
        let (outer_pb, margins) = outer_inline(style, mode, dir);
        let outer_m = margins[0] + margins[1];
        let min = intrinsic.min_content.max(0.0) + outer_pb + outer_m;
        let max = intrinsic.max_content.max(intrinsic.min_content).max(0.0) + outer_pb + outer_m;
        Ok((min, max))
    }

    fn collect_atomics(
        &mut self,
        nodes: &[NodeId],
        space: &ConstraintSpace,
        mode: WritingMode,
        dir: Direction,
        out: &mut Vec<(NodeId, f32, f32)>,
    ) -> Result<(), Reason> {
        let mut stack = std::mem::take(&mut self.atomics_stack);
        stack.clear();
        stack.extend_from_slice(nodes);
        let result = self.collect_atomics_work(&mut stack, space, mode, dir, out);
        self.atomics_stack = stack;
        result
    }

    #[inline(never)]
    fn collect_atomics_work(
        &mut self,
        stack: &mut Vec<NodeId>,
        space: &ConstraintSpace,
        mode: WritingMode,
        dir: Direction,
        out: &mut Vec<(NodeId, f32, f32)>,
    ) -> Result<(), Reason> {
        while let Some(node) = stack.pop() {
            let Some(el) = self.doc.element(node) else {
                continue;
            };
            let style_id = self.styles.of(el).ok_or(Reason::Missing)?;
            let display = self.styles.get(style_id).style.display;
            if display == DisplayMode::None {
                continue;
            }
            if self.alt_refused(node, el) {
                return Err(Reason::Replaced);
            }
            if is_replaced_tag(el)
                || matches!(display, DisplayMode::InlineBlock | DisplayMode::InlineFlex)
            {
                let (min, max) = self.atomic_margin_box(node, style_id, space, mode, dir)?;
                out.push((node, min, max));
                continue;
            }
            if matches!(display, DisplayMode::Inline | DisplayMode::Contents) {
                let flat = self.styles.get(style_id).flat;
                stack.extend(std::iter::successors(
                    flat::first_child(self.doc, node, flat),
                    |&child| flat::after(self.doc, node, child, flat),
                ));
            }
        }
        Ok(())
    }

    fn check_inline(&mut self, node: NodeId) -> Result<(), Reason> {
        let mut stack = std::mem::take(&mut self.inline_stack);
        stack.clear();
        stack.push(node);
        let result = (|| -> Result<(), Reason> {
            while let Some(current) = stack.pop() {
                let Some(el) = self.doc.element(current) else {
                    continue;
                };
                let style_id = self.styles.of(el).ok_or(Reason::Missing)?;
                let (display, oof) = {
                    let style = &self.styles.get(style_id).style;
                    (style.display, is_oof(style))
                };
                if display == DisplayMode::None {
                    continue;
                }
                if oof {
                    return Err(Reason::Unsupported);
                }
                special_child(&mut self.styles, current, style_id, el)?;
                if self.styles.get(style_id).flat {
                    return Err(Reason::Unsupported);
                }
                if self.alt_refused(current, el) {
                    return Err(Reason::Replaced);
                }
                if self.styles.has_first_styles(current) {
                    return Err(Reason::Generated);
                }
                if is_replaced_tag(el) {
                    continue;
                }
                if matches!(display, DisplayMode::InlineBlock | DisplayMode::InlineFlex) {
                    continue;
                }
                if !matches!(display, DisplayMode::Contents | DisplayMode::Inline) {
                    return Err(Reason::Unsupported);
                }
                let flat = self.styles.get(style_id).flat;
                stack.extend(std::iter::successors(
                    flat::first_child(self.doc, current, flat),
                    |&child| flat::after(self.doc, current, child, flat),
                ));
            }
            Ok(())
        })();
        self.inline_stack = stack;
        result
    }

    fn flush(
        &mut self,
        block: &BlockInfo<'_>,
        has_block: bool,
        accum: &mut IntrinsicAccum,
        start: &[Piece],
        end: &[Piece],
    ) -> Result<(), Reason> {
        let mut nodes = std::mem::take(&mut self.run);
        let mut pieces = std::mem::take(&mut self.pieces);
        let mut atomics = std::mem::take(&mut self.atomics);
        pieces.clear();
        atomics.clear();
        let result = self.flush_run(
            block,
            has_block,
            accum,
            start,
            end,
            &mut nodes,
            &mut pieces,
            &mut atomics,
        );
        nodes.clear();
        self.run = nodes;
        self.pieces = pieces;
        self.atomics = atomics;
        result
    }

    /// Measure the run in `nodes` and fold its widths into `accum`. The scratch buffers belong
    /// to the caller and come back empty.
    fn flush_run(
        &mut self,
        block: &BlockInfo<'_>,
        has_block: bool,
        accum: &mut IntrinsicAccum,
        start: &[Piece],
        end: &[Piece],
        nodes: &mut Vec<NodeId>,
        pieces: &mut Vec<Piece>,
        atomics: &mut Vec<(NodeId, f32, f32)>,
    ) -> Result<(), Reason> {
        if nodes.is_empty() && start.is_empty() && end.is_empty() {
            return Ok(());
        }
        let only_ws = start.is_empty() && end.is_empty() && {
            let style = &self.styles.get(block.style_id).style;
            nodes.iter().all(|&child| {
                self.doc
                    .text(child)
                    .is_some_and(|text| is_collapsible_ws(text, style))
            })
        };
        if has_block && only_ws {
            return Ok(());
        }
        pieces.extend_from_slice(start);
        for &node in nodes.iter() {
            let Some(el) = self.doc.element(node) else {
                continue;
            };
            let style_id = self.styles.of(el).ok_or(Reason::Missing)?;
            self.collect_inline_element(node, style_id, pieces)?;
        }
        pieces.extend_from_slice(end);
        let breaks_word =
            self.styles.get(block.style_id).style.overflow_wrap == OverflowWrap::BreakWord;
        if breaks_word {
            self.reads_room = true;
        }
        let mut atomic_space = block.child_space.clone();
        atomic_space.pct_inline = None;
        atomic_space.available.inline = f32::INFINITY;
        atomic_space.ignore_preferred_inline = false;
        atomic_space.definite_block = false;
        self.collect_atomics(
            nodes.as_slice(),
            &atomic_space,
            block.mode,
            block.dir,
            atomics,
        )?;
        let mut answer = |node: NodeId, _space: &ConstraintSpace| {
            atomics
                .iter()
                .find(|(known, _, _)| *known == node)
                .map(|(_, min, max)| (*min, *max))
        };
        let mut is_atomic =
            |node: NodeId, _style: &BoxStyle| atomics.iter().any(|(known, _, _)| *known == node);
        let Walk {
            doc,
            styles,
            finder,
            cell_line,
            ..
        } = self;
        let text_style = {
            let entry = styles.get_mut(block.style_id);
            match entry.text {
                Some(text) => text,
                None => {
                    let text = finder.text_style(&entry.style);
                    entry.text = Some(text);
                    text
                }
            }
        };
        let style = &styles.get(block.style_id).style;
        let buffer = styles.generated_buffer();
        let request = WidthsRequest {
            doc,
            style,
            style_addr: block.address,
            text_style,
            nodes: nodes.as_slice(),
            container: Some(block.node),
            pieces: pieces.as_slice(),
            buffer,
            space: block.child_space,
            answer: &mut answer,
            is_atomic: &mut is_atomic,
        };
        let (sizes, line) = finder.widths(request).ok_or(Reason::Paragraph)?;
        if line.is_some() {
            *cell_line = line;
        }
        let min = sizes.min_content.max(0.0);
        let max = sizes.max_content.max(sizes.min_content).max(0.0);
        accum.min = accum.min.max(min);
        accum.max = accum.max.max(max);
        Ok(())
    }

    fn flex_widths(
        &mut self,
        node: NodeId,
        style_id: u32,
        space: &ConstraintSpace,
    ) -> Result<IntrinsicSizes, Reason> {
        let style = self.styles.get(style_id).style.clone();
        let mut nodes = Vec::new();
        let mut ids = Vec::new();
        let mut kinds = Vec::new();
        let mut next = flat::first_child(self.doc, node, self.styles.get(style_id).flat);
        while let Some(child) = next {
            next = flat::after(self.doc, node, child, self.styles.get(style_id).flat);
            if let Some(text) = self.doc.text(child) {
                if is_collapsible_ws(text, &style) {
                    continue;
                }
                return Err(Reason::Flex);
            }
            let Some(el) = self.doc.element(child) else {
                continue;
            };
            let child_id = self.styles.of(el).ok_or(Reason::Missing)?;
            special_child(&mut self.styles, child, child_id, el)?;
            if self.alt_refused(child, el) {
                return Err(Reason::Replaced);
            }
            if self.styles.get(child_id).flat {
                return Err(Reason::Unsupported);
            }
            let kind = {
                let child_style = &self.styles.get(child_id).style;
                if child_style.display == DisplayMode::None || is_oof(child_style) {
                    continue;
                }
                if is_replaced_tag(el) {
                    BoxKind::Replaced
                } else {
                    flex_kind(child_style)?
                }
            };
            nodes.push(child);
            ids.push(child_id);
            kinds.push(kind);
        }
        let container = super::flex::Container {
            style: &style,
            inline: 0.0,
            block: None,
            resolved_limits: None,
            pct_block: space.pct_block,
            origin: (0.0, 0.0),
            edges: 0.0,
            physical: crate::geometry::PhysicalSize::default(),
            main_reverse: false,
            cross_reverse: false,
        };
        let mut items = FlexItems {
            walk: self,
            nodes,
            ids,
            kinds,
        };
        let mut reads = false;
        let (min, max) = container.intrinsic(&mut items, space, &mut reads)?;
        self.reads_room |= reads;
        Ok(IntrinsicSizes {
            min_content: min,
            max_content: max,
        })
    }

    fn compute(
        &mut self,
        node: NodeId,
        el: Option<&'a wave_dom::element::ElementData>,
        style_id: Option<u32>,
        space: &ConstraintSpace,
    ) -> Result<IntrinsicSizes, Reason> {
        let el = el.ok_or(Reason::Unsupported)?;
        let style_id = style_id.ok_or(Reason::Missing)?;
        let (display, uses_room) = {
            let entry = self.styles.get(style_id);
            (entry.style.display, style_uses_room(&entry.style))
        };
        if uses_room {
            self.reads_room = true;
        }
        if self.styles.has_first_styles(node) {
            return Err(Reason::Generated);
        }
        if is_replaced_tag(el) {
            if self.alt_refused(node, el) {
                return Err(Reason::Replaced);
            }
            if self.has_shown_pseudo(node, style_id) {
                return Err(Reason::Generated);
            }
            return self.replaced(node, style_id, space);
        }
        if matches!(display, DisplayMode::Flex | DisplayMode::InlineFlex) {
            if self.has_shown_pseudo(node, style_id) {
                return Err(Reason::Generated);
            }
            return self.flex_widths(node, style_id, space);
        }
        if matches!(
            display,
            DisplayMode::Table
                | DisplayMode::InlineTable
                | DisplayMode::Grid
                | DisplayMode::InlineGrid
        ) {
            if self.has_shown_pseudo(node, style_id) {
                return Err(Reason::Generated);
            }
            let mut containers = self.containers.take();
            let result = match containers.as_deref_mut() {
                Some(c) => {
                    if matches!(display, DisplayMode::Grid | DisplayMode::InlineGrid) {
                        c.grid(self, node, space)
                    } else {
                        c.table(self, node, space)
                    }
                }
                None => None,
            };
            self.containers = containers;
            return result.ok_or(
                if matches!(display, DisplayMode::Grid | DisplayMode::InlineGrid) {
                    Reason::Grid
                } else {
                    Reason::Table
                },
            );
        }
        let (mode, dir, address, kind, edges_room) = {
            let entry = self.styles.get(style_id);
            let style = &entry.style;
            if style.writing_mode.is_vertical() {
                return Err(Reason::Vertical);
            }
            if style.is_multicol() {
                return Err(Reason::Multicol);
            }
            if !plain_width(style.width)
                || !plain_width(style.min_width())
                || !plain_width(style.max_width())
            {
                return Err(Reason::Width);
            }
            let edges_room = style
                .padding()
                .iter()
                .any(|value| !matches!(value, LengthPct::Px(_)))
                || style.margin.iter().any(|value| value.has_percentage());
            (
                style.writing_mode,
                style.direction,
                entry.address,
                kind_of(style)?,
                edges_room,
            )
        };
        let local_space;
        let space = if space.writing_mode != mode || space.direction != dir {
            local_space = reproject_space(space, mode, dir);
            &local_space
        } else {
            space
        };
        let basis = if edges_room { self.basis(space) } else { 0.0 };
        let (pb_inline, pb_block, explicit_block, containment, pct_block) = {
            let style = &self.styles.get(style_id).style;
            let edges = resolve_edges(style, basis, mode, dir);
            let pb_block = logical_block_extent(&edges);
            (
                logical_inline_extent(&edges),
                pb_block,
                explicit_block_size(style, space, pb_block, mode),
                style
                    .has_inline_size_containment()
                    .then(|| style.contain_intrinsic_inline(mode)),
                intrinsic_block_basis(kind, style, space, pb_block, mode),
            )
        };
        let mut child_space = space.clone();
        child_space.pct_block = pct_block;
        child_space.definite_block = false;
        child_space.orthogonal = false;
        child_space.ignore_preferred_inline = false;
        let mut accum = IntrinsicAccum::default();
        let (start_pieces, end_pieces) = if containment.is_some() {
            (Vec::new(), Vec::new())
        } else {
            (
                self.container_pieces(node, style_id, true)?,
                self.container_pieces(node, style_id, false)?,
            )
        };
        let (mut has_block, mut has_inline) =
            (false, !start_pieces.is_empty() || !end_pieces.is_empty());
        if let Some(intrinsic) = containment {
            accum.min = intrinsic;
            accum.max = intrinsic;
        } else {
            let flat = self.styles.get(style_id).flat;
            let base = self.pending.len();
            push_flat_children(self.doc, node, flat, &mut self.pending);
            let mut first = true;
            while self.pending.len() > base {
                let Some(child) = self.pending.pop() else {
                    break;
                };
                if self.doc.text(child).is_some() {
                    self.run.push(child);
                    has_inline = true;
                    continue;
                }
                let Some(el) = self.doc.element(child) else {
                    continue;
                };
                let child_id = self.styles.of(el).ok_or(Reason::Missing)?;
                special_child(&mut self.styles, child, child_id, el)?;
                if self.alt_refused(child, el) {
                    return Err(Reason::Replaced);
                }
                let (display, float, oof) = {
                    let style = &self.styles.get(child_id).style;
                    (style.display, style.float, is_oof(style))
                };
                if display == DisplayMode::None || oof {
                    continue;
                }
                if display == DisplayMode::Contents {
                    if self.styles.has_first_styles(child) || self.has_shown_pseudo(child, child_id)
                    {
                        return Err(Reason::Generated);
                    }
                    if self.styles.get(child_id).flat {
                        return Err(Reason::Unsupported);
                    }
                    push_flat_children(self.doc, child, false, &mut self.pending);
                    continue;
                }
                if float != FloatSide::None {
                    return Err(Reason::Float);
                }
                match display {
                    DisplayMode::Inline | DisplayMode::InlineBlock | DisplayMode::InlineFlex => {
                        self.check_inline(child)?;
                        self.run.push(child);
                        has_inline = true;
                    }
                    DisplayMode::Block
                    | DisplayMode::FlowRoot
                    | DisplayMode::ListItem
                    | DisplayMode::Flex
                    | DisplayMode::Grid
                    | DisplayMode::Table => {
                        has_block = true;
                        let block = BlockInfo {
                            node,
                            style_id,
                            address,
                            mode,
                            dir,
                            child_space: &child_space,
                        };
                        let start = if first { start_pieces.as_slice() } else { &[] };
                        first = false;
                        self.flush(&block, has_block, &mut accum, start, &[])?;
                        let intrinsic = self.nested(child, &child_space)?;
                        let style = &self.styles.get(child_id).style;
                        // Percentages count from the width being measured, so they add nothing.
                        let (outer_pb, margins) = outer_inline(style, mode, dir);
                        let min = intrinsic.min_content.max(0.0) + outer_pb;
                        let max =
                            intrinsic.max_content.max(intrinsic.min_content).max(0.0) + outer_pb;
                        accum.add(
                            style,
                            margins,
                            min,
                            max,
                            beside_floats_of(BoxKind::Block, style),
                            dir,
                        );
                    }
                    DisplayMode::InlineGrid => return Err(Reason::Grid),
                    DisplayMode::InlineTable
                    | DisplayMode::TableRowGroup
                    | DisplayMode::TableHeaderGroup
                    | DisplayMode::TableFooterGroup
                    | DisplayMode::TableRow
                    | DisplayMode::TableCell
                    | DisplayMode::TableColumn
                    | DisplayMode::TableColumnGroup
                    | DisplayMode::TableCaption => return Err(Reason::Table),
                    DisplayMode::Contents => return Err(Reason::Contents),
                    _ => return Err(Reason::Unsupported),
                }
            }
            let block = BlockInfo {
                node,
                style_id,
                address,
                mode,
                dir,
                child_space: &child_space,
            };
            let start = if first { start_pieces.as_slice() } else { &[] };
            self.flush(&block, has_block, &mut accum, start, &end_pieces)?;
        }
        let style = &self.styles.get(style_id).style;
        let inline_only = !has_block && has_inline;
        if !inline_only {
            let inline_style = if mode.is_vertical() {
                style.height
            } else {
                style.width
            };
            if let (true, Some(ratio), Some(block)) =
                (inline_style.is_auto(), style.aspect_ratio(), explicit_block)
            {
                let inline = ratio_inline_from_block(
                    ratio,
                    block,
                    pb_inline,
                    pb_block,
                    mode.is_vertical(),
                    ratio_border_box(style),
                );
                accum.min = inline;
                accum.max = inline;
            }
        }
        Ok(finalize_intrinsic(
            style,
            space.pct_inline,
            pb_inline,
            accum,
            mode,
            space.ignore_preferred_inline,
        ))
    }
}

impl super::flex_intrinsic::Items for FlexItems<'_, '_, '_, '_, '_, '_> {
    fn len(&self) -> usize {
        self.nodes.len()
    }

    fn style(&self, item: usize) -> &BoxStyle {
        &self.walk.styles.get(self.ids[item]).style
    }

    fn kind(&self, item: usize) -> BoxKind {
        self.kinds[item]
    }

    fn intrinsic(&mut self, item: usize, space: &ConstraintSpace) -> Result<(f32, f32), Reason> {
        let node = self.nodes[item];
        let sizes = self.walk.nested(node, space)?;
        Ok((sizes.min_content, sizes.max_content))
    }
}

fn refusal_kind(doc: &Document, styles: &Styles<'_>, node: NodeId, style_id: u32) -> u8 {
    if doc.element(node).is_some_and(is_replaced_tag) {
        return 5;
    }
    match styles.get(style_id).style.display {
        DisplayMode::Block | DisplayMode::FlowRoot | DisplayMode::ListItem => 0,
        DisplayMode::Flex | DisplayMode::InlineFlex => 1,
        DisplayMode::Grid | DisplayMode::InlineGrid => 2,
        DisplayMode::Table | DisplayMode::InlineTable => 3,
        DisplayMode::InlineBlock => 4,
        DisplayMode::Inline => 6,
        _ => 7,
    }
}

/// A size the intrinsic walk resolves itself; content keywords size from the content.
fn plain_width(value: LengthPctAuto) -> bool {
    matches!(
        value,
        LengthPctAuto::Auto
            | LengthPctAuto::Px(_)
            | LengthPctAuto::Percent(_)
            | LengthPctAuto::Calc { .. }
            | LengthPctAuto::MinContent
            | LengthPctAuto::MaxContent
            | LengthPctAuto::FitContent
    )
}

fn kind_of(style: &BoxStyle) -> Result<BoxKind, Reason> {
    match style.display {
        DisplayMode::Block | DisplayMode::FlowRoot | DisplayMode::ListItem => Ok(BoxKind::Block),
        DisplayMode::InlineBlock => Ok(BoxKind::InlineBlock),
        DisplayMode::TableCell => Ok(BoxKind::TableCell),
        DisplayMode::Flex | DisplayMode::InlineFlex => Err(Reason::Flex),
        DisplayMode::Grid | DisplayMode::InlineGrid => Err(Reason::Grid),
        DisplayMode::Table
        | DisplayMode::InlineTable
        | DisplayMode::TableRowGroup
        | DisplayMode::TableHeaderGroup
        | DisplayMode::TableFooterGroup
        | DisplayMode::TableRow
        | DisplayMode::TableColumn
        | DisplayMode::TableColumnGroup
        | DisplayMode::TableCaption => Err(Reason::Table),
        DisplayMode::Inline => Err(Reason::Unsupported),
        DisplayMode::Contents => Err(Reason::Contents),
        DisplayMode::None => Err(Reason::Unsupported),
        _ => Err(Reason::Unsupported),
    }
}

/// Whether an element is a special tag that the sweep does not lay out.
fn special_child(
    styles: &mut Styles<'_>,
    node: NodeId,
    style_id: u32,
    el: &wave_dom::element::ElementData,
) -> Result<(), Reason> {
    if !is_special(el) || is_replaced_tag(el) {
        return Ok(());
    }
    let button = el.ns.is_html() && &*el.local_name == "button";
    if button
        && styles
            .pseudo_box(style_id, node, PseudoElement::Before)
            .is_none()
        && styles
            .pseudo_box(style_id, node, PseudoElement::After)
            .is_none()
    {
        return Ok(());
    }
    Err(special_reason(el))
}

/// The inline padding and border of a style at a zero basis, and its two inline margins.
fn outer_inline(style: &BoxStyle, mode: WritingMode, dir: Direction) -> (f32, [f32; 2]) {
    let edges = resolve_edges(style, 0.0, mode, dir);
    let margin = edges.logical.margin;
    (
        logical_inline_extent(&edges),
        [
            margin.inline_start.unwrap_or(0.0),
            margin.inline_end.unwrap_or(0.0),
        ],
    )
}

fn special_reason(el: &wave_dom::element::ElementData) -> Reason {
    let name = &*el.local_name;
    if matches!(
        name,
        "input"
            | "textarea"
            | "select"
            | "button"
            | "option"
            | "optgroup"
            | "details"
            | "fieldset"
            | "slot"
    ) {
        Reason::Control
    } else {
        Reason::Replaced
    }
}

fn push_flat_children(doc: &Document, node: NodeId, flat: bool, out: &mut Vec<NodeId>) {
    let start = out.len();
    out.extend(std::iter::successors(
        flat::first_child(doc, node, flat),
        |&child| flat::after(doc, node, child, flat),
    ));
    if let Some(tail) = out.get_mut(start..) {
        tail.reverse();
    }
}

fn is_collapsible_ws(text: &str, style: &BoxStyle) -> bool {
    let ws = style.white_space;
    if !ws.collapses_spaces() {
        return false;
    }
    let newlines = if ws.preserves_newlines() {
        &b" \t\x0c"[..]
    } else {
        &b" \t\n\r\x0c"[..]
    };
    text.bytes().all(|byte| newlines.contains(&byte))
}

fn flex_kind(style: &BoxStyle) -> Result<BoxKind, Reason> {
    match style.display {
        DisplayMode::Block
        | DisplayMode::FlowRoot
        | DisplayMode::ListItem
        | DisplayMode::Inline
        | DisplayMode::InlineBlock => Ok(BoxKind::Block),
        DisplayMode::Flex | DisplayMode::InlineFlex => Ok(BoxKind::Flex),
        DisplayMode::Grid | DisplayMode::InlineGrid => Ok(BoxKind::Grid),
        DisplayMode::Table | DisplayMode::InlineTable => Ok(BoxKind::Table),
        DisplayMode::Contents => Err(Reason::Contents),
        DisplayMode::None => Err(Reason::Missing),
        _ => Err(Reason::Unsupported),
    }
}
