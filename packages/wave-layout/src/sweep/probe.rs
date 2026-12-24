// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Runs the sweep beside the finished layout of a page and compares the two. Read only.

use std::cell::RefCell;
use std::fmt::Write as _;
use std::mem::size_of;

use smallvec::SmallVec;
use wave_dom::flat_tree::flat_parent;
use wave_dom::{Document, NodeId};
use wave_text::font_choice::fnv1a;
use wave_text::TextContext;

use super::dirty::Marks;
use super::flow::Frame;
use super::island::{node_boxes, preorder, Islands, NodeBoxes, OldLayout};
use super::kept::Kept;
use super::record::{
    BlockRecord, Origin, ParagraphRecord, RECORD_ANONYMOUS, RECORD_ATOMIC, RECORD_ISLAND,
    RECORD_POSITIONED,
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
    styles_cache: Option<StylesCache>,
    width: u32,
    /// Width and first stopping point of a run that finished in one step.
    complete: Option<(u32, f32)>,
    /// What a counted run did, as JSON.
    work: Option<String>,
    /// Node to box of the layout that the last sweep read.
    box_ids: NodeBoxes,
}

fn bits(rect: PhysicalRect) -> [u32; 4] {
    [rect.x, rect.y, rect.width, rect.height].map(|value| (value + 0.0).to_bits())
}

/// Node to record index for the few nodes an edit names. A lookup scans the live records once
/// and keeps the answer, so an edit that names one node builds no full map.
pub(super) struct NodeLookup<'a> {
    records: &'a Records,
    found: RefCell<SmallVec<[(NodeId, Option<u32>); 8]>>,
}

impl<'a> NodeLookup<'a> {
    pub(super) fn new(records: &'a Records) -> Self {
        Self {
            records,
            found: RefCell::new(SmallVec::new()),
        }
    }

