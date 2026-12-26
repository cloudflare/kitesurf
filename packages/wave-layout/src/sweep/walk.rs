// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The walk itself. A block gets its place as soon as its top margin is final, which is at its
//! first line or edge, and its height when its last child is done.

#[path = "nested.rs"]
pub(super) mod nested;

use style::selector_parser::PseudoElement;
use wave_dom::{Document, NodeId};

use super::flat;
use super::floats::{Band, Floats, FIT_SLACK};
use super::flow::{
    resolve_in, Ending, Frame, Strut, FRAME_AUTO_HEIGHT, FRAME_BFC, FRAME_CLEARED_END,
    FRAME_END_TAKEN, FRAME_FLAT, FRAME_FIXED_COLUMN, FRAME_HAS_BLOCKS, FRAME_MARKER, FRAME_PLACED,
    FRAME_SAVING, FRAME_SOLID, FRAME_TOP_OPEN,
};
use super::dirty::Marks;
use super::island::{Islands, Reason};
use super::kept::Kept;
use super::lines::{AtomicRange, ExclusionRange};
use super::record::{
    BlockCold, BlockRecord, BlockTable, Chunks, CounterPieces, ParagraphOverflow, ParagraphRecord,
    PositionedRecord, RecordList, NO_BASELINE, NO_RECORD, RECORD_ANONYMOUS, RECORD_FLOATS_IN,
    RECORD_THROUGH,
};
use super::styles::{
    share_strut, Role, Styles, STYLE_BFC, STYLE_BIDI, STYLE_CLEARS, STYLE_FIRST, STYLE_MARKER,
    STYLE_PLACES_ITEMS, STYLE_SCROLLS,
};
use super::width_store::{self, WidthStore};

use crate::fc::inline::{AtomicPos, AtomicSpec, LineFinder, LineOof};
use crate::context::{ConstraintSpace, FloatExclusion};
use crate::geometry::{Direction, IntrinsicSizes, PhysicalEdges, PhysicalRect};
use crate::style_extract::{AlignValue, DisplayMode, FloatSide, PositionKind};

/// A frame or one of its ancestors has `::first-line` or `::first-letter`.
pub(super) const FRAME_FIRST: u16 = 1 << 12;
/// The unicode-bidi value of the frame's block is not plain normal or isolate.
pub(super) const FRAME_BIDI: u16 = 1 << 13;

/// Everything that a later sweep needs to go on. Its size follows the depth of the page.
#[derive(Debug, Default)]
pub(super) struct State {
    pub(super) frames: Vec<Frame>,
    /// One entry per frame: the floats of the formatting context it starts, if it starts one.
    pub(super) floats: Vec<Option<Floats>>,
    pub(super) islands_used: usize,
    pub(super) is_started: bool,
    pub(super) viewport_reads: std::cell::Cell<u32>,
}

impl State {
    pub(super) fn bytes(&self) -> usize {
        let floats: usize = self.floats.iter().flatten().map(Floats::state_bytes).sum();
        std::mem::size_of::<Self>()
            + self.frames.len() * std::mem::size_of::<Frame>()
            + self.floats.len() * std::mem::size_of::<Option<Floats>>()
            + floats
    }
}

/// A handle to a space in the leaf space pool of one sweep.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct LeafSpaceId(u32);

/// A pool index that ends a chain of spaces with the same hash.
const NO_SPACE: u32 = u32::MAX;
/// A chain longer than this stops interning, so a space that never compares equal, as with a
/// NaN in it, cannot make the chain grow with the sweep.
const MAX_CHAIN: u32 = 8;

/// Every live leaf keeps the space it was laid out with, sorted by record. The spaces themselves
/// live once in a pool, so a leaf holds only its index and identical spaces are stored once.
#[derive(Debug, Default)]
pub(super) struct LeafSpaces {
    entries: Vec<(u32, crate::BoxId, LeafSpaceId)>,
    pool: Vec<ConstraintSpace>,
    /// The pool index that follows each space with the same hash, or `NO_SPACE`.
    next: Vec<u32>,
    /// The first pool index of each hash of a space, dropped when the sweep ends.
    dedup: rustc_hash::FxHashMap<u64, u32>,
}

impl LeafSpaces {
    pub(super) fn intern(&mut self, record: u32, id: crate::BoxId, space: &ConstraintSpace) {
        let handle = self.intern_space(space);
        self.set(record, id, handle);
    }

    /// Store a space that this pool already holds, as for a kept leaf that is laid out again.
    pub(super) fn intern_id(&mut self, record: u32, id: crate::BoxId, handle: LeafSpaceId) {
        self.set(record, id, handle);
    }

    fn set(&mut self, record: u32, id: crate::BoxId, handle: LeafSpaceId) {
        let at = self.entries.partition_point(|(r, _, _)| *r < record);
        let entry = (record, id, handle);
        if self.entries.get(at).is_some_and(|(r, _, _)| *r == record) {
            self.entries[at] = entry;
        } else {
            self.entries.insert(at, entry);
        }
    }

    /// The box and the space of `record`, looked up as `find_by_key` looks up a record list.
    pub(super) fn get(&self, record: u32) -> Option<(crate::BoxId, LeafSpaceId)> {
        let at = self.entries.partition_point(|(id, _, _)| *id < record);
        let entry = self.entries.get(at)?;
        (entry.0 == record).then_some((entry.1, entry.2))
    }

    pub(super) fn space(&self, handle: LeafSpaceId) -> Option<&ConstraintSpace> {
        self.pool.get(handle.0 as usize)
    }

    pub(super) fn entries(&self) -> &[(u32, crate::BoxId, LeafSpaceId)] {
        &self.entries
    }

    pub(super) fn clear(&mut self) {
        self.entries.clear();
        self.pool.clear();
        self.next.clear();
        self.dedup.clear();
    }

    /// Drop the entries at or after `record`, as for a rollback. The pool keeps its spaces.
    pub(super) fn truncate_before(&mut self, record: u32) {
        while self.entries.last().is_some_and(|(id, _, _)| *id >= record) {
            self.entries.pop();
        }
    }

    pub(super) fn shrink(&mut self) {
        self.entries.shrink_to_fit();
        self.pool.shrink_to_fit();
        self.next.shrink_to_fit();
        // The sweep has ended, so the hash table of the interning is no longer needed.
        self.dedup = rustc_hash::FxHashMap::default();
    }

    /// Copy the entries of `s` to `e` into another pool, with `sub` renumbering the records.
    pub(super) fn copy_range(
        &self,
        s: u32,
        e: u32,
        out: &mut Self,
        sub: impl Fn(u32) -> Result<u32, &'static str>,
    ) -> Result<(), &'static str> {
        for &(id, box_id, handle) in &self.entries {
            if id < s || id >= e {
                continue;
            }
            let record = sub(id)?;
            if let Some(space) = self.space(handle) {
                out.intern(record, box_id, space);
            }
        }
        Ok(())
    }

    /// Rebuild the entries around a replaced range, keeping this pool and interning the spaces
    /// of `new` into it, so a handle kept across the splice stays valid.
    pub(super) fn splice(
        &mut self,
        s: u32,
        e: u32,
        new: &Self,
        shift: impl Fn(u32) -> Result<u32, &'static str>,
        rebase: impl Fn(u32) -> Result<u32, &'static str>,
    ) -> Result<(), &'static str> {
        let mut entries = Vec::with_capacity(self.entries.len() + new.entries.len());
        for &(id, box_id, handle) in &self.entries {
            if id < s {
                entries.push((id, box_id, handle));
            } else if id >= e {
                entries.push((shift(id)?, box_id, handle));
            }
        }
        for &(id, box_id, handle) in &new.entries {
            let record = rebase(id)?;
            if let Some(space) = new.space(handle) {
                let handle = self.intern_space(space);
                entries.push((record, box_id, handle));
            }
        }
        self.entries = entries;
        Ok(())
    }

    /// The pool index of `space`, adding it to the pool when the pool does not hold it yet.
    fn intern_space(&mut self, space: &ConstraintSpace) -> LeafSpaceId {
        if self.dedup.is_empty() && !self.pool.is_empty() {
            self.rebuild_dedup();
        }
        let hash = space_hash(space);
        let mut at = self.dedup.get(&hash).copied().unwrap_or(NO_SPACE);
        let mut steps = 0;
        while at != NO_SPACE && steps < MAX_CHAIN {
            if self.pool.get(at as usize) == Some(space) {
                return LeafSpaceId(at);
            }
            at = self.next.get(at as usize).copied().unwrap_or(NO_SPACE);
            steps += 1;
        }
        let index = self.pool.len() as u32;
        self.pool.push(space.clone());
        let head = if steps < MAX_CHAIN {
            self.dedup.insert(hash, index).unwrap_or(NO_SPACE)
        } else {
            NO_SPACE
        };
        self.next.push(head);
        LeafSpaceId(index)
    }

    fn rebuild_dedup(&mut self) {
        self.dedup.clear();
        self.next.clear();
        for (index, space) in self.pool.iter().enumerate() {
            let hash = space_hash(space);
            let head = self.dedup.insert(hash, index as u32).unwrap_or(NO_SPACE);
            self.next.push(head);
        }
    }
}

