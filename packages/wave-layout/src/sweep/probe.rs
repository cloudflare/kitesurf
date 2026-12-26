// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Runs the sweep beside the finished layout of a page and compares the two. Read only.

use std::cell::{OnceCell, RefCell};
use std::fmt::Write as _;
use std::mem::size_of;

use rustc_hash::FxHashMap;
use smallvec::SmallVec;
use wave_dom::flat_tree::flat_parent;
use wave_dom::{Document, NodeId};
use wave_text::font_choice::fnv1a;
use wave_text::TextContext;

use super::dirty::Marks;
use super::flow::Frame;
use super::island::{node_boxes, preorder, BoxIdentity, Islands, NodeBoxes, OldLayout};
use super::kept::Kept;
use super::record::{
    BlockCold, BlockRecord, Origin, ParagraphRecord, RECORD_ANONYMOUS, RECORD_ATOMIC,
    RECORD_ISLAND, RECORD_POSITIONED,
};
use super::styles::{Styles, StylesCache};
use super::update::{self, Outcome};
use super::Since;
use super::walk::{Records, State, Sweep};
use super::width_store::WidthStore;
use crate::box_tree::{BoxKind, BoxTree};
use crate::fc::inline::{LineFinder, WordWidths};
use crate::geometry::PhysicalRect;
use crate::round_grid::RoundBackup;
use crate::{BoxId, FragmentId, LayoutEngine};

const MAX_LISTED: usize = 12;

/// The finished layout of the old engine, read only by probes after a sweep.
#[derive(Clone, Copy)]
pub(super) struct OldPage<'a> {
    pub(super) boxes: &'a crate::box_tree::BoxTree,
    pub(super) fragments: &'a crate::fragment::FragmentTree,
    pub(super) backup: &'a RoundBackup,
}

impl OldPage<'_> {
    pub(super) fn fragment_of(&self, node: NodeId) -> Option<FragmentId> {
        self.fragments.fragments_for_node(node).first().copied()
    }

    pub(super) fn exact_rect(&self, id: FragmentId) -> Option<PhysicalRect> {
        let own = self.fragments.get(id)?.border_rect;
        Some(
            self.backup
                .unrounded_rect(self.fragments, id)
                .unwrap_or(own),
        )
    }

    /// The offset of a fragment from the border box of an ancestor, before rounding.
    pub(super) fn exact_offset_within(
        &self,
        from: FragmentId,
        container: FragmentId,
    ) -> Option<(f32, f32)> {
        let mut offset = (0.0f32, 0.0f32);
        let mut current = from;
        while current != container {
            let fragment = self.fragments.get(current)?;
            let rect = self.exact_rect(current)?;
            offset.0 += rect.x;
            offset.1 += rect.y;
            current = fragment.parent?;
        }
        Some(offset)
    }
}

/// What the sweep needs from the old layout of one page, and what it found on the last run.
#[derive(Debug, Default)]
pub struct SweepProbe {
    records: Records,
    kept: Kept,
    widths: WordWidths,
    width_store: WidthStore,
    report: String,
    stops: u32,
    state_bytes: usize,
    generation: u32,
    /// Style and width of the last run, to keep the width store across a width change.
    styles: u64,
    /// The style table of the last run, kept while the document style epoch stays the same.
    styles_cache: Option<Box<StylesCache>>,
    width: u32,
    /// Width and first stopping point of a run that finished in one step.
    complete: Option<(u32, f32)>,
    /// What a counted run did, as JSON.
    work: Option<String>,
    /// Node to box of the layout that the last sweep read.
    box_ids: NodeBoxes,
    /// The box tree `box_ids` was filled from, kept while the tree is untouched.
    box_identity: Option<BoxIdentity>,
}

fn bits(rect: PhysicalRect) -> [u32; 4] {
    [rect.x, rect.y, rect.width, rect.height].map(|value| (value + 0.0).to_bits())
}

/// Fold the bytes of `values` into an FNV-1a hash, shared by every field the result hashes.
#[inline(never)]
fn hash_words(hash: u64, values: &[u32]) -> u64 {
    fnv1a(hash, values.iter().flat_map(|value| value.to_le_bytes()))
}

/// Node to record index for the few nodes an edit names. A lookup scans the live records once
/// and keeps the answer, so an edit that names one node builds no full map. After 16 distinct
/// lookups it builds one map instead, so a bulk restyle stays linear.
pub(super) struct NodeLookup<'a> {
    records: &'a Records,
    found: RefCell<SmallVec<[(NodeId, Option<u32>); 16]>>,
    map: OnceCell<FxHashMap<NodeId, u32>>,
}

const PROMOTE_AFTER: usize = 16;

