// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Runs the sweep beside the finished layout of a page and compares the two. Read only.

use std::fmt::Write as _;
use std::mem::size_of;

use wave_dom::{Document, NodeId};
use wave_text::font_choice::fnv1a;
use wave_text::TextContext;

use super::flow::Frame;
use super::island::{Island, Islands, OldLayout};
use super::record::{BlockRecord, Origin, ParagraphRecord, RECORD_ANONYMOUS, RECORD_ISLAND};
use super::styles::Styles;
use super::walk::{Records, State, Sweep};
use crate::box_tree::BoxKind;
use crate::fc::inline::LineFinder;
use crate::geometry::PhysicalRect;
use crate::{BoxId, FragmentId, LayoutEngine};

const MAX_LISTED: usize = 12;

/// What the sweep needs from the old layout of one page, and what it found on the last run.
#[derive(Debug, Default)]
pub struct SweepProbe {
    islands: Vec<Island>,
    records: Records,
    report: String,
    stops: u32,
    state_bytes: usize,
}

fn bits(rect: PhysicalRect) -> [u32; 4] {
    [rect.x, rect.y, rect.width, rect.height].map(|value| (value + 0.0).to_bits())
}

impl SweepProbe {
    /// Sweep over a page that `engine` has laid out, and compare every block.
    pub fn new(engine: &LayoutEngine, doc: &Document, text: &mut TextContext) -> Self {
        let old = OldLayout {
            boxes: &engine.boxes,
            fragments: &engine.fragments,
            backup: &engine.round_backup,
        };
        let mut islands = Islands::record(old);
        let (mut records, mut state) = (Records::default(), State::default());
        let (mut styles, mut finder) = (Styles::new(doc), LineFinder::new(text));
        records.stats.enable();
        Sweep::new(
            doc,
            &mut styles,
            &mut finder,
            &mut islands,
            &mut records,
            &mut state,
        )
        .run(f32::INFINITY);
        let mut report = String::from("{");
        let _ = write!(report, "\"quirks\":{}", doc.is_quirks_mode());
        let _ = write!(report, ",\"missing\":{}", islands.missing);
        for (name, count) in &islands.counts {
            let _ = write!(report, ",\"{name}\":{count}");
        }
        compare(doc, old, &records, &mut report);
        report.push_str(&records.stats.json());
        report.push_str(&finder.stats_json());
        report.push('}');
        Self {
            islands: islands.into_list(),
            records,
            report,
            ..Self::default()
        }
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
        &mut self.records
    }

    /// Replay outer islands and answer nested questions live, stopping every `step` pixels.
    pub fn run(
        &mut self,
        engine: &LayoutEngine,
        doc: &Document,
        text: &mut TextContext,
        step: f32,
        stops: u32,
    ) {
        self.records = Records::default();
        (self.stops, self.state_bytes) = (0, 0);
        let old = OldLayout {
            boxes: &engine.boxes,
            fragments: &engine.fragments,
            backup: &engine.round_backup,
        };
        let mut islands = Islands::replay(old, std::mem::take(&mut self.islands), 0);
        let (mut styles, mut state) = (Styles::new(doc), State::default());
        let mut finder = LineFinder::new(text);
        let mut bottom = step;
        while self.stops < stops {
            let mut sweep = Sweep::new(
                doc,
                &mut styles,
                &mut finder,
                &mut islands,
                &mut self.records,
                &mut state,
            );
            if sweep.run(bottom) {
                break;
            }
            self.stops += 1;
            self.state_bytes = self.state_bytes.max(state.bytes());
            bottom += step;
        }
        self.islands = islands.into_list();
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
                paragraph.last_baseline,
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
             \"paragraphBytes\":{},\"stops\":{},\"stateBytes\":{},\"islandBytes\":{},\
             \"sizes\":[{},{},{}]}}",
            hash,
            self.records.blocks.len(),
            self.records.paragraphs.len(),
            self.records.blocks.bytes(),
            self.records.paragraphs.bytes(),
            self.stops,
            self.state_bytes,
            self.islands.capacity() * size_of::<Island>(),
            size_of::<BlockRecord>(),
            size_of::<ParagraphRecord>(),
            size_of::<Frame>(),
        )
    }
}