/// The hash of the fields that tell most spaces apart. Unequal spaces may share a hash, so
/// interning still compares the whole space before it shares it.
fn space_hash(space: &ConstraintSpace) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = rustc_hash::FxHasher::default();
    let words = [
        space.available.inline.to_bits(),
        space.available.block.to_bits(),
        space.pct_inline.unwrap_or(f32::NAN).to_bits(),
        space.pct_block.unwrap_or(f32::NAN).to_bits(),
        space.fixed_inline.unwrap_or(f32::NAN).to_bits(),
        space.fixed_block.unwrap_or(f32::NAN).to_bits(),
        space.used_inline.unwrap_or(f32::NAN).to_bits(),
        space.used_block.unwrap_or(f32::NAN).to_bits(),
        space.fragmentainer_offset.to_bits(),
        space.bfc_inline_offset.to_bits(),
        space.bfc_container_inline.to_bits(),
        space.abs_block_y.to_bits(),
    ];
    for word in words {
        hasher.write_u32(word);
    }
    let flags = u8::from(space.quirks_mode)
        | u8::from(space.is_new_bfc) << 1
        | u8::from(space.definite_block) << 2
        | u8::from(space.orthogonal) << 3;
    hasher.write_u8(flags);
    space.writing_mode.hash(&mut hasher);
    space.direction.hash(&mut hasher);
    hasher.finish()
}

/// What the sweep found out so far.
#[derive(Debug, Default)]
pub(crate) struct Records {
    pub(super) blocks: BlockTable,
    pub(super) paragraphs: Chunks<ParagraphRecord>,
    pub(super) paragraph_overflows: Vec<ParagraphOverflow>,
    pub(super) atomics: Vec<AtomicSpec>,
    pub(super) atomic_ranges: Vec<AtomicRange>,
    pub(super) exclusions: Vec<FloatExclusion>,
    pub(super) exclusion_ranges: Vec<ExclusionRange>,
    pub(super) positioned: Vec<PositionedRecord>,
    /// Blocks with out-of-flow entries not placed yet, and how many.
    pub(super) positioned_waiting: rustc_hash::FxHashMap<u32, u32>,
    pub(super) margins: RecordList<PhysicalEdges>,
    /// Height of the top captions of a table, keyed by the table's record.
    pub(super) captions: RecordList<f32>,
    /// Used borders of collapsed tables and their cells, keyed by record.
    pub(super) borders: RecordList<PhysicalEdges>,
    pub(super) counter_pieces: CounterPieces,
    pub(super) stats: nested::Stats,
    pub(super) tally: Option<Box<nested::tally::Tally>>,
    pub(super) reuse: nested::skip::Ranges,
    pub(super) skipped: u32,
    /// Rolling back past the earliest hole makes all remaining records live.
    pub(super) first_dead: Option<u32>,
    pub(super) live_memo: rustc_hash::FxHashMap<(crate::BoxId, u64), super::island::Island>,
    /// Every live leaf keeps the space it was laid out with, sorted by record.
    pub(super) leaf_spaces: LeafSpaces,
    /// Node to its first live block record, built by the fragment bridge for the next edit.
    pub(super) nodes: rustc_hash::FxHashMap<NodeId, u32>,
    /// Whether `nodes` maps the live blocks of this record set.
    pub(super) nodes_ready: bool,
    /// Whether any live block carries `RECORD_FLOATED`, so float scans can skip an empty set.
    pub(super) has_floats: bool,
}

impl Records {
    pub(super) fn note_paragraph_overflow(
        &mut self,
        paragraph: u32,
        scroll: PhysicalRect,
        ink: PhysicalRect,
        width: f32,
        height: f32,
    ) {
        let inside = |rect: PhysicalRect| {
            rect.x >= 0.0
                && rect.y >= 0.0
                && rect.x + rect.width <= width
                && rect.y + rect.height <= height
        };
        if inside(scroll) && inside(ink) {
            return;
        }
        self.paragraph_overflows.push(ParagraphOverflow {
            paragraph,
            scroll,
            ink,
        });
    }

    pub(super) fn paragraph_overflow(&self, paragraph: u32) -> Option<&ParagraphOverflow> {
        let at = self
            .paragraph_overflows
            .partition_point(|overflow| overflow.paragraph < paragraph);
        self.paragraph_overflows
            .get(at)
            .filter(|overflow| overflow.paragraph == paragraph)
    }
}

/// The top edge of a child that is about to get its place.
#[derive(Clone, Copy)]
pub(super) struct Top {
    pub(super) node: Option<NodeId>,
    pub(super) margin: f32,
    /// The whole margin strut when it has both signs, as for a block that collapses through.
    pub(super) margin_strut: Option<Strut>,
    pub(super) is_bfc: bool,
    pub(super) clears: bool,
    pub(super) clear: crate::style_extract::ClearSide,
    /// The style of the block whose line comes first in the child.
    pub(super) line: Option<u32>,
    pub(super) width: f32,
    pub(super) height: f32,
    pub(super) margins: (f32, f32),
    pub(super) child: Option<usize>,
    pub(super) auto_inline: bool,
}

pub(super) struct Sweep<'a, 'r> {
    pub(super) doc: &'a Document,
    pub(super) styles: &'r mut Styles<'a>,
    pub(super) finder: &'r mut LineFinder<'a>,
    pub(super) islands: &'r mut Islands<'a>,
    pub(super) records: &'r mut Records,
    /// The nodes of the lines at hand.
    pub(super) nodes: Vec<NodeId>,
    /// Atomic places and out-of-flow lines of the paragraph at hand, reused for the next.
    pub(super) line_positions: Vec<AtomicPos>,
    pub(super) line_oofs: Vec<LineOof>,
    pub(super) state: &'r mut State,
    pub(super) depth: usize,
    pub(super) refusal: Option<Reason>,
    pub(super) pool: Vec<Vec<Frame>>,
    float_pool: Vec<Vec<Option<Floats>>>,
    pub(super) store: &'r mut WidthStore,
    pub(super) work: nested::Work<'a>,
    pub(super) kept: Option<&'r mut Kept>,
    pub(super) marks: Option<&'r Marks>,
    pub(super) root_width: Option<f32>,
    /// The host and record of the anonymous block that holds the blocks of a split inline.
    pub(super) open_wrap: Option<(u32, u32)>,
    /// The split wrapper of each open block, by its record.
    split_wraps: Vec<(u32, u32)>,
}

impl<'a, 'r> Sweep<'a, 'r> {
    pub(super) fn new(
        doc: &'a Document,
        styles: &'r mut Styles<'a>,
        finder: &'r mut LineFinder<'a>,
        islands: &'r mut Islands<'a>,
        records: &'r mut Records,
        state: &'r mut State,
        store: &'r mut WidthStore,
    ) -> Self {
        islands.used = state.islands_used;
        if !state.is_started {
            records.counter_pieces.clear();
        }
        // The state must not depend on what the last sweep looked up.
        let mut inherited_first = false;
        for frame in &mut state.frames {
            let style = doc.element(frame.node).and_then(|el| styles.of(el));
            frame.style = style.unwrap_or(frame.style);
            let entry = styles.get(frame.style);
            let first = inherited_first || entry.flags & STYLE_FIRST != 0;
            let flags = if first {
                frame.flags | FRAME_FIRST
            } else {
                frame.flags & !FRAME_FIRST
            };
            frame.flags = if entry.flags & STYLE_BIDI != 0 {
                flags | FRAME_BIDI
            } else {
                flags & !FRAME_BIDI
            };
            inherited_first = first;
        }
        Self {
            doc,
            styles,
            finder,
            islands,
            records,
            nodes: Vec::new(),
            line_positions: Vec::new(),
            line_oofs: Vec::new(),
            depth: 0,
            refusal: None,
            pool: Vec::new(),
            float_pool: Vec::new(),
            store,
            work: nested::Work::default(),
            kept: None,
            marks: None,
            root_width: None,
            open_wrap: None,
            split_wraps: Vec::new(),
            state,
        }
    }