    pub(super) fn get(&self, node: NodeId) -> Option<u32> {
        let found = self.found.borrow();
        if let Some(&(_, index)) = found.iter().find(|&&(seen, _)| seen == node) {
            return index;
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
        let (mut styles, mut finder) = (Styles::new(doc), LineFinder::new(text));
        let mut width_store = WidthStore::default();
        records.stats.enable();
        Sweep::new(
            doc,
            &mut styles,
            &mut finder,
            &mut islands,
            &mut records,
            &mut state,
            &mut width_store,
        )
        .run(f32::INFINITY);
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
        Self {
            records,
            widths: finder.into_widths(),
            width_store,
            report,
            generation,
            styles: style_print(&engine.boxes),
            width: doc.viewport().width.to_bits(),
            box_ids,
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
        self.styles_cache = None;
        let old = OldLayout {
            boxes: &engine.boxes,
            box_ids: &self.box_ids,
        };
        let mut styles = Styles::new(doc);
        let mut finder = LineFinder::new(text);
        update::apply(
            &mut self.records,
            doc,
            &mut styles,
            &mut finder,
            marks,
            live,
            Some(old),
        )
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
        let can_keep =
            !matches!(since, Since::Unknown) && self.generation == text.fonts.generation();
        let width = root_width.unwrap_or_else(|| doc.viewport().width).to_bits();
        let print = style_print(&engine.boxes);
        let width_keep = self.generation == text.fonts.generation()
            && print == self.styles
            && width != self.width;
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
            self.kept.start(Records::default(), self.generation);
            self.records.skipped = self.records.blocks.len();
            return;
        }
        self.complete = None;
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
        if !can_keep && !width_keep {
            width_store.clear();
        } else if let Since::Marked(marks) = since {
            if !(marks.roots.is_empty() && !marks.counters) {
                let lookup = NodeLookup::new(&last);
                width_store.retain(|node| !marked_below(doc, node, marks, &lookup));
            }
        }
        width_store.counted = counted;
        width_store.reset_stats();
        self.kept.start(
            if can_keep { last } else { Records::default() },
            self.generation,
        );
        (self.stops, self.state_bytes) = (0, 0);
        self.box_ids = NodeBoxes::default();
        let box_ids = node_boxes(&engine.boxes);
        let old = OldLayout {
            boxes: &engine.boxes,
            box_ids: &box_ids,
        };
        let mut islands = Islands::new(old);
        let cached = if can_keep && print == self.styles {
            self.styles_cache.take()
        } else {
            self.styles_cache = None;
            None
        };
        let mut styles = match cached {
            Some(cache) if cache.matches(doc) => Styles::with_cache(doc, cache),
            _ => Styles::new(doc),
        };
        let mut state = State::default();
        let mut finder = LineFinder::with_widths(text, std::mem::take(&mut self.widths));
        if counted {
            self.records.count_work();
            finder.count_work();
        }
        let mut bottom = step;
        let mut finished = false;
        while self.stops < stops {
            let mut sweep = Sweep::new(
                doc,
                &mut styles,
                &mut finder,
                &mut islands,
                &mut self.records,
                &mut state,
                &mut width_store,
            );
            sweep.root_width = root_width;
            sweep.kept = Some(&mut self.kept);
            if let Since::Marked(marks) = since {
                sweep.marks = Some(marks);
            }
            if sweep.run(bottom) {
                finished = true;
                if self.stops == 0 {
                    self.complete = Some((width, step));
                }
                break;
            }
            self.stops += 1;
            self.state_bytes = self.state_bytes.max(state.bytes());
            bottom += step;
        }
        self.styles_cache = if !finished || !styles.has_stale() {
            Some(styles.into_cache())
        } else {
            None
        };
        self.work = counted.then(|| {
            let own = self.records.tally_json(old);
            format!("{{\"replayed\":{{}}{own}{}}}", finder.stats_json())
        });
        self.widths = finder.into_widths();
        self.width_store = width_store;
        self.generation = text.fonts.generation();
        self.styles = print;
        self.width = width;
        self.box_ids = box_ids;
    }

    /// Counts and sizes of the last run as JSON, with a hash of all bits that it found.
    pub fn result(&self) -> String {
        let mut hash = 0xcbf2_9ce4_8422_2325;
        let mut add = |values: &[u32]| {
            hash = fnv1a(hash, values.iter().flat_map(|value| value.to_le_bytes()));
        };
        for (_, block) in self.records.blocks.live() {
            add(&[block.node.raw(), block.parent, block.end, block.flags]);
            add(&bits(block.rect()));
            let effects = [
                block.first_baseline,
                block.last_baseline,
                block.margin_top,
                block.margin_bottom,
                block.reach_top,
                block.reach_bottom,
            ];
            add(&effects.map(f32::to_bits));
            add(&block.key);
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
        let miss = format!("{:?}", self.kept.miss);
        format!(
            "{{\"hash\":\"{:016x}\",\"ownParagraphs\":{own},\"ownLines\":{lines},\"blocks\":{},\"paragraphs\":{},\"blockBytes\":{},\
             \"paragraphBytes\":{},\"skipped\":{},\"equalInputs\":{},\"keptHits\":{},\"keptAsked\":{},\"keptMiss\":{miss},\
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

struct Raw<'a> {
    block: &'a BlockRecord,
    id: Option<FragmentId>,
    own: bool,
    rect_exact: bool,
    base_exact: bool,
    close_own: bool,
    eligible: bool,
    rounded_same: bool,
    page_y: f32,
    first: Option<f32>,
    last: Option<f32>,
    exact: PhysicalRect,
}

fn compare(doc: &Document, old: OldPage<'_>, records: &Records, report: &mut String) {
    let count = records.blocks.len() as usize;
    let mut origins: Vec<Origin> = Vec::with_capacity(count);
    let mut hidden = Vec::new();
    let mut raws: Vec<Raw<'_>> = Vec::with_capacity(count);
    let mut pos = vec![usize::MAX; count];
    for (index, block) in records.blocks.live() {
        origins.resize(index as usize, Origin::default());
        let parent = origins.get(block.parent as usize).copied();
        let (rounded, origin) = block.rounded(parent.unwrap_or_default());
        origins.push(origin);
        if block.flags & RECORD_ANONYMOUS != 0 {
            continue;
        }
        let id = old.fragment_of(block.node);
        let mut exact = id.and_then(|id| old.exact_rect(id)).unwrap_or_default();
        let mut old_rounded = id
            .and_then(|id| old.fragments.get(id))
            .map(|fragment| fragment.border_rect)
            .unwrap_or_default();
        if block.flags & RECORD_ATOMIC != 0 {
            let parent = records
                .blocks
                .get(block.parent)
                .and_then(|parent| old.fragment_of(parent.node));
            let wrapper = id
                .and_then(|id| old.fragments.get(id))
                .and_then(|fragment| fragment.parent);
            if let (Some(parent), Some(wrapper)) = (parent, wrapper) {
                if wrapper != parent {
                    if let Some(offset) = old.exact_offset_within(wrapper, parent) {
                        let x = offset.0 + exact.x;
                        let y = offset.1 + exact.y;
                        exact.x = x;
                        exact.y = y;
                    }
                    if let Some(offset) = old.fragments.offset_within(wrapper, parent) {
                        let x = offset.x + old_rounded.x;
                        let y = offset.y + old_rounded.y;
                        old_rounded.x = x;
                        old_rounded.y = y;
                    }
                }
            }
        }
        let rounded_same = bits(rounded) == bits(old_rounded);
        let island = block.flags & RECORD_ISLAND != 0;
        if island {
            if let Some(id) = id {
                hidden.push(hidden_below(doc, old, id, block.node));
            }
        }
        let old_frag = id.and_then(|id| old.fragments.get(id));
        let first = old_frag.and_then(|old| old.first_baseline());
        let last = old_frag.and_then(|old| old.last_baseline());
        let rect_exact = bits(block.rect()) == bits(exact);
        let base_exact = (block.first_baseline + 0.0).to_bits()
            == first
                .map_or(block.first_baseline + 0.0, |v| v + 0.0)
                .to_bits()
            && (block.last_baseline + 0.0).to_bits()
                == last
                    .map_or(block.last_baseline + 0.0, |v| v + 0.0)
                    .to_bits();
        let page_y = origin.exact.1;
        let eligible = !island && page_y > 65_536.0 && clears_or_avoids(old, records, block);
        let close_own = (!rect_exact && close_rect(block.rect(), exact))
            || (!base_exact
                && close_baseline(block.first_baseline, first)
                && close_baseline(block.last_baseline, last));
        pos[index as usize] = raws.len();
        raws.push(Raw {
            block,
            id,
            own: !island,
            rect_exact,
            base_exact,
            close_own,
            eligible,
            rounded_same,
            page_y,
            first,
            last,
            exact,
        });
    }
    let parent_pos = |raw: &Raw<'_>| {
        if raw.block.parent == super::record::NO_RECORD {
            return None;
        }
        let p = *pos.get(raw.block.parent as usize)?;
        (p != usize::MAX).then_some(p)
    };
    let mut tiny = vec![false; raws.len()];
    for (i, raw) in raws.iter().enumerate() {
        tiny[i] = raw.own && raw.eligible && raw.close_own;
    }
    let mut child_tiny = vec![false; raws.len()];
    for i in (0..raws.len()).rev() {
        let raw = &raws[i];
        if raw.own && raw.close_own && child_tiny[i] {
            tiny[i] = true;
        }
        if tiny[i] {
            if let Some(p) = parent_pos(raw) {
                child_tiny[p] = true;
            }
        }
    }
    for i in 0..raws.len() {
        let raw = &raws[i];
        if let Some(p) = parent_pos(raw) {
            if tiny[p] && raw.own && raw.rect_exact && raw.base_exact {
                tiny[i] = true;
            }
        }
    }
    let mut wrong_below = vec![false; raws.len()];
    for i in (0..raws.len()).rev() {
        let raw = &raws[i];
        if raw.id.is_none() || raw.rect_exact || tiny[i] {
            continue;
        }
        if let Some(p) = parent_pos(raw) {
            wrong_below[p] = true;
        }
    }
    let mut roots = Vec::with_capacity(MAX_LISTED);
    for (i, raw) in raws.iter().enumerate() {
        if raw.id.is_none() || raw.rect_exact || tiny[i] || wrong_below[i] {
            continue;
        }
        if roots.len() >= MAX_LISTED {
            break;
        }
        roots.push(format!(
            "{} parent {:?} own {}: {} instead of {}",
            raw.block.node.raw(),
            parent_pos(raw).map(|p| raws[p].block.node.raw()),
            raw.own,
            show(raw.block.rect()),
            show(raw.exact),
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
        pos_equal += u32::from(raw.rect_exact && raw.base_exact);
    }
    let mut tiny_listed = Vec::with_capacity(5);
    let mut listed = Vec::with_capacity(MAX_LISTED);
    for (i, raw) in raws.iter().enumerate() {
        if !raw.own {
            others += 1;
            others_rounded += u32::from(raw.rounded_same);
            continue;
        }
        own += 1;
        let block = &raw.block;
        let name = doc.element(block.node).map_or("", |el| &*el.local_name);
        if raw.id.is_none() {
            listed.push(format!("{:?} has no old fragment", block.node));
            continue;
        }
        if tiny[i] {
            tiny_count += 1;
            tiny_baselines += 1;
            if tiny_listed.len() < 5 {
                tiny_listed.push(format!(
                    "{} {} page {} rect {} instead of {} baselines {} {} expected {:?} {:?}",
                    name,
                    block.node.raw(),
                    raw.page_y,
                    show(block.rect()),
                    show(raw.exact),
                    block.first_baseline,
                    block.last_baseline,
                    raw.first,
                    raw.last,
                ));
            }
            continue;
        }
        own_exact += u32::from(raw.rect_exact);
        own_rounded += u32::from(raw.rounded_same);
        baselines += u32::from(raw.base_exact);
        if !raw.base_exact && listed.len() < MAX_LISTED {
            listed.push(format!(
                "{} baselines {} {} expected {:?} {:?}",
                block.node.raw(),
                block.first_baseline,
                block.last_baseline,
                raw.first,
                raw.last,
            ));
        }
        if !(raw.rounded_same && raw.rect_exact && raw.base_exact) && listed.len() < MAX_LISTED {
            listed.push(format!(
                "{} {} flags {} margins {} {}: {} instead of {}",
                name,
                block.node.raw(),
                block.flags,
                block.margin_top,
                block.margin_bottom,
                show(block.rect()),
                show(raw.exact),
            ));
        }
    }
    hidden.sort_unstable_by(|a, b| b.cmp(a));
    hidden.truncate(MAX_LISTED);
    let hidden: Vec<_> = hidden
        .iter()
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