impl<'a> NodeLookup<'a> {
    pub(super) fn new(records: &'a Records) -> Self {
        Self {
            records,
            found: RefCell::new(SmallVec::new()),
            map: OnceCell::new(),
        }
    }

    pub(super) fn get(&self, node: NodeId) -> Option<u32> {
        if self.records.nodes_ready {
            return self.records.node_of(node);
        }
        if let Some(map) = self.map.get() {
            return map.get(&node).copied();
        }
        let found = self.found.borrow();
        if let Some(&(_, index)) = found.iter().find(|&&(seen, _)| seen == node) {
            return index;
        }
        if found.len() >= PROMOTE_AFTER {
            drop(found);
            return self
                .map
                .get_or_init(|| self.build_map())
                .get(&node)
                .copied();
        }
        drop(found);
        let index = self
            .records
            .blocks
            .live()
            .find_map(|(index, block)| (block.node == node).then_some(index));
        self.found.borrow_mut().push((node, index));
        index
    }

    fn build_map(&self) -> FxHashMap<NodeId, u32> {
        let mut map = FxHashMap::default();
        map.reserve(self.records.blocks.len() as usize);
        for (index, block) in self.records.blocks.live() {
            map.entry(block.node).or_insert(index);
        }
        map
    }
}

/// What one `run` asks for, after the cheap checks that decide whether it can be skipped.
struct Plan<'a> {
    step: f32,
    stops: u32,
    root_width: Option<f32>,
    since: Since<'a>,
    counted: bool,
    keep: bool,
    print: u64,
    width: u32,
    generation: u32,
}

/// Take the cached style table when it still matches the page, or build a fresh one.
#[inline(never)]
fn styles_for<'a>(
    slot: &mut Option<Box<StylesCache>>,
    reuse: bool,
    doc: &'a Document,
) -> Box<Styles<'a>> {
    let cached = if reuse {
        slot.take()
    } else {
        *slot = None;
        None
    };
    match cached {
        Some(cache) if cache.matches(doc) => Box::new(Styles::with_cache(doc, *cache)),
        _ => Box::new(Styles::new(doc)),
    }
}

/// Keep the style table for the next run unless the pass left stale entries in it.
#[inline(never)]
fn store_styles(slot: &mut Option<Box<StylesCache>>, styles: Box<Styles<'_>>, always: bool) {
    if always || !styles.has_stale() {
        *slot = Some(Box::new((*styles).into_cache()));
    } else {
        *slot = None;
    }
}

/// A fresh style table on the heap, so a sweep's frame holds only its pointer.
#[inline(never)]
pub(super) fn boxed_styles<'a>(doc: &'a Document) -> Box<Styles<'a>> {
    Box::new(Styles::new(doc))
}

/// A line finder on the heap, taking the word widths of the last run when the caller has them.
#[inline(never)]
pub(super) fn boxed_finder<'t>(
    text: &'t mut TextContext,
    widths: Option<&mut WordWidths>,
) -> Box<LineFinder<'t>> {
    let widths = widths.map_or_else(WordWidths::default, std::mem::take);
    Box::new(LineFinder::with_widths(text, widths))
}

/// A sweep on the heap, so a step's frame holds only its pointer.
#[inline(never)]
pub(super) fn boxed_sweep<'a, 'r>(
    doc: &'a Document,
    styles: &'r mut Styles<'a>,
    finder: &'r mut LineFinder<'a>,
    islands: &'r mut Islands<'a>,
    records: &'r mut Records,
    state: &'r mut State,
    store: &'r mut WidthStore,
) -> Box<Sweep<'a, 'r>> {
    Box::new(Sweep::new(
        doc, styles, finder, islands, records, state, store,
    ))
}

/// Put the word widths of the run back in their slot, so the frame holds no copy of them.
#[inline(never)]
fn store_widths(finder: Box<LineFinder<'_>>, slot: &mut WordWidths) {
    *slot = finder.into_widths();
}

pub(crate) fn trim_record_widths(layout: Option<&mut super::product::RecordLayout>, limit: usize) {
    if let Some(layout) = layout {
        layout.widths.trim_paragraphs(limit);
    }
}