fn clears_or_avoids(old: OldLayout<'_>, records: &Records, block: &BlockRecord) -> bool {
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

fn compare(doc: &Document, old: OldLayout<'_>, records: &Records, report: &mut String) {
    let mut origins: Vec<Origin> = Vec::new();
    let mut tiny_origins: Vec<bool> = Vec::new();
    let (mut own, mut own_exact, mut own_rounded) = (0, 0, 0);
    let (mut others, mut others_rounded, mut baselines) = (0, 0, 0);
    let (mut tiny, mut tiny_baselines) = (0, 0);
    let mut tiny_listed = Vec::new();
    let mut listed = Vec::new();
    let mut hidden = Vec::new();
    for (index, block) in records.blocks.live() {
        origins.resize(index as usize, Origin::default());
        let parent = origins.get(block.parent as usize).copied();
        let (rounded, origin) = block.rounded(parent.unwrap_or_default());
        origins.push(origin);
        tiny_origins.resize(index as usize, false);
        let parent_tiny = block.parent != super::record::NO_RECORD
            && tiny_origins
                .get(block.parent as usize)
                .copied()
                .unwrap_or(false);
        tiny_origins.push(parent_tiny);
        if block.flags & RECORD_ANONYMOUS != 0 {
            continue;
        }
        let Some(id) = old.fragment_of(block.node) else {
            listed.push(format!("{:?} has no old fragment", block.node));
            continue;
        };
        let exact = old.exact_rect(id).unwrap_or_default();
        let old_rounded = old.fragments.get(id).map(|fragment| fragment.border_rect);
        let old_rounded = old_rounded.unwrap_or_default();
        let rounded_same = bits(rounded) == bits(old_rounded);
        if block.flags & RECORD_ISLAND != 0 {
            others += 1;
            others_rounded += u32::from(rounded_same);
            hidden.push(hidden_below(doc, old, id, block.node));
        } else {
            own += 1;
            let rect_exact = bits(block.rect()) == bits(exact);
            let old_frag = old.fragments.get(id);
            let first = old_frag.and_then(|old| old.first_baseline());
            let last = old_frag.and_then(|old| old.last_baseline());
            let base_exact = (block.first_baseline + 0.0).to_bits()
                == first
                    .map_or(block.first_baseline + 0.0, |v| v + 0.0)
                    .to_bits()
                && (block.last_baseline + 0.0).to_bits()
                    == last
                        .map_or(block.last_baseline + 0.0, |v| v + 0.0)
                        .to_bits();
            let page_y = origin.exact.1;
            let eligible = page_y > 65_536.0 && clears_or_avoids(old, records, block);
            let tiny_rect = !rect_exact && eligible && close_rect(block.rect(), exact);
            let tiny_base = !base_exact
                && eligible
                && close_baseline(block.first_baseline, first)
                && close_baseline(block.last_baseline, last);
            let tiny_origin = eligible && parent_tiny && rect_exact && base_exact && !rounded_same;
            let tiny_rect = tiny_rect || tiny_origin;
            let tiny_base = tiny_base || tiny_origin;
            own_exact += u32::from(rect_exact && !tiny_origin);
            own_rounded += u32::from(rounded_same && !tiny_rect);
            baselines += u32::from(base_exact && !tiny_origin);
            tiny += u32::from(tiny_rect);
            tiny_baselines += u32::from(tiny_base);
            tiny_origins[index as usize] = tiny_rect || tiny_base;
            let name = doc.element(block.node).map(|el| el.local_name.to_string());
            if tiny_rect || tiny_base {
                if tiny_listed.len() < 5 {
                    tiny_listed.push(format!(
                        "{} {} page {} rect {} instead of {} baselines {} {} expected {first:?} {last:?}",
                        name.clone().unwrap_or_default(),
                        block.node.raw(),
                        page_y,
                        show(block.rect()),
                        show(exact),
                        block.first_baseline,
                        block.last_baseline,
                    ));
                }
                continue;
            }
            let matches = rounded_same && rect_exact && base_exact;
            if !base_exact && listed.len() < MAX_LISTED {
                listed.push(format!(
                    "{} baselines {} {} expected {first:?} {last:?}",
                    block.node.raw(),
                    block.first_baseline,
                    block.last_baseline
                ));
            }
            if !matches && listed.len() < MAX_LISTED {
                listed.push(format!(
                    "{} {} flags {} margins {} {}: {} instead of {}",
                    name.unwrap_or_default(),
                    block.node.raw(),
                    block.flags,
                    block.margin_top,
                    block.margin_bottom,
                    show(block.rect()),
                    show(exact),
                ));
            }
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
         \"baselines\":{baselines},\"tiny\":{tiny},\"tinyBaselines\":{tiny_baselines},\"tinyListed\":{tiny_listed:?},\
         \"islandBlocks\":{others},\"islandRounded\":{others_rounded},\"oldBlocks\":{old_blocks},\
         \"oldBoxes\":{},\"differences\":{listed:?}",
        old.boxes.len(),
    );
}

/// How many blocks the old engine still lays out in a box, and what kind of box it is.
fn hidden_below(
    doc: &Document,
    old: OldLayout<'_>,
    id: FragmentId,
    node: NodeId,
) -> (usize, String) {
    let Some(root) = old.fragments.get(id).map(|fragment| fragment.box_id) else {
        return (0, String::new());
    };
    let (mut blocks, mut stack) = (0, vec![root]);
    while let Some(id) = stack.pop() {
        blocks += usize::from(old.boxes.get(id).is_some_and(|b| b.kind == BoxKind::Block));
        stack.extend(old.boxes.children(id));
    }
    let name = doc.element(node).map(|el| el.local_name.to_string());
    let style = old.boxes.style(root);
    let style = style.map(|s| (s.display, s.position, s.float, s.direction));
    let kind = old.boxes.get(root).map(|b| b.kind);
    let name = name.unwrap_or_default();
    (blocks, format!("{name} {} {kind:?} {style:?}", node.raw()))
}

fn show(rect: PhysicalRect) -> String {
    format!("({} {} {} {})", rect.x, rect.y, rect.width, rect.height)
}