    /// The width of the root containing block, or the viewport's when it is not overridden.
    pub(super) fn viewport_width(&self) -> f32 {
        self.state
            .viewport_reads
            .set(self.state.viewport_reads.get().wrapping_add(1));
        self.root_width.unwrap_or_else(|| self.doc.viewport().width)
    }

    /// Lay out blocks until one starts below `bottom`. Returns whether the page is done.
    pub(super) fn run(&mut self, bottom: f32) -> bool {
        if !self.state.is_started {
            self.state.is_started = true;
            self.open_root();
        }
        while let Some(frame) = self.state.frames.last_mut() {
            let Some(node) = frame.next else {
                self.close();
                continue;
            };
            if frame.page_top + frame.used.edge_top + frame.cursor > bottom {
                break;
            }
            self.visit(node);
        }
        self.state.islands_used = self.islands.used;
        self.state.frames.is_empty()
    }

    fn open_root(&mut self) {
        let doc = self.doc;
        let mut child = self.first_child(doc.root(), false);
        while let Some(node) = child {
            if let Some(el) = doc.element(node) {
                if let Some(style) = self.styles.of(el) {
                    self.open(node, style, true, None);
                }
                return;
            }
            child = doc.links(node).and_then(|links| links.next_sibling);
        }
    }

    /// The node after `node` and all that is in it, inside of `container`.
    pub(super) fn after(&self, container: NodeId, node: NodeId, flat: bool) -> Option<NodeId> {
        flat::after(self.doc, container, node, flat)
    }

    pub(super) fn first_child(&self, node: NodeId, flat: bool) -> Option<NodeId> {
        flat::first_child(self.doc, node, flat)
    }

    fn visit(&mut self, node: NodeId) {
        let top = self.state.frames.len() - 1;
        let container = self.state.frames[top].node;
        let Some(el) = self.doc.element(node) else {
            self.lines(top, Some(node), false);
            return;
        };
        let style = self.styles.of(el);
        let (role, flat) = style.map_or((Role::None, false), |style| {
            let entry = self.styles.get(style);
            (entry.role, entry.flat)
        });
        if role == Role::Inline {
            self.open_wrap = None;
            self.lines(top, Some(node), false);
            return;
        }
        if role == Role::Float {
            self.open_wrap = None;
            let container_flat = self.state.frames[top].flags & FRAME_FLAT != 0;
            self.state.frames[top].next = self.after(container, node, container_flat);
            self.visit_float(top, node);
            return;
        }
        if role != Role::Block {
            self.open_wrap = None;
            self.visit_other(top, container, node, role, style, flat);
            return;
        }
        let container_flat = self.state.frames[top].flags & FRAME_FLAT != 0;
        self.state.frames[top].next = self.after(container, node, container_flat);
        if self.depth != 0 && self.state.frames[top].has(FRAME_MARKER) {
            self.visit_marker(top);
            return;
        }
        let Some(style) = style else {
            return;
        };
        let places = self.styles.get(self.state.frames[top].style).flags & STYLE_PLACES_ITEMS != 0;
        self.state.frames[top].flags |= FRAME_HAS_BLOCKS;
        if places || (flat && flat::is_details_island(self.doc, node)) {
            self.visit_island(top, node, style);
            return;
        }
        let frame_style = self.state.frames[top].style;
        let in_inline = matches!(
            self.split_chain(container, node, frame_style),
            Ok(chain) if !chain.is_empty()
        );
        let host = self.state.frames[top].record;
        if !in_inline {
            self.open_wrap = None;
        }
        self.open(node, style, false, in_inline.then_some(host));
    }

    #[cold]
    #[inline(never)]
    fn visit_other(
        &mut self,
        top: usize,
        container: NodeId,
        node: NodeId,
        role: Role,
        style: Option<u32>,
        flat: bool,
    ) {
        if role == Role::Contents {
            let is_details_island = flat && flat::is_details_island(self.doc, node);
            if flat && (is_details_island || flat::is_closed(self.doc, node)) {
                self.visit_cut(top, "flat");
                return;
            }
            if flat {
                self.state.frames[top].flags |= FRAME_FLAT;
            }
        }
        let container_flat = self.state.frames[top].flags & FRAME_FLAT != 0;
        let has_pseudos =
            role == Role::Contents && style.is_some_and(|style| self.has_pseudos(style, node));
        self.state.frames[top].next = if role == Role::Contents {
            self.first_child(node, flat)
                .or_else(|| self.after(container, node, container_flat))
        } else {
            self.after(container, node, container_flat)
        };
        if has_pseudos {
            self.visit_cut(top, "pseudos");
            return;
        }
        if role == Role::Island && self.depth != 0 && self.state.frames[top].has(FRAME_MARKER) {
            self.visit_marker(top);
            return;
        }
        match (role, style) {
            (Role::Island, Some(style)) => self.visit_island(top, node, style),
            (Role::OutOfFlow, Some(style)) => self.visit_oof(node, style),
            _ => {}
        }
    }

    #[cold]
    #[inline(never)]
    fn visit_cut(&mut self, top: usize, caller: &'static str) {
        self.cut(top, caller);
    }

    #[cold]
    #[inline(never)]
    fn visit_marker(&mut self, top: usize) {
        self.cut_for(top, Reason::Marker);
    }

    #[cold]
    #[inline(never)]
    fn visit_island(&mut self, top: usize, node: NodeId, style: u32) {
        self.state.frames[top].flags |= FRAME_HAS_BLOCKS;
        self.island(top, node, style);
    }

    #[cold]
    #[inline(never)]
    fn visit_oof(&mut self, node: NodeId, style: u32) {
        self.position_box(node, style, NO_RECORD, None);
    }

    #[inline(never)]
    fn visit_float(&mut self, top: usize, node: NodeId) {
        self.state.frames[top].flags |= FRAME_HAS_BLOCKS;
        self.float(top, node);
    }

    pub(super) fn has_pseudos(&mut self, style: u32, node: NodeId) -> bool {
        self.styles
            .pseudo_of(style, node, PseudoElement::Before)
            .is_some()
            || self
                .styles
                .pseudo_of(style, node, PseudoElement::After)
                .is_some()
    }

    #[inline]
    pub(super) fn is_bfc(&self, node: NodeId, flags: u8) -> bool {
        if flags & STYLE_BFC != 0 {
            return true;
        }
        flags & STYLE_SCROLLS != 0 && !self.gives_overflow_away(node)
    }

    /// The overflow of the body belongs to the viewport unless the root has its own.
    fn gives_overflow_away(&self, node: NodeId) -> bool {
        let is_body = self.state.frames.len() == 1
            && self
                .doc
                .element(node)
                .is_some_and(|el| &*el.local_name == "body");
        let root = self.state.frames.first();
        is_body && root.is_some_and(|root| self.styles.get(root.style).flags & STYLE_SCROLLS == 0)
    }