impl SweepProbe {
    /// Sweep over a page that `engine` has laid out, and compare every block.
    pub fn new(engine: &LayoutEngine, doc: &Document, text: &mut TextContext) -> Self {
        let box_ids = node_boxes(&engine.boxes);
        let old = OldLayout {
            boxes: &engine.boxes,
            box_ids: &box_ids,
        };
        let mut islands = Islands::new(old);
        let (mut records, mut state) = (Records::default(), State::default());
        let generation = text.fonts.generation();
        let mut styles = boxed_styles(doc);
        let mut finder = boxed_finder(text, None);
        let mut width_store = WidthStore::default();
        records.stats.enable();
        {
            let mut sweep = boxed_sweep(
                doc,
                &mut *styles,
                &mut *finder,
                &mut islands,
                &mut records,
                &mut state,
                &mut width_store,
            );
            sweep.run(f32::INFINITY);
        }
        let mut styles_cache = None;
        store_styles(&mut styles_cache, styles, false);
        let mut report = String::with_capacity(4096);
        report.push('{');
        let _ = write!(report, "\"quirks\":{}", doc.is_quirks_mode());
        let page = OldPage {
            boxes: &engine.boxes,
            fragments: &engine.fragments,
            backup: &engine.round_backup,
        };
        compare(doc, page, &records, &mut report);
        report.push_str(&records.stats.json());
        report.push_str(&finder.stats_json());
        report.push('}');
        let mut widths = WordWidths::default();
        store_widths(finder, &mut widths);
        Self {
            records,
            widths,
            width_store,
            report,
            generation,
            styles: style_print(&engine.boxes),
            styles_cache,
            width: doc.viewport().width.to_bits(),
            box_ids,
            box_identity: Some(BoxIdentity::of(&engine.boxes, doc, generation)),
            ..Self::default()
        }
    }