    fn open(&mut self, node: NodeId, style_id: u32, is_root: bool, split_host: Option<u32>) {
        let entry = self.styles.get(style_id);
        let parent = self.state.frames.last();
        let parent_style = parent.map(|parent| parent.style);
        let (basis, height_basis) = parent.map_or_else(
            || (self.viewport_width(), Some(self.doc.viewport().height)),
            |parent| (parent.used.width, parent.used.pct_height),
        );
        // The containing block decides the inline start edge; the root box is its own container.
        let dir = parent_style.map_or(entry.style.direction, |style| {
            self.styles.get(style).style.direction
        });
        let align = parent_style
            .and_then(|style| self.styles.get(style).style.rare.as_ref())
            .and_then(|rare| rare.block_align);
        let parent_record = parent.map_or(NO_RECORD, |parent| parent.record);
        let mut used = resolve_in(&entry.style, basis.max(0.0), height_basis, dir, align);
        let quirks = self.doc.is_quirks_mode();
        let fill_basis = quirks
            .then(|| self.quirks_fill(node, &entry.style))
            .flatten()
            .and(height_basis);
        let fill = fill_basis
            .map(|basis| (basis - used.margin_top - used.margin_bottom - used.edges_y).max(0.0));
        used.fill = fill_basis;
        used.pct_height = used
            .height
            .or(fill)
            .or(if quirks { height_basis } else { None });
        let is_bfc = is_root || self.is_bfc(node, entry.flags);
        if is_bfc && !is_root && !self.state.frames.is_empty() {
            let parent_index = self.state.frames.len() - 1;
            self.set_band(parent_index);
            let parent = &self.state.frames[parent_index];
            let margins = parent
                .open
                .with(parent.pending)
                .with(Strut::of(used.margin_top));
            let provisional = parent.cursor + margins.sum() - parent.open.sum();
            let band_top = parent.bfc_top + provisional;
            if self
                .floats_of(parent_index)
                .is_some_and(|floats| !floats.is_empty() && floats.needs_height(band_top))
            {
                self.island_with_reason(parent_index, node, style_id, Some(Reason::BandHeight));
                return;
            }
        }
        let wrap = split_host.map(|host| match self.open_wrap {
            Some((h, w)) if h == host => w,
            _ => self.new_split_wrapper(host, node),
        });
        let index = self.build_frame(node, style_id, used, parent_record, is_bfc);
        let record = self.state.frames[index].record;
        if !self.split_wraps.is_empty() {
            let len = self.records.blocks.len();
            self.split_wraps.retain(|&(r, _)| r < len && r != record);
        }
        if let Some(w) = wrap {
            if let Some(root) = self.records.blocks.get_mut(record) {
                root.parent = w;
            }
            self.split_wraps.push((record, w));
        }
        if !self.state.frames[index].has(FRAME_TOP_OPEN) {
            self.settle(index, None);
        }
        let plain = self.marks.is_some();
        if self.depth == 0
            && !is_root
            && (self.state.frames[index].has(FRAME_BFC | FRAME_FIXED_COLUMN) || plain)
            && self.try_range(index, basis, height_basis).is_some()
        {
            return;
        }
        self.start_generated(index);
    }

    fn quirks_fill(&self, node: NodeId, style: &crate::style_extract::BoxStyle) -> Option<()> {
        if !style.height.is_auto() {
            return None;
        }
        let el = self.doc.element(node)?;
        let is_html = &*el.local_name == "html";
        let is_body = &*el.local_name == "body"
            && style.float == FloatSide::None
            && matches!(style.display, DisplayMode::Block | DisplayMode::FlowRoot)
            && matches!(
                style.position,
                PositionKind::Static | PositionKind::Relative
            );
        (is_html || is_body).then_some(())
    }

    fn build_frame(
        &mut self,
        node: NodeId,
        style_id: u32,
        used: super::flow::Used,
        record_parent: u32,
        is_bfc: bool,
    ) -> usize {
        let entry = self.styles.get(style_id);
        let parent = self.state.frames.last();
        let dir = parent.map_or(entry.style.direction, |parent| {
            self.styles.get(parent.style).style.direction
        });
        let mut flags = parent.map_or(0, |p| p.flags & FRAME_FIXED_COLUMN);
        if matches!(
            entry.style.width,
            crate::style_extract::LengthPctAuto::Px(_)
        ) {
            flags |= FRAME_FIXED_COLUMN;
        }
        if entry.flat {
            flags |= FRAME_FLAT;
        }
        if is_bfc {
            flags |= FRAME_BFC;
        } else if !used.has_top_edge {
            flags |= FRAME_TOP_OPEN;
        }
        if entry.flags & STYLE_MARKER != 0 {
            flags |= FRAME_MARKER;
        }
        if entry.flags & STYLE_FIRST != 0 || parent.is_some_and(|p| p.has(FRAME_FIRST)) {
            flags |= FRAME_FIRST;
        }
        if entry.flags & STYLE_BIDI != 0 {
            flags |= FRAME_BIDI;
        }
        if entry.style.height.is_auto() {
            flags |= FRAME_AUTO_HEIGHT;
        }
        let quirks = self.doc.is_quirks_mode() && !self.doc.is_terminal_mode();
        let container = quirks
            && (entry.style.display == DisplayMode::TableCell
                || self
                    .doc
                    .element(node)
                    .is_some_and(|el| &*el.local_name == "body"));
        let top_strut = parent.map(|parent| {
            let mut pending = parent.pending;
            if quirks {
                pending.append_start(self.doc, Some(node), used.margin_top);
            } else {
                pending.append(used.margin_top);
            }
            parent.open.with(pending)
        });
        let top_edge_quirky = container || top_strut.is_some_and(|strut| strut.ignores_quirky);
        let walker_quirky = container || (!is_bfc && !used.has_top_edge && top_edge_quirky);
        let depth = self.state.frames.len() as u32;
        let float_start = parent
            .and_then(|parent| self.state.floats.get(parent.context as usize))
            .and_then(|floats| floats.as_ref())
            .map_or(0, |floats| floats.len());
        let (mut bfc_top, mut bfc_inline, mut open, mut context) =
            (0.0, 0.0, Strut::default(), depth);
        if let Some(parent) = parent.filter(|_| !is_bfc) {
            let margins = top_strut.unwrap_or_else(|| parent.open.with(parent.pending));
            let top = parent.cursor + margins.sum() - parent.open.sum();
            bfc_top = parent.bfc_top + top + used.top_parts.0 + used.top_parts.1;
            let (margin_start, edge_start) = match dir {
                Direction::Ltr => (used.margin_left, used.edge_left),
                Direction::Rtl => (
                    parent.used.width - used.margin_left - (used.width + used.edges_x),
                    used.edges_x - used.edge_left,
                ),
            };
            bfc_inline = parent.bfc_inline + margin_start + edge_start;
            context = parent.context;
            if flags & FRAME_TOP_OPEN != 0 {
                open = margins;
                open.ignores_quirky |= walker_quirky;
            }
        }
        open.ignores_quirky |= walker_quirky;
        let mut pending = Strut::default();
        pending.ignores_quirky = walker_quirky;
        let mut collapsed_top = Strut::default();
        collapsed_top.ignores_quirky = top_edge_quirky;
        if quirks {
            collapsed_top.append_start(self.doc, Some(node), used.margin_top);
        } else {
            collapsed_top.append(used.margin_top);
        }
        let left = parent.map_or(0.0, |parent| parent.used.edge_left);
        let hash = entry.hash;
        let record = self.records.blocks.push(
            BlockRecord {
                node,
                parent: record_parent,
                end: 0,
                flags: 0,
                x: left + used.margin_left + used.shift.0,
                y: 0.0,
                width: used.width + used.edges_x,
                height: 0.0,
            },
            BlockCold {
                first_baseline: NO_BASELINE,
                last_baseline: NO_BASELINE,
                margin_top: used.margin_top,
                margin_bottom: used.margin_bottom,
                reach_top: 0.0,
                reach_bottom: 0.0,
                key: [hash as u32, (hash >> 32) as u32],
            },
        );
        let flat = entry.flat;
        let page_top = parent.map_or(0.0, |parent| {
            parent.page_top + parent.used.edge_top + parent.cursor
        });
        self.state.frames.push(Frame {
            node,
            next: self.first_child(node, flat),
            record,
            style: style_id,
            used,
            cursor: 0.0,
            pending,
            collapsed_top,
            open,
            bfc_top,
            bfc_inline,
            context,
            float_start,
            placed_top: 0.0,
            page_top,
            first_baseline: NO_BASELINE,
            last_baseline: NO_BASELINE,
            reach: (0.0, 0.0),
            old_height: None,
            flags,
        });
        if is_bfc {
            self.state.floats.push(Some(Floats::new(
                Band {
                    origin: 0.0,
                    inline: used.width,
                },
                entry.style.direction,
            )));
        } else {
            self.state.floats.push(None);
        }
        self.enter_leaf_scope();
        depth as usize
    }

    /// Lines that start with generated text have no first node.
    fn start_generated(&mut self, index: usize) {
        let node = self.state.frames[index].node;
        let style = self.state.frames[index].style;
        match self.styles.pseudo_of(style, node, PseudoElement::Before) {
            None | Some(Role::None | Role::OutOfFlow) => {}
            Some(Role::Inline)
                if self
                    .styles
                    .pseudo_box(style, node, PseudoElement::Before)
                    .is_some_and(|info| info.image) =>
            {
                self.cut(index, "genImage");
            }
            Some(Role::Inline) => {
                let next = self.state.frames[index].next;
                self.lines(index, next, true);
            }
            Some(Role::Block | Role::Island) => {
                if self.generated_block(index, PseudoElement::Before).is_none() {
                    self.cut(index, "genBlock");
                }
            }
            Some(_) => self.cut(index, "genOther"),
        }
    }

    pub(super) fn has_floats(&self) -> bool {
        let context = self.state.frames.last().map(|frame| frame.context);
        context.is_some_and(|context| {
            self.state
                .floats
                .get(context as usize)
                .and_then(|floats| floats.as_ref())
                .is_some_and(|floats| floats.has_old() || !floats.is_empty())
        })
    }

    /// Intrinsic widths from the sweep, or from the old engine if the sweep refuses them.
    pub(super) fn intrinsic_widths(
        &mut self,
        node: NodeId,
        space: &ConstraintSpace,
    ) -> IntrinsicSizes {
        let layout = self.islands.layout;
        let containers = &mut self.work.containers;
        let table_columns = &mut self.work.table_columns;
        if let Ok(sizes) = super::intrinsic::widths_with(
            self.doc,
            self.styles,
            self.finder,
            self.store,
            Some(super::intrinsic::Host {
                layout,
                containers,
                table_columns: Some(table_columns),
            }),
            node,
            space,
        ) {
            return sizes;
        }
        self.old_intrinsic_widths(node, space)
    }

    #[cold]
    #[inline(never)]
    fn old_intrinsic_widths(&mut self, node: NodeId, space: &ConstraintSpace) -> IntrinsicSizes {
        let old = self.islands.layout;
        let Some(box_id) = old.box_id(node) else {
            return IntrinsicSizes::default();
        };
        self.tally_old("widths", box_id, || "block".to_string());
        let (mut ctx, store) = self.context_and_store();
        ctx.suppress_cache = true;
        ctx.cache_enabled = false;
        width_store::old_measure(store, &mut ctx, box_id, Some(node), space, false)
    }

    /// The floats of the formatting context that `index` belongs to.
    pub(super) fn floats_of(&self, index: usize) -> Option<&Floats> {
        let context = self.state.frames.get(index)?.context as usize;
        self.state.floats.get(context)?.as_ref()
    }

    pub(super) fn floats_of_mut(&mut self, index: usize) -> Option<&mut Floats> {
        let context = self.state.frames.get(index)?.context as usize;
        self.state.floats.get_mut(context)?.as_mut()
    }

    fn context_has_floats(&self, index: usize) -> bool {
        let Some(frame) = self.state.frames.get(index) else {
            return false;
        };
        self.state
            .floats
            .get(frame.context as usize)
            .and_then(|f| f.as_ref())
            .is_some_and(|f| !f.is_empty())
    }

    /// Point the context's floats at the content band of the block at `index`.
    pub(super) fn set_band(&mut self, index: usize) {
        let (context, origin, inline, style) = {
            let frame = &self.state.frames[index];
            (
                frame.context as usize,
                frame.bfc_inline,
                frame.used.width,
                frame.style,
            )
        };
        if let Some(Some(floats)) = self.state.floats.get_mut(context) {
            let direction = self.styles.get(style).style.direction;
            floats.set_band(Band { origin, inline });
            floats.set_direction(direction);
        }
    }

    /// Give an open block its place, now that nothing can change its top margin any more. `line`
    /// is the style of the block with the line that closed the top.
    #[inline]
    pub(super) fn settle(&mut self, index: usize, line: Option<u32>) {
        if self.state.frames[index].has(FRAME_PLACED) {
            return;
        }
        self.settle_with(index, line, None);
    }

    fn settle_with(&mut self, index: usize, line: Option<u32>, margin_strut: Option<Strut>) {
        let frame = &self.state.frames[index];
        if frame.has(FRAME_PLACED) {
            return;
        }
        let (record, shift) = (frame.record, frame.used.shift.1);
        let margin = frame.collapsed_top.sum();
        let style_id = frame.style;
        let (flags, clear, auto_inline) = {
            let entry = self.styles.get(style_id);
            (entry.flags, entry.style.clear, entry.style.width.is_auto())
        };
        let parent_with_floats = frame
            .has(FRAME_BFC)
            .then(|| index.checked_sub(1))
            .flatten()
            .filter(|&parent| self.context_has_floats(parent));
        let margins = if let Some(parent) = parent_with_floats {
            let parent_width = self.state.frames[parent].used.width;
            let dir = self
                .styles
                .get(self.state.frames[parent].style)
                .style
                .direction;
            let edges = crate::fc::block::resolve_edges(
                &self.styles.get(frame.style).style,
                parent_width,
                crate::geometry::WritingMode::HorizontalTb,
                dir,
            );
            (
                edges.logical.margin.inline_start.unwrap_or(0.0),
                edges.logical.margin.inline_end.unwrap_or(0.0),
            )
        } else {
            (0.0, 0.0)
        };
        let top = Top {
            node: Some(frame.node),
            margin,
            margin_strut,
            is_bfc: frame.has(FRAME_BFC),
            clears: flags & STYLE_CLEARS != 0,
            clear,
            line,
            width: frame.used.width + frame.used.edges_x,
            height: frame.used.height.unwrap_or(0.0) + frame.used.edges_y,
            margins,
            child: Some(index),
            auto_inline,
        };
        let (placed, y, page) = match index.checked_sub(1) {
            None => (margin, margin + shift, 0.0),
            Some(parent) => {
                let placed = self.place_top(parent, top);
                let parent = &self.state.frames[parent];
                (
                    placed,
                    (parent.used.edge_top + placed) + shift,
                    parent.page_top,
                )
            }
        };
        let frame = &mut self.state.frames[index];
        frame.flags |= FRAME_PLACED;
        frame.placed_top = placed;
        frame.page_top = page + y;
        if let Some(record) = self.records.blocks.get_mut(record) {
            record.y = y;
        }
        if let Some(cold) = self.records.blocks.cold_mut(record) {
            cold.margin_top = margin;
        }
    }
}

/// The top edge state of a parent while a child is placed.
struct TopEdge {
    combined: Strut,
    closed: Strut,
    top_shift: f32,
    is_open: bool,
}

#[inline(never)]
fn open_moves(
    parent: &Frame,
    space: &mut Option<&mut Floats>,
    top: &Top,
    edge: &TopEdge,
    clears_open: bool,
) {
    if !edge.is_open || !(top.is_bfc || top.clears) {
        return;
    }
    let margin = if clears_open {
        parent.open.with(parent.pending).sum()
    } else {
        edge.closed.sum()
    };
    if let Some(space) = space.as_deref_mut() {
        space.move_open_floats(margin);
    }
}

#[cold]
#[inline(never)]
fn clear_position(
    parent: &Frame,
    space: Option<&Floats>,
    top: &Top,
    pre: f32,
    clears_open: bool,
    limit: usize,
) -> (f32, bool) {
    let mut placed = pre;
    if top.clears {
        let clear_y = parent.bfc_top + pre;
        placed = space.map_or_else(
            || (parent.bfc_top + pre) - parent.bfc_top,
            |space| {
                if space.clears_below_before(top.clear, clear_y, limit) {
                    space.clearance_of_before(top.clear, clear_y, limit) - parent.bfc_top
                } else {
                    (parent.bfc_top + pre) - parent.bfc_top
                }
            },
        );
    }
    let has_clearance = clears_open || placed > pre;
    (placed, has_clearance)
}