    /// Update the records for an edit with the old layout of the page.
    pub(super) fn apply_update<'d>(
        &mut self,
        engine: &'d LayoutEngine,
        doc: &'d Document,
        text: &'d mut TextContext,
        marks: &Marks,
        live: Option<OldPage<'_>>,
    ) -> Outcome {
        self.complete = None;
        self.records.live_memo.clear();
        if marks.roots.is_empty() && !marks.counters {
            return Outcome::Covered;
        }
        let old = OldLayout {
            boxes: &engine.boxes,
            box_ids: &self.box_ids,
        };
        let mut styles = styles_for(&mut self.styles_cache, true, doc);
        let mut finder = boxed_finder(text, None);
        let outcome = update::apply(
            &mut self.records,
            doc,
            &mut *styles,
            &mut *finder,
            marks,
            live,
            Some(old),
        );
        store_styles(&mut self.styles_cache, styles, false);
        outcome
    }

    /// The comparison as JSON.
    pub fn report(&self) -> &str {
        &self.report
    }

    /// The records of the last run, for the freeze probe.
    pub(super) fn records(&self) -> &Records {
        &self.records
    }

    /// The records of the last run, replaced after a fresh sweep.
    pub(super) fn records_mut(&mut self) -> &mut Records {
        self.complete = None;
        self.records.reuse = Default::default();
        self.records.live_memo.clear();
        &mut self.records
    }

    /// Replay outer islands and answer nested questions live, stopping every `step` pixels.
    /// With `counted` the work is counted too, which makes the run slower.
    pub fn run(
        &mut self,
        engine: &LayoutEngine,
        doc: &Document,
        text: &mut TextContext,
        step: f32,
        stops: u32,
        root_width: Option<f32>,
        since: Since<'_>,
        counted: bool,
    ) {
        let font_generation = text.fonts.generation();
        let same_fonts = self.generation == font_generation;
        let can_keep = !matches!(since, Since::Unknown) && same_fonts;
        let width = root_width.unwrap_or_else(|| doc.viewport().width).to_bits();
        let print = style_print(&engine.boxes);
        let width_keep = same_fonts && print == self.styles && width != self.width;
        let keep = can_keep || width_keep;
        // A completed page owns all containing blocks, generated text and live answers.
        // A shorter step can stop inside it. Zero stops explicitly discards the result.
        if can_keep
            && matches!(since, Since::Unchanged)
            && stops > 0
            && !counted
            && self
                .complete
                .is_some_and(|(old, limit)| old == width && step >= limit)
        {
            self.reset_kept();
            self.records.skipped = self.records.blocks.len();
            return;
        }
        self.complete = None;
        let plan = Plan {
            step,
            stops,
            root_width,
            since,
            counted,
            keep,
            print,
            width,
            generation: font_generation,
        };
        self.sweep_steps(engine, doc, text, plan);
    }

    /// Run the sweep steps, with the large tables on the heap so the frame holds pointers.
    #[inline(never)]
    fn sweep_steps(
        &mut self,
        engine: &LayoutEngine,
        doc: &Document,
        text: &mut TextContext,
        plan: Plan<'_>,
    ) {
        let mut width_store = std::mem::take(&mut self.width_store);
        let mut last = std::mem::take(&mut self.records);
        // The kept records only need the blocks, paragraphs and their links, so the buffers
        // that the sweep fills again keep their capacity and grow no second copy.
        std::mem::swap(&mut self.records.leaf_spaces, &mut last.leaf_spaces);
        std::mem::swap(
            &mut self.records.paragraph_overflows,
            &mut last.paragraph_overflows,
        );
        std::mem::swap(&mut self.records.counter_pieces, &mut last.counter_pieces);
        self.records.leaf_spaces.clear();
        self.records.paragraph_overflows.clear();
        self.records.counter_pieces.clear();
        if !plan.keep {
            width_store.clear();
        } else if let Since::Marked(marks) = plan.since {
            if !(marks.roots.is_empty() && !marks.counters) {
                let lookup = NodeLookup::new(&last);
                width_store.retain(|node| !marked_below(doc, node, marks, &lookup));
            }
        }
        width_store.counted = plan.counted;
        width_store.reset_stats();
        if plan.keep {
            self.kept.start(last, self.generation);
        } else {
            drop(last);
            self.reset_kept();
        }
        (self.stops, self.state_bytes) = (0, 0);
        let identity = BoxIdentity::of(&engine.boxes, doc, plan.generation);
        // A sweep of the same clean page at another width reads the same box tree.
        let keep_box_ids = self.box_identity == Some(identity)
            && matches!(plan.since, Since::Unchanged)
            && doc.replaced_texts().next().is_none()
            && !crate::box_builder::form_control_metadata_changed(
                &engine.boxes,
                doc,
                Some(&text.fonts),
            );
        if !keep_box_ids {
            self.box_ids.refill(&engine.boxes);
        }
        self.box_identity = Some(identity);
        let old = OldLayout {
            boxes: &engine.boxes,
            box_ids: &self.box_ids,
        };
        let mut islands = Islands::new(old);
        let reuse = plan.keep && plan.print == self.styles;
        let mut styles = styles_for(&mut self.styles_cache, reuse, doc);
        let mut state = State::default();
        let mut finder = boxed_finder(text, Some(&mut self.widths));
        if plan.counted {
            self.records.count_work();
            finder.count_work();
        }
        let mut bottom = plan.step;
        let mut finished = false;
        while self.stops < plan.stops {
            let mut sweep = boxed_sweep(
                doc,
                &mut *styles,
                &mut *finder,
                &mut islands,
                &mut self.records,
                &mut state,
                &mut width_store,
            );
            sweep.root_width = plan.root_width;
            sweep.kept = Some(&mut self.kept);
            if let Since::Marked(marks) = plan.since {
                sweep.marks = Some(marks);
            }
            if sweep.run(bottom) {
                finished = true;
                if self.stops == 0 {
                    self.complete = Some((plan.width, plan.step));
                }
                break;
            }
            self.stops += 1;
            self.state_bytes = self.state_bytes.max(state.bytes());
            bottom += plan.step;
        }
        store_styles(&mut self.styles_cache, styles, !finished);
        self.work = plan.counted.then(|| {
            let own = self.records.tally_json(old);
            format!("{{\"replayed\":{{}}{own}{}}}", finder.stats_json())
        });
        store_widths(finder, &mut self.widths);
        self.width_store = width_store;
        self.generation = text.fonts.generation();
        self.styles = plan.print;
        self.width = plan.width;
    }

    /// Start the kept records empty, dropping the ones of the last run.
    #[inline(never)]
    fn reset_kept(&mut self) {
        self.kept.start(Records::default(), self.generation);
    }

    /// Counts and sizes of the last run as JSON, with a hash of all bits that it found.
    pub fn result(&self) -> String {
        let mut hash = 0xcbf2_9ce4_8422_2325;
        let mut add = |values: &[u32]| hash = hash_words(hash, values);
        for (id, block) in self.records.blocks.live() {
            let Some(cold) = self.records.blocks.cold(id) else {
                continue;
            };
            add(&[block.node.raw(), block.parent, block.end, block.flags]);
            add(&bits(block.rect()));
            let effects = [
                cold.first_baseline,
                cold.last_baseline,
                cold.margin_top,
                cold.margin_bottom,
                cold.reach_top,
                cold.reach_bottom,
            ];
            add(&effects.map(f32::to_bits));
            add(&cold.key);
        }
        for paragraph in self.records.paragraphs.iter() {
            add(&[paragraph.block, paragraph.first.raw(), paragraph.lines]);
            let values = [
                paragraph.y,
                paragraph.height,
                paragraph.first_baseline,
                paragraph.last_top,
                paragraph.last_ascent,
                paragraph.widths[0],
                paragraph.widths[1],
            ];
            add(&values.map(f32::to_bits));
        }
        for record in self.records.positioned.iter() {
            add(&[
                record.node.raw(),
                record.block,
                record.paragraph,
                record.line,
            ]);
            add(&[record.offset.to_bits()]);
            if let Some(pos) = record.position {
                add(&[
                    pos.x.to_bits(),
                    pos.y.to_bits(),
                    pos.x_center.unwrap_or(f32::NAN).to_bits(),
                    pos.y_center.unwrap_or(f32::NAN).to_bits(),
                    u32::from(pos.x_end),
                    u32::from(pos.y_end),
                ]);
            }
        }
        let text = self.records.paragraphs.iter().filter(|text| text.lines > 0);
        let (own, lines) = text.fold((0, 0), |sum, text| (sum.0 + 1, sum.1 + text.lines));
        format!(
            "{{\"hash\":\"{:016x}\",\"ownParagraphs\":{own},\"ownLines\":{lines},\"blocks\":{},\"paragraphs\":{},\"blockBytes\":{},\
             \"paragraphBytes\":{},\"skipped\":{},\"equalInputs\":{},\"keptHits\":{},\"keptAsked\":{},\"keptMiss\":{:?},\
             \"widthBytes\":{},\"widthHits\":{},\"widthMisses\":{},\"widthRefusals\":{},\"stops\":{},\"stateBytes\":{},\
             \"sizes\":[{},{},{}],\"work\":{}}}",
            hash,
            self.records.blocks.len(),
            self.records.paragraphs.len(),
            self.records.blocks.bytes(),
            self.records.paragraphs.bytes(),
            self.records.skipped,
            self.records.equal_inputs(&self.kept.records),
            self.kept.hits,
            self.kept.asked,
            self.kept.miss,
            self.width_store.bytes(),
            self.width_store.hits,
            self.width_store.misses,
            self.width_store.refusals_json(),
            self.stops,
            self.state_bytes,
            size_of::<BlockRecord>(),
            size_of::<ParagraphRecord>(),
            size_of::<Frame>(),
            self.work.as_deref().unwrap_or("null"),
        )
    }
}