#[inline(never)]
fn settle_top_edge(
    parent: &Frame,
    space: &mut Option<&mut Floats>,
    top: &Top,
    edge: &TopEdge,
    clears_open: bool,
    limit: usize,
) {
    let top_margin = if clears_open {
        parent.open.with(parent.pending)
    } else {
        edge.closed
    };
    let provisional = parent.cursor + top_margin.sum() - parent.open.sum();
    let moved = top.clears
        && space.as_deref().is_some_and(|space| {
            space.clears_below_before(top.clear, parent.bfc_top + provisional, limit)
        });
    let margin = if moved { 0.0 } else { edge.closed.sum() };
    if let Some(space) = space.as_deref_mut() {
        space.settle(margin);
    }
}

fn band_inline(floats: &Floats, top: &Top, at: f32) -> f32 {
    if top.auto_inline {
        let (_, start, end) = floats.band_for_block(at, 0.0, top.height, top.margins);
        (end - start).max(0.0)
    } else {
        top.width
    }
}

#[inline(never)]
fn band_position(
    parent: &Frame,
    space: &mut Option<&mut Floats>,
    top: &Top,
    search: f32,
    edge: &mut TopEdge,
    has_clearance: bool,
) -> (f32, Option<(f32, f32)>) {
    let Some(floats) = space.as_ref() else {
        return ((parent.bfc_top + search) - parent.bfc_top, None);
    };
    let at = parent.bfc_top + search;
    // An empty space returns the same band at `at` unless a negative offset meets a wide box.
    if floats.is_empty() && at.is_sign_positive() {
        return (at - parent.bfc_top, None);
    }
    let inline = band_inline(floats, top, at);
    if floats.is_empty() {
        // A child wider than the band, from negative inline margins, starts no higher than 0.
        let (by, _, _) = floats.band_for_block(at, inline, top.height, top.margins);
        if by > at && top.auto_inline {
            let (_, ls, le) = floats.band_for_block(at, 0.0, top.height, top.margins);
            if top.width <= le - ls + FIT_SLACK {
                return (search, None);
            }
        }
        return (by - parent.bfc_top, None);
    }
    let (by, ls, le) = floats.band_for_block(at, inline, top.height, top.margins);
    if edge.is_open && !has_clearance && by > at {
        edge.combined = parent.pending;
        edge.closed = parent.open.with(parent.pending);
        edge.top_shift = edge.closed.sum() - parent.open.sum();
        if let Some(floats) = space.as_deref_mut() {
            floats.move_open_floats(edge.closed.sum());
        }
        if let Some(floats) = space.as_ref() {
            let at = parent.bfc_top + edge.top_shift;
            let inline = band_inline(floats, top, at);
            let (by, ls, le) = floats.band_for_block(at, inline, top.height, top.margins);
            let placed = if by == at {
                (parent.bfc_top + edge.top_shift) - parent.bfc_top
            } else {
                by - parent.bfc_top
            };
            return (placed, Some((ls, le)));
        }
    }
    let placed = if by == at {
        (parent.bfc_top + search) - parent.bfc_top
    } else {
        by - parent.bfc_top
    };
    (placed, Some((ls, le)))
}

#[inline(never)]
fn close_edge(
    parent: &mut Frame,
    space: &mut Option<&mut Floats>,
    edge: &TopEdge,
    top: &Top,
    placed: f32,
    has_clearance: bool,
) -> f32 {
    let mut placed = placed;
    if edge.is_open {
        let margin = if has_clearance {
            parent.open.with(parent.pending).sum()
        } else {
            edge.closed.sum()
        };
        if let Some(floats) = space.as_deref_mut() {
            floats.settle(margin);
        }
        let shift = if has_clearance {
            let shift = parent.open.with(parent.pending).sum() - parent.open.sum();
            parent.collapsed_top = parent.collapsed_top.with(parent.pending);
            shift
        } else {
            parent.collapsed_top = parent.collapsed_top.with(edge.combined);
            parent.pending = Strut::default();
            edge.top_shift
        };
        parent.bfc_top += shift;
        parent.flags &= !FRAME_TOP_OPEN;
        placed = if top.is_bfc || has_clearance {
            placed - shift
        } else {
            0.0
        };
    }
    parent.open = if edge.is_open || has_clearance {
        Strut::default()
    } else {
        parent.open
    };
    placed
}

#[cold]
#[inline(never)]
fn adjust_band_child(
    frames: &mut [Frame],
    styles: &Styles,
    records: &mut Records,
    top: &Top,
    band: Option<(f32, f32)>,
    edge_left: f32,
    parent_width: f32,
    parent_height: Option<f32>,
    dir: Direction,
) {
    let (Some((ls, le)), Some(child)) = (band, top.child) else {
        return;
    };
    let frame = &mut frames[child];
    let style = &styles.get(frame.style).style;
    let (start_idx, end_idx) = match dir {
        Direction::Ltr => (3, 1),
        Direction::Rtl => (1, 3),
    };
    let start_auto = matches!(
        style.margin[start_idx],
        crate::style_extract::LengthPctAuto::Auto
    );
    let end_auto = matches!(
        style.margin[end_idx],
        crate::style_extract::LengthPctAuto::Auto
    );
    let available = le - ls + top.margins.0 + top.margins.1;
    if style.width.is_auto() {
        frame.used = super::flow::resolve_in(style, available, parent_height, dir, None);
    }
    let child_inline = frame.used.width + frame.used.edges_x;
    let inline_origin = if !start_auto {
        ls
    } else {
        let free = (le - ls - child_inline).max(0.0);
        ls + if end_auto { free * 0.5 } else { free }
    };
    if let Some(record) = records.blocks.get_mut(frame.record) {
        let x = super::flow::physical_x(dir, parent_width, inline_origin, child_inline);
        record.x = edge_left + x + frame.used.shift.0;
        record.width = child_inline;
    }
}

impl<'a, 'r> Sweep<'a, 'r> {
    pub(super) fn place_top(&mut self, index: usize, top: Top) -> f32 {
        let has_floats = self.context_has_floats(index);
        // A plain block with no floats, clearance or strut needs none of the edge machinery.
        if !has_floats && !top.is_bfc && !top.clears && top.margin_strut.is_none() {
            let doc = self.doc;
            let parent = &mut self.state.frames[index];
            let pending = if top.node.is_none() && top.margin == 0.0 {
                parent.pending
            } else {
                let mut pending = parent.pending;
                pending.append_start(doc, top.node, top.margin);
                pending
            };
            let placed = if parent.has(FRAME_TOP_OPEN) {
                let closed = parent.open.with(pending);
                let shift = closed.sum() - parent.open.sum();
                parent.collapsed_top = parent.collapsed_top.with(pending);
                parent.pending = Strut::default();
                parent.bfc_top += shift;
                parent.flags &= !FRAME_TOP_OPEN;
                parent.open = Strut::default();
                0.0
            } else {
                parent.cursor + pending.sum()
            };
            self.settle(index, top.line);
            if self.state.frames[index].flags & FRAME_MARKER == 0 {
                return placed;
            }
            return placed + self.marker_push(index, &top, placed);
        }
        if has_floats {
            self.set_band(index);
        }
        let State { frames, floats, .. } = &mut *self.state;
        let settles_top = has_floats
            && !top.is_bfc
            && top
                .child
                .is_some_and(|child| frames[child].used.has_top_edge);
        let float_limit = if top.clears || settles_top {
            top.child
                .map_or(usize::MAX, |child| frames[child].float_start)
        } else {
            usize::MAX
        };
        let parent = &mut frames[index];
        let pending = match top.margin_strut {
            Some(margin) => parent.pending.with(margin),
            None if top.node.is_none() && top.margin == 0.0 => parent.pending,
            None => {
                let mut pending = parent.pending;
                pending.append_start(self.doc, top.node, top.margin);
                pending
            }
        };
        let combined = pending;
        let closed = parent.open.with(combined);
        let mut edge = TopEdge {
            combined,
            closed,
            top_shift: closed.sum() - parent.open.sum(),
            is_open: parent.has(FRAME_TOP_OPEN),
        };
        let context = parent.context as usize;
        let mut space = if has_floats || top.is_bfc {
            floats.get_mut(context).and_then(|f| f.as_mut())
        } else {
            None
        };
        let clears_open = top.clears
            && space
                .as_deref()
                .is_some_and(|space| space.clears_open_of_before(top.clear, float_limit));
        let pre = if clears_open {
            parent.open.with(parent.pending).sum() - parent.open.sum()
        } else {
            parent.cursor + edge.combined.sum()
        };
        if has_floats && edge.is_open && (top.is_bfc || top.clears) {
            open_moves(parent, &mut space, &top, &edge, clears_open);
        }
        // A block with a top edge settles the floats its margins leave open, as fc/block.rs does.
        if settles_top {
            settle_top_edge(parent, &mut space, &top, &edge, clears_open, float_limit);
        }
        let (mut placed, has_clearance) = if top.clears {
            clear_position(
                parent,
                space.as_deref(),
                &top,
                pre,
                clears_open,
                float_limit,
            )
        } else {
            (pre, clears_open)
        };
        let mut band_placed = None;
        if top.is_bfc {
            let search = if edge.is_open && !has_clearance {
                edge.top_shift
            } else {
                placed
            };
            let (band_y, band) =
                band_position(parent, &mut space, &top, search, &mut edge, has_clearance);
            placed = band_y;
            band_placed = band;
        }
        if edge.is_open || has_clearance {
            placed = close_edge(parent, &mut space, &edge, &top, placed, has_clearance);
        }
        if band_placed.is_some() {
            let dir = self.styles.get(parent.style).style.direction;
            let (edge_left, parent_width, parent_height) =
                (parent.used.edge_left, parent.used.width, parent.used.height);
            adjust_band_child(
                frames,
                self.styles,
                self.records,
                &top,
                band_placed,
                edge_left,
                parent_width,
                parent_height,
                dir,
            );
        }
        self.settle(index, top.line);
        if self.state.frames[index].flags & FRAME_MARKER == 0 {
            placed
        } else {
            placed + self.marker_push(index, &top, placed)
        }
    }

    /// How far the marker of a list item moves the child with the first line down. The marker of
    /// most items has the font of that line, and then it fits.
    #[inline(never)]
    fn marker_push(&mut self, index: usize, top: &Top, placed: f32) -> f32 {
        let parent = &mut self.state.frames[index];
        if !parent.has(FRAME_MARKER) {
            return 0.0;
        }
        parent.flags &= !FRAME_MARKER;
        let item = &self.styles.get(parent.style).style;
        let fits = |line: u32| share_strut(item, &self.styles.get(line).style);
        let Some(node) = top.node.filter(|_| !top.line.is_some_and(fits)) else {
            return 0.0;
        };
        let edge_top = parent.used.edge_top;
        if self.depth != 0 {
            return self.refuse_marker();
        }
        let Some(style) = self.doc.element(node).and_then(|el| self.styles.of(el)) else {
            return self.refuse_marker();
        };
        let Some(old) = self.live_block(index, node, style, "marker") else {
            return self.refuse_marker();
        };
        (old.rect.y - edge_top - placed).max(0.0)
    }

    #[cold]
    #[inline(never)]
    fn refuse_marker(&mut self) -> f32 {
        self.refusal = Some(Reason::Marker);
        0.0
    }

    /// Whether a block that collapses through has clearance below the parent's floats.
    fn clears_through(&self, index: usize, before_end: Strut) -> bool {
        let frame = &self.state.frames[index];
        let style = self.styles.get(frame.style);
        if style.flags & STYLE_CLEARS == 0 {
            return false;
        }
        let Some(floats) = self.floats_of(index - 1) else {
            return false;
        };
        if floats.clears_open_of_before(style.style.clear, frame.float_start) {
            return true;
        }
        let parent = &self.state.frames[index - 1];
        let pre = parent.cursor + parent.pending.with(before_end).sum();
        floats.clears_below_before(style.style.clear, parent.bfc_top + pre, frame.float_start)
    }

    /// Go on below a child.
    pub(super) fn advance(&mut self, index: usize, placed: f32, child: Ending) {
        let frame = &mut self.state.frames[index];
        frame.cursor = placed + child.height.max(0.0);
        frame.pending = Strut::of(child.margin_bottom);
        frame.flags |= FRAME_SOLID;
    }

    /// Go on after a child that margins collapse through. Returns where its top is.
    pub(super) fn collapse(&mut self, index: usize, child: Ending) -> f32 {
        let frame = &mut self.state.frames[index];
        let (all, before_end) = child.through.unwrap_or_default();
        let placed = if frame.has(FRAME_TOP_OPEN) {
            0.0
        } else {
            frame.cursor + frame.pending.with(before_end).sum()
        };
        frame.pending = frame.pending.with(all);
        placed
    }

    /// Move the content of a block that aligns its content in the block axis. The caller has
    /// checked that the block has no old height and aligns its content.
    #[inline(never)]
    fn shift_aligned_content(&mut self, index: usize) {
        let frame = &self.state.frames[index];
        let style = &self.styles.get(frame.style).style;
        let cursor = frame.cursor.max(0.0);
        let content = frame
            .used
            .height
            .unwrap_or(cursor)
            .max(frame.used.min_height)
            .min(frame.used.max_height)
            .max(0.0);
        let shift = crate::fc::block::align_content_shift(style, content - cursor);
        if shift == 0.0 {
            return;
        }
        let record = frame.record;
        let end = self.records.blocks.len();
        if matches!(style.position, PositionKind::Absolute | PositionKind::Fixed) {
            let frame = &mut self.state.frames[index];
            if !frame.first_baseline.is_nan() {
                frame.first_baseline += shift;
            }
            if !frame.last_baseline.is_nan() {
                frame.last_baseline += shift;
            }
        }
        for i in record + 1..end {
            if let Some(block) = self.records.blocks.get_mut(i) {
                if block.parent == record {
                    block.y += shift;
                }
            }
        }
        // Every paragraph in this block or below it comes after those of the blocks before it.
        for i in (0..self.records.paragraphs.len()).rev() {
            let paragraph = self.records.paragraphs.get_mut(i);
            let Some(paragraph) = paragraph.filter(|paragraph| paragraph.block >= record) else {
                break;
            };
            if paragraph.block == record {
                paragraph.y += shift;
            }
        }
        let origin = self.state.frames[index].record;
        for entry in self
            .records
            .positioned
            .iter_mut()
            .filter(|entry| entry.origin == origin)
        {
            if let Some(pos) = entry.position.as_mut() {
                pos.y += shift;
                pos.y_center = pos.y_center.map(|center| center + shift);
            }
        }
        let frame = &mut self.state.frames[index];
        frame.reach = (frame.reach.0 + shift, frame.reach.1 + shift);
    }

    fn close(&mut self) {
        let index = self.state.frames.len() - 1;
        let (node, context, style_id) = {
            let frame = &self.state.frames[index];
            (frame.node, frame.context as usize, frame.style)
        };
        if flat::is_closed(self.doc, node) {
            self.close_closed(index, node);
        }
        let (floats_in, ends_with_floats, has_loose_marker) = {
            let frame = &self.state.frames[index];
            let (floats_in, ends_with_floats) =
                match self.state.floats.get(context).and_then(|f| f.as_ref()) {
                    Some(floats) => {
                        let old = floats.has_old();
                        (
                            old || (!floats.is_empty() && floats.end() > frame.bfc_top),
                            context == index && old,
                        )
                    }
                    None => (false, false),
                };
            (floats_in, ends_with_floats, frame.has(FRAME_MARKER))
        };
        let has_end = self.styles.pseudo_of(style_id, node, PseudoElement::After);
        if matches!(has_end, Some(Role::Inline))
            && self.state.frames[index].flags & (FRAME_END_TAKEN | FRAME_SOLID) == FRAME_SOLID
            && !self.end_lines(index)
        {
            self.cut(index, "endInline");
        }
        let is_generated = match has_end {
            Some(Role::Block | Role::Island) => {
                self.state.frames[index].old_height.is_none()
                    && self.generated_block(index, PseudoElement::After).is_none()
            }
            Some(Role::Inline) => !self.state.frames[index].has(FRAME_SOLID),
            Some(Role::Float) => true,
            _ => false,
        };
        let end_cut = if ends_with_floats {
            Some("endFloats")
        } else if has_loose_marker {
            Some("looseMarker")
        } else if is_generated {
            Some("genEnd")
        } else {
            None
        };
        if self.state.frames[index].old_height.is_none() {
            if let Some(caller) = end_cut {
                self.cut(index, caller);
            }
        }
        let (aligned, contain, hides_baselines) = {
            let style = &self.styles.get(style_id).style;
            let aligned = self.state.frames[index].old_height.is_none()
                && !matches!(
                    style.align_content(),
                    AlignValue::Normal | AlignValue::LastBaseline
                );
            (
                aligned,
                style
                    .has_size_containment()
                    .then(|| style.contain_intrinsic_block(style.writing_mode)),
                style.hides_baselines(),
            )
        };
        if aligned {
            self.shift_aligned_content(index);
        }
        let floats_end = self
            .state
            .floats
            .get(context)
            .and_then(|floats| floats.as_ref())
            .filter(|floats| context == index && !floats.has_old())
            .map_or(0.0, |floats| floats.end());
        let ending = self.state.frames[index].ending(self.doc, floats_end, contain);
        let cleared_through = self.settle_ending(index, ending);
        self.finish(index, ending, hides_baselines, floats_in, cleared_through);
    }