/// A hash of every box's style and identity, to notice a restyle between widths.
fn style_print(boxes: &BoxTree) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325;
    for index in 0..boxes.len() as u32 {
        let Some(id) = BoxId::from_index(index) else {
            continue;
        };
        let Some(node) = boxes.get(id) else {
            continue;
        };
        let mut word = boxes.style_hash(node.style_id);
        word ^= u64::from(node.kind as u8) << 56;
        word ^= u64::from(node.node_id.map_or(0, NodeId::raw));
        hash = fnv1a(hash, word.to_le_bytes().into_iter());
    }
    hash
}

fn clears_or_avoids(old: OldPage<'_>, records: &Records, block: &BlockRecord) -> bool {
    let mut current = Some(block);
    let mut steps = 0;
    while let Some(record) = current {
        steps += 1;
        if steps > 4096 {
            return false;
        }
        if let Some(style) = old
            .fragment_of(record.node)
            .and_then(|id| old.fragments.get(id))
            .and_then(|frag| old.boxes.style(frag.box_id))
        {
            if style.clear != crate::style_extract::ClearSide::None
                || style.float != crate::style_extract::FloatSide::None
                || crate::fc::block::establishes_bfc(style, style.is_multicol())
            {
                return true;
            }
        }
        current = (record.parent != super::record::NO_RECORD)
            .then(|| records.blocks.get(record.parent))
            .flatten();
    }
    false
}

fn near(a: f32, b: f32) -> bool {
    a.is_finite() && b.is_finite() && (a - b).abs() <= 1.0 / 64.0
}

fn close_rect(a: PhysicalRect, b: PhysicalRect) -> bool {
    near(a.x, b.x) && near(a.y, b.y) && near(a.width, b.width) && near(a.height, b.height)
}

fn close_baseline(own: f32, old: Option<f32>) -> bool {
    old.is_none_or(|old| near(own, old))
}

const RAW_OWN: u16 = 1;
const RAW_RECT_EXACT: u16 = 1 << 1;
const RAW_BASE_EXACT: u16 = 1 << 2;
const RAW_CLOSE_OWN: u16 = 1 << 3;
const RAW_ELIGIBLE: u16 = 1 << 4;
const RAW_ROUNDED_SAME: u16 = 1 << 5;
const RAW_HAS_ID: u16 = 1 << 6;
const RAW_TINY: u16 = 1 << 7;
const RAW_CHILD_TINY: u16 = 1 << 8;
const RAW_WRONG_BELOW: u16 = 1 << 9;
const RAW_TINY_SEED: u16 = RAW_OWN | RAW_ELIGIBLE | RAW_CLOSE_OWN;
const RAW_EXACT: u16 = RAW_RECT_EXACT | RAW_BASE_EXACT | RAW_ROUNDED_SAME;

struct Raw<'a> {
    block: &'a BlockRecord,
    cold: &'a BlockCold,
    page_y: f32,
    flags: u16,
}

#[cfg(target_pointer_width = "32")]
const _: () = assert!(size_of::<Raw<'static>>() <= 16);

/// The wrapper fragment and parent fragment of an atomic box whose wrapper differs from the
/// parent's own fragment.
fn wrapper_pair(
    old: OldPage<'_>,
    records: &Records,
    block: &BlockRecord,
    id: Option<FragmentId>,
) -> Option<(FragmentId, FragmentId)> {
    let parent = records
        .blocks
        .get(block.parent)
        .and_then(|parent| old.fragment_of(parent.node))?;
    let wrapper = id
        .and_then(|id| old.fragments.get(id))
        .and_then(|fragment| fragment.parent)?;
    (wrapper != parent).then_some((wrapper, parent))
}

/// Offset of an atomic box's wrapper from its parent's fragment, rounded or exact.
fn atomic_offset(
    old: OldPage<'_>,
    records: &Records,
    block: &BlockRecord,
    id: Option<FragmentId>,
    exact: bool,
) -> Option<(f32, f32)> {
    if block.flags & RECORD_ATOMIC == 0 {
        return None;
    }
    let (wrapper, parent) = wrapper_pair(old, records, block, id)?;
    if exact {
        old.exact_offset_within(wrapper, parent)
    } else {
        let offset = old.fragments.offset_within(wrapper, parent)?;
        Some((offset.x, offset.y))
    }
}

fn exact_of(
    old: OldPage<'_>,
    records: &Records,
    block: &BlockRecord,
    id: Option<FragmentId>,
) -> PhysicalRect {
    let mut exact = id.and_then(|id| old.exact_rect(id)).unwrap_or_default();
    if let Some((dx, dy)) = atomic_offset(old, records, block, id, true) {
        exact.x = dx + exact.x;
        exact.y = dy + exact.y;
    }
    exact
}

fn bit(flag: u16, on: bool) -> u16 {
    flag * u16::from(on)
}

fn parent_pos(pos: &[usize], parent: u32) -> Option<usize> {
    if parent == super::record::NO_RECORD {
        return None;
    }
    let p = *pos.get(parent as usize)?;
    (p != usize::MAX).then_some(p)
}

fn old_baselines(old: OldPage<'_>, id: Option<FragmentId>) -> (Option<f32>, Option<f32>) {
    let fragment = id.and_then(|id| old.fragments.get(id));
    (
        fragment.and_then(|old| old.first_baseline()),
        fragment.and_then(|old| old.last_baseline()),
    )
}

fn compare(doc: &Document, old: OldPage<'_>, records: &Records, report: &mut String) {
    let count = records.blocks.len() as usize;
    let mut origins: Vec<Origin> = Vec::with_capacity(count);
    let mut hidden = Vec::new();
    let mut raws: Vec<Raw<'_>> = Vec::with_capacity(count);
    let mut pos = vec![usize::MAX; count];
    for (index, block) in records.blocks.live() {
        let Some(cold) = records.blocks.cold(index) else {
            continue;
        };
        origins.resize(index as usize, Origin::default());
        let parent = origins.get(block.parent as usize).copied();
        let (rounded, origin) = block.rounded(parent.unwrap_or_default());
        origins.push(origin);
        if block.flags & RECORD_ANONYMOUS != 0 {
            continue;
        }
        let id = old.fragment_of(block.node);
        let exact = exact_of(old, records, block, id);
        let mut old_rounded = id
            .and_then(|id| old.fragments.get(id))
            .map(|fragment| fragment.border_rect)
            .unwrap_or_default();
        if let Some((dx, dy)) = atomic_offset(old, records, block, id, false) {
            old_rounded.x = dx + old_rounded.x;
            old_rounded.y = dy + old_rounded.y;
        }
        let rounded_same = bits(rounded) == bits(old_rounded);
        let island = block.flags & RECORD_ISLAND != 0;
        if island {
            if let Some(id) = id {
                hidden.push(hidden_below(doc, old, id, block.node));
            }
        }
        let (first, last) = old_baselines(old, id);
        let rect_exact = bits(block.rect()) == bits(exact);
        let base_exact = (cold.first_baseline + 0.0).to_bits()
            == first
                .map_or(cold.first_baseline + 0.0, |v| v + 0.0)
                .to_bits()
            && (cold.last_baseline + 0.0).to_bits()
                == last.map_or(cold.last_baseline + 0.0, |v| v + 0.0).to_bits();
        let page_y = origin.exact.1;
        let eligible = !island && page_y > 65_536.0 && clears_or_avoids(old, records, block);
        let close_own = (!rect_exact && close_rect(block.rect(), exact))
            || (!base_exact
                && close_baseline(cold.first_baseline, first)
                && close_baseline(cold.last_baseline, last));
        let mut flags = bit(RAW_OWN, !island)
            | bit(RAW_RECT_EXACT, rect_exact)
            | bit(RAW_BASE_EXACT, base_exact)
            | bit(RAW_CLOSE_OWN, close_own)
            | bit(RAW_ELIGIBLE, eligible)
            | bit(RAW_ROUNDED_SAME, rounded_same)
            | bit(RAW_HAS_ID, id.is_some());
        if flags & RAW_TINY_SEED == RAW_TINY_SEED {
            flags |= RAW_TINY;
        }
        pos[index as usize] = raws.len();
        raws.push(Raw {
            block,
            cold,
            page_y,
            flags,
        });
    }
    for i in (0..raws.len()).rev() {
        let flags = raws[i].flags;
        if flags & RAW_OWN != 0 && flags & RAW_CLOSE_OWN != 0 && flags & RAW_CHILD_TINY != 0 {
            raws[i].flags |= RAW_TINY;
        }
        if raws[i].flags & RAW_TINY != 0 {
            if let Some(p) = parent_pos(&pos, raws[i].block.parent) {
                raws[p].flags |= RAW_CHILD_TINY;
            }
        }
    }
    for i in 0..raws.len() {
        let flags = raws[i].flags;
        if let Some(p) = parent_pos(&pos, raws[i].block.parent) {
            if raws[p].flags & RAW_TINY != 0
                && flags & RAW_OWN != 0
                && flags & RAW_RECT_EXACT != 0
                && flags & RAW_BASE_EXACT != 0
            {
                raws[i].flags |= RAW_TINY;
            }
        }
    }
    for i in (0..raws.len()).rev() {
        let flags = raws[i].flags;
        if flags & RAW_HAS_ID == 0 || flags & RAW_RECT_EXACT != 0 || flags & RAW_TINY != 0 {
            continue;
        }
        if let Some(p) = parent_pos(&pos, raws[i].block.parent) {
            raws[p].flags |= RAW_WRONG_BELOW;
        }
    }
    let mut roots = Vec::with_capacity(MAX_LISTED);
    for raw in &raws {
        let flags = raw.flags;
        if flags & RAW_HAS_ID == 0
            || flags & RAW_RECT_EXACT != 0
            || flags & RAW_TINY != 0
            || flags & RAW_WRONG_BELOW != 0
        {
            continue;
        }
        if roots.len() >= MAX_LISTED {
            break;
        }
        let id = old.fragment_of(raw.block.node);
        roots.push(format!(
            "{} parent {:?} own {}: {} instead of {}",
            raw.block.node.raw(),
            parent_pos(&pos, raw.block.parent).map(|p| raws[p].block.node.raw()),
            flags & RAW_OWN != 0,
            show(raw.block.rect()),
            show(exact_of(old, records, raw.block, id)),
        ));
    }
    let _ = write!(report, ",\"roots\":{roots:?}");
    let (mut own, mut own_exact, mut own_rounded) = (0, 0, 0);
    let (mut others, mut others_rounded, mut baselines) = (0, 0, 0);
    let (mut tiny_count, mut tiny_baselines) = (0, 0);
    let (mut pos_placed, mut pos_equal) = (0, 0);
    for raw in &raws {
        if raw.block.flags & RECORD_POSITIONED == 0 || raw.block.flags & RECORD_ISLAND != 0 {
            continue;
        }
        pos_placed += 1;
        pos_equal += u32::from(raw.flags & RAW_RECT_EXACT != 0 && raw.flags & RAW_BASE_EXACT != 0);
    }
    let mut tiny_listed = Vec::with_capacity(5);
    let mut listed = Vec::with_capacity(MAX_LISTED);
    for raw in &raws {
        let flags = raw.flags;
        if flags & RAW_OWN == 0 {
            others += 1;
            others_rounded += u32::from(flags & RAW_ROUNDED_SAME != 0);
            continue;
        }
        own += 1;
        let block = raw.block;
        let cold = raw.cold;
        let name = doc.element(block.node).map_or("", |el| &*el.local_name);
        if flags & RAW_HAS_ID == 0 {
            listed.push(format!("{:?} has no old fragment", block.node));
            continue;
        }
        let id = old.fragment_of(block.node);
        if flags & RAW_TINY != 0 {
            tiny_count += 1;
            tiny_baselines += 1;
            if tiny_listed.len() < 5 {
                let (first, last) = old_baselines(old, id);
                tiny_listed.push(format!(
                    "{} {} page {} rect {} instead of {} baselines {} {} expected {:?} {:?}",
                    name,
                    block.node.raw(),
                    raw.page_y,
                    show(block.rect()),
                    show(exact_of(old, records, block, id)),
                    cold.first_baseline,
                    cold.last_baseline,
                    first,
                    last,
                ));
            }
            continue;
        }
        own_exact += u32::from(flags & RAW_RECT_EXACT != 0);
        own_rounded += u32::from(flags & RAW_ROUNDED_SAME != 0);
        baselines += u32::from(flags & RAW_BASE_EXACT != 0);
        if flags & RAW_BASE_EXACT == 0 && listed.len() < MAX_LISTED {
            let (first, last) = old_baselines(old, id);
            listed.push(format!(
                "{} baselines {} {} expected {:?} {:?}",
                block.node.raw(),
                cold.first_baseline,
                cold.last_baseline,
                first,
                last,
            ));
        }
        if flags & RAW_EXACT != RAW_EXACT && listed.len() < MAX_LISTED {
            listed.push(format!(
                "{} {} flags {} margins {} {}: {} instead of {}",
                name,
                block.node.raw(),
                block.flags,
                cold.margin_top,
                cold.margin_bottom,
                show(block.rect()),
                show(exact_of(old, records, block, id)),
            ));
        }
    }
    let mut order: Vec<usize> = Vec::with_capacity(MAX_LISTED);
    for index in 0..hidden.len() {
        let at = order.partition_point(|&other| hidden[other] >= hidden[index]);
        if at < MAX_LISTED {
            order.insert(at, index);
            order.truncate(MAX_LISTED);
        }
    }
    let hidden: Vec<_> = order
        .iter()
        .filter_map(|&index| hidden.get(index))
        .map(|(blocks, name)| format!("{blocks} {name}"))
        .collect();
    let _ = write!(report, ",\"hidden\":{hidden:?}");
    let total = records.blocks.len();
    let dead = total as usize - records.blocks.live().count();
    let _ = write!(report, ",\"dead\":{dead},\"records\":{total}");
    let boxes = (0..old.boxes.len() as u32).filter_map(BoxId::from_index);
    let kinds = boxes
        .filter_map(|id| old.boxes.get(id))
        .map(|node| node.kind);
    let old_blocks = kinds.filter(|&kind| kind == BoxKind::Block).count();
    let _ = write!(
        report,
        ",\"own\":{own},\"ownExact\":{own_exact},\"ownRounded\":{own_rounded},\
         \"baselines\":{baselines},\"tiny\":{tiny_count},\"tinyBaselines\":{tiny_baselines},\"tinyListed\":{tiny_listed:?},\
         \"islandBlocks\":{others},\"islandRounded\":{others_rounded},\"oldBlocks\":{old_blocks},\
         \"oldBoxes\":{},\"differences\":{listed:?},\"posPlaced\":{pos_placed},\"posEqual\":{pos_equal}",
        old.boxes.len(),
    );
}

/// How many blocks the old engine still lays out in a box, and what kind of box it is.
fn hidden_below(doc: &Document, old: OldPage<'_>, id: FragmentId, node: NodeId) -> (usize, String) {
    let Some(root) = old.fragments.get(id).map(|fragment| fragment.box_id) else {
        return (0, String::new());
    };
    let mut blocks = 0;
    for id in preorder(old.boxes, root) {
        blocks += usize::from(old.boxes.get(id).is_some_and(|b| b.kind == BoxKind::Block));
    }
    let name = doc.element(node).map_or("", |el| &*el.local_name);
    let style = old.boxes.style(root);
    let style = style.map(|s| (s.display, s.position, s.float, s.direction));
    let kind = old.boxes.get(root).map(|b| b.kind);
    (blocks, format!("{name} {} {kind:?} {style:?}", node.raw()))
}

fn show(rect: PhysicalRect) -> String {
    format!("({} {} {} {})", rect.x, rect.y, rect.width, rect.height)
}

/// Whether a width-store node or a block below it is marked.
pub(super) fn marked_below(
    doc: &Document,
    node: NodeId,
    marks: &Marks,
    lookup: &NodeLookup<'_>,
) -> bool {
    let mut current = Some(node);
    while let Some(id) = current {
        if let Some(index) = lookup.get(id) {
            return marks.marked(index);
        }
        current = flat_parent(doc, id);
    }
    false
}