    /// A closed `details` hides content that still has baselines in the old engine, so its own
    /// baselines come from there. Nested layouts refuse it before they get here.
    #[cold]
    #[inline(never)]
    fn close_closed(&mut self, index: usize, node: NodeId) {
        let hidden = flat::has_hidden_box(self.doc, self.styles, node);
        let old = if hidden {
            let id = self.islands.layout.box_id(node);
            index
                .checked_sub(1)
                .zip(id)
                .and_then(|(parent, id)| self.live_flow(parent, id, Reason::Cut("closed"), None))
        } else {
            None
        };
        let frame = &mut self.state.frames[index];
        if let Some(old) = old {
            frame.first_baseline = old.first_baseline;
            frame.last_baseline = old.last_baseline;
        }
        if hidden {
            frame.cursor += frame.pending.sum();
            frame.pending = Strut::default();
            frame.flags |= FRAME_SOLID;
        }
    }

    /// Give an open block its place before it ends; a cleared through block needs its strut.
    pub(in crate::sweep) fn settle_ending(&mut self, index: usize, ending: Ending) -> bool {
        if let Some((_, before_end)) = ending.through {
            if index > 0 && self.clears_through(index, before_end) {
                self.settle_with(index, None, Some(before_end));
                return true;
            }
        } else if index > 0 && !self.state.frames[index].has(FRAME_PLACED) {
            self.settle(index, None);
        }
        if index == 0 && !self.state.frames[0].has(FRAME_PLACED) {
            self.settle(0, None);
        }
        false
    }

    pub(super) fn finish(
        &mut self,
        index: usize,
        ending: Ending,
        hides_baselines: bool,
        floats_in: bool,
        cleared_through: bool,
    ) {
        let Some(top) = self.state.frames.last() else {
            return;
        };
        let record_id = top.record;
        let style = top.style;
        let placed_top = top.placed_top;
        let first_baseline = top.first_baseline;
        let last_baseline = top.last_baseline;
        let reach = top.reach;
        let shift = top.used.shift.1;
        let flags = top.flags;
        let _ = self.state.frames.pop();
        if self.open_wrap.is_some_and(|(host, _)| host == record_id) {
            self.open_wrap = None;
        }
        self.state.floats.pop();
        self.exit_leaf_scope();
        let mut y = None;
        if let Some(parent) = index.checked_sub(1) {
            let mut advance = false;
            let placed = match ending.through {
                Some((all, before_end)) => {
                    let placed = if cleared_through {
                        let parent = &mut self.state.frames[parent];
                        parent.pending = all;
                        parent.cursor = placed_top - before_end.sum();
                        parent.flags |= FRAME_CLEARED_END;
                        placed_top
                    } else {
                        self.collapse(parent, ending)
                    };
                    y = Some((self.state.frames[parent].used.edge_top + placed) + shift);
                    placed
                }
                None => {
                    advance = true;
                    placed_top
                }
            };
            let parent = &mut self.state.frames[parent];
            if advance {
                parent.cursor = placed_top + ending.height.max(0.0);
                parent.pending = Strut::of(ending.margin_bottom);
                parent.flags |= FRAME_SOLID;
            }
            let top = (parent.used.edge_top + placed) + shift;
            if !hides_baselines {
                parent.note_baselines(top + first_baseline, top + last_baseline);
            }
            parent.note_reach(top + reach.0, top + ending.height.max(reach.1));
        }
        let end = self.records.blocks.len();
        if let Some(record) = self.records.blocks.get_mut(record_id) {
            if ending.through.is_some() {
                record.flags |= RECORD_THROUGH;
            }
            record.y = y.unwrap_or(record.y);
            record.end = end;
            record.height = ending.height;
            if floats_in {
                record.flags |= RECORD_FLOATS_IN;
            }
        }
        if let Some(cold) = self.records.blocks.cold_mut(record_id) {
            if let Some((all, _)) = ending.through {
                cold.margin_top = all.sum();
            }
            cold.margin_bottom = ending.margin_bottom;
            cold.first_baseline = first_baseline;
            cold.last_baseline = last_baseline;
            cold.reach_top = reach.0;
            cold.reach_bottom = reach.1.max(ending.height);
        }
        if !self.records.positioned_waiting.is_empty() {
            let establishes = self.styles.get(style).style.is_abs_cb();
            self.place_in_cb(record_id, establishes);
            let end = self.records.blocks.len();
            if let Some(record) = self.records.blocks.get_mut(record_id) {
                record.end = end;
            }
        }
        if flags & FRAME_SAVING != 0 {
            self.save_range(
                record_id,
                ending.through.is_some() || (flags & FRAME_BFC == 0 && self.has_floats()),
            );
        }
        if !self.split_wraps.is_empty() {
            self.close_split_wrap(record_id, index, shift);
        }
    }

    /// Fit the anonymous block of a split inline around its finished block.
    #[cold]
    #[inline(never)]
    fn close_split_wrap(&mut self, record_id: u32, index: usize, shift: f32) {
        let Some(w) = self.take_split_wrap(record_id) else {
            return;
        };
        let host = self.state.frames.get(index.wrapping_sub(1));
        let host_left = host.map_or(0.0, |parent| parent.used.edge_left);
        let host_record = host.map_or(NO_RECORD, |parent| parent.record);
        let Some(record) = self.records.blocks.get_mut(record_id) else {
            return;
        };
        let (x, y, width, height, end) =
            (record.x, record.y, record.width, record.height, record.end);
        let Some(wrapper) = self.records.blocks.get_mut(w) else {
            return;
        };
        if wrapper.end == u32::MAX {
            wrapper.x = host_left;
            wrapper.y = y - shift;
        }
        let (wx, wy) = (wrapper.x, wrapper.y);
        let new_x = x - wx;
        let new_y = y - wy;
        wrapper.width = wrapper.width.max(new_x + width);
        wrapper.height = wrapper.height.max(new_y + height);
        wrapper.end = end;
        if let Some(record) = self.records.blocks.get_mut(record_id) {
            record.x = new_x;
            record.y = new_y;
        }
        self.open_wrap = Some((host_record, w));
    }

    #[cold]
    #[inline(never)]
    fn new_split_wrapper(&mut self, host: u32, node: NodeId) -> u32 {
        let record = self.records.blocks.len() as u32;
        self.records.blocks.push(
            BlockRecord {
                node,
                parent: host,
                end: u32::MAX,
                flags: RECORD_ANONYMOUS,
                x: 0.0,
                y: 0.0,
                width: 0.0,
                height: 0.0,
            },
            BlockCold {
                first_baseline: NO_BASELINE,
                last_baseline: NO_BASELINE,
                margin_top: 0.0,
                margin_bottom: 0.0,
                reach_top: 0.0,
                reach_bottom: 0.0,
                key: [0; 2],
            },
        );
        record
    }

    fn take_split_wrap(&mut self, record: u32) -> Option<u32> {
        let at = self.split_wraps.iter().rposition(|&(r, _)| r == record)?;
        Some(self.split_wraps.swap_remove(at).1)
    }
}
