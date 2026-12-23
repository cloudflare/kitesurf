// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Runs the sweep beside the finished layout of a page and compares the lines that `lines` shapes
//! with the line items of the old fragments, by bits. Read only.

use std::fmt::Write as _;

use wave_dom::Document;
use wave_text::TextContext;

use super::island::{node_boxes, Islands, OldLayout};
use super::lines::{Band, Refusal, REFUSAL_NAMES};
use super::record::RECORD_ISLAND;
use super::styles::Styles;
use super::walk::{Records, State, Sweep};
use crate::fc::inline::LineFinder;
use crate::fragment::{FragmentPayload, LineItem};
use crate::{FragmentId, LayoutEngine};

const MAX_LISTED: usize = 12;
/// Paragraphs in one screen, for the time and the bytes of a band.
const SCREEN_PARAGRAPHS: u32 = 60;

/// What the probe found on the last run.
#[derive(Debug, Default)]
pub struct LinesProbe {
    records: Records,
    band: Band,
    screen: (u32, u32),
    report: String,
}

fn bits(values: &[f32]) -> Vec<u32> {
    values.iter().map(|value| (value + 0.0).to_bits()).collect()
}

impl LinesProbe {
    /// Sweep over a page that `engine` has laid out, shape the lines of every paragraph that the
    /// sweep did itself, and compare them with the old line items.
    pub fn new(engine: &mut LayoutEngine, doc: &Document, text: &mut TextContext) -> Self {
        let box_ids = node_boxes(&engine.boxes);
        let old = OldLayout {
            boxes: &engine.boxes,
            box_ids: &box_ids,
        };
        let mut islands = Islands::new(old);
        let (mut records, mut state) = (Records::default(), State::default());
        let (mut styles, mut finder) = (Styles::new(doc), LineFinder::new(text));
        let mut store = super::width_store::WidthStore::default();
        Sweep::new(
            doc,
            &mut styles,
            &mut finder,
            &mut islands,
            &mut records,
            &mut state,
            &mut store,
        )
        .run(f32::INFINITY);
        let mut probe = Self {
            records,
            ..Self::default()
        };
        probe.screen = probe.screen_range();
        probe.shape_screen(doc, text);
        let mut report = String::from("{");
        probe.compare(engine, doc, text, &mut report);
        report.push('}');
        probe.report = report;
        probe
    }

    /// The comparison as JSON.
    pub fn report(&self) -> &str {
        &self.report
    }

    /// Shape the band of one screen again, into the same buffer. Only for timing.
    pub fn run(&mut self, doc: &Document, text: &mut TextContext) {
        self.shape_screen(doc, text);
    }

    /// The paragraphs of the first screen: the first `SCREEN_PARAGRAPHS` with lines of their own.
    fn screen_range(&self) -> (u32, u32) {
        let mut seen = 0;
        for index in 0..self.records.paragraphs.len() {
            if self
                .records
                .paragraphs
                .get(index)
                .is_some_and(|paragraph| paragraph.lines > 0)
            {
                seen += 1;
                if seen == SCREEN_PARAGRAPHS {
                    return (0, index + 1);
                }
            }
        }
        (0, self.records.paragraphs.len())
    }

    fn shape_screen(&mut self, doc: &Document, text: &mut TextContext) {
        let (from, to) = self.screen;
        let (mut styles, mut finder) = (Styles::new(doc), LineFinder::new(text));
        self.band
            .shape(doc, &mut styles, &mut finder, &self.records, from, to);
    }

    fn compare(
        &mut self,
        engine: &mut LayoutEngine,
        doc: &Document,
        text: &mut TextContext,
        report: &mut String,
    ) {
        let screen = self.band.counts_json();
        let side_bytes = self.records.exclusions.capacity()
            * std::mem::size_of::<crate::context::FloatExclusion>()
            + self.records.exclusion_ranges.capacity()
                * std::mem::size_of::<super::lines::ExclusionRange>();
        let (mut styles, mut finder) = (Styles::new(doc), LineFinder::new(text));
        let mut band = Band::default();
        let all = self.records.paragraphs.len();
        band.shape(doc, &mut styles, &mut finder, &self.records, 0, all);
        let totals = band.counts_json();
        let (mut asked, mut handled, mut equal) = (0u32, 0u32, 0u32);
        let (mut no_old, mut lines, mut runs, mut glyphs, mut boxes, mut atomics) =
            (0u32, 0u32, 0u32, 0u32, 0u32, 0u32);
        let mut refused = [0u32; REFUSAL_NAMES.len()];
        let mut listed: Vec<String> = Vec::new();
        for index in 0..all {
            let Some(paragraph) = self.records.paragraphs.get(index).copied() else {
                break;
            };
            if paragraph.lines == 0 {
                continue;
            }
            let Some(block) = self.records.blocks.get(paragraph.block).copied() else {
                continue;
            };
            if block.flags & RECORD_ISLAND != 0 {
                continue;
            }
            asked += 1;
            let shaped = band.lines(index);
            if shaped.is_empty() {
                if let Some(entry) = refusal_of(&band, index) {
                    refused[entry] += 1;
                }
                continue;
            }
            handled += 1;
            lines += shaped.len() as u32;
            for (line_index, line) in shaped.iter().enumerate() {
                let line_no = line_index as u32;
                runs += line.run_len;
                boxes += line.box_len;
                atomics += line.atomic_len;
                for run in band.runs(first_line(&band, index) + line_no) {
                    glyphs += run.glyph_len;
                }
            }
            let Some(old) = old_lines(engine, doc, text, block.node) else {
                no_old += 1;
                continue;
            };
            let difference = compare_one(&band, index, &old, engine);
            if difference.is_empty() {
                equal += 1;
            } else if listed.len() < MAX_LISTED {
                listed.push(format!(
                    "paragraph {index} block {} ({} lines): {}",
                    paragraph.block, paragraph.lines, difference
                ));
            }
        }
        let _ = write!(
            report,
            "\"sideBytes\":{side_bytes},\"asked\":{asked},\"handled\":{handled},\"equal\":{equal},\"lines\":{lines},\
             \"runs\":{runs},\"glyphs\":{glyphs},\"boxes\":{boxes},\"atomics\":{atomics},\"noOld\":{no_old},\
             \"refusals\":{{",
        );
        for (slot, (_, name)) in REFUSAL_NAMES.iter().enumerate() {
            if slot > 0 {
                report.push(',');
            }
            let _ = write!(report, "\"{name}\":{}", refused[slot]);
        }
        let _ = write!(
            report,
            "}},\"screen\":{screen},\"all\":{totals},\"differences\":{listed:?}",
        );
    }
}

fn refusal_of(band: &Band, paragraph: u32) -> Option<usize> {
    match band.refusal(paragraph)? {
        Refusal::None => None,
        Refusal::Missing => Some(0),
        Refusal::Content => Some(1),
        Refusal::Shape => Some(2),
        Refusal::Effect => Some(3),
        Refusal::ListItem => Some(4),
        Refusal::TableCaption => Some(5),
    }
}

fn first_line(band: &Band, paragraph: u32) -> u32 {
    band.first_line(paragraph)
}

/// The old lines of a block, with its far text made visible again when it was evicted.
fn old_lines(
    engine: &mut LayoutEngine,
    doc: &Document,
    text: &mut TextContext,
    node: wave_dom::NodeId,
) -> Option<(FragmentId, Vec<crate::fragment::LineBox>)> {
    let has_lines = |engine: &LayoutEngine, id: FragmentId| {
        engine
            .fragments
            .get(id)
            .is_some_and(|fragment| !engine.fragments.lines_for(fragment).is_empty())
    };
    let find = |engine: &LayoutEngine| {
        engine
            .fragments
            .fragments_for_node(node)
            .iter()
            .copied()
            .find(|&id| has_lines(engine, id))
    };
    if let Some(id) = find(engine) {
        let lines = engine
            .fragments
            .get(id)
            .map(|f| engine.fragments.lines_for(f).to_vec())?;
        return Some((id, lines));
    }
    let candidates: Vec<FragmentId> = engine.fragments.fragments_for_node(node).to_vec();
    for id in candidates {
        let is_evicted = engine.fragments.get(id).is_some_and(|fragment| {
            matches!(fragment.payload(), FragmentPayload::EvictedInline { .. })
        });
        if is_evicted && engine.ensure_inline_shaped(doc, text, id) {
            break;
        }
    }
    let id = find(engine)?;
    let lines = engine
        .fragments
        .get(id)
        .map(|f| engine.fragments.lines_for(f).to_vec())?;
    Some((id, lines))
}

fn compare_one(
    band: &Band,
    paragraph: u32,
    old: &(FragmentId, Vec<crate::fragment::LineBox>),
    engine: &LayoutEngine,
) -> String {
    let shaped = band.lines(paragraph);
    let old_lines = &old.1;
    if shaped.len() != old_lines.len() {
        return format!("{} lines instead of {}", shaped.len(), old_lines.len());
    }
    let base = band.first_line(paragraph);
    for (index, (line, old_line)) in shaped.iter().zip(old_lines).enumerate() {
        let line_no = base + index as u32;
        let mut want = bits(&[
            line.x,
            line.y,
            line.width,
            line.height,
            line.baseline,
            line.ascent,
            line.descent,
        ]);
        let got = bits(&[
            old_line.rect.x,
            old_line.rect.y,
            old_line.rect.width,
            old_line.rect.height,
            old_line.baseline,
            old_line.ascent,
            old_line.descent,
        ]);
        if want != got {
            return format!("line {index}: {want:?} instead of {got:?}");
        }
        want = Vec::new();
        let old_items = engine.fragments.line_items(old_line);
        let old_runs: Vec<&LineItem> = old_items
            .iter()
            .filter(|item| matches!(item, LineItem::TextRun { .. }))
            .collect();
        let runs = band.runs(line_no);
        if runs.len() != old_runs.len() {
            return format!(
                "line {index}: {} runs instead of {}",
                runs.len(),
                old_runs.len()
            );
        }
        let old_glyphs = engine.fragments.glyphs();
        for (run_index, (run, old_run)) in runs.iter().zip(old_runs).enumerate() {
            let LineItem::TextRun {
                node_id,
                generated_by,
                font_id,
                font_size_px,
                glyph_start,
                glyph_len,
                source_start,
                source_end,
                x,
                y,
                width,
                is_rtl,
                is_vertical,
            } = old_run
            else {
                continue;
            };
            if generated_by.is_some() || *is_vertical {
                return format!("line {index} run {run_index}: generated or vertical");
            }
            let got = bits(&[*x, *y, *width, *font_size_px]);
            let want = bits(&[run.x, run.y, run.width, run.font_size]);
            let same = want == got
                && run.node == *node_id
                && run.font_id == *font_id
                && run.source_start == *source_start
                && run.source_end == *source_end
                && run.is_rtl == *is_rtl;
            if !same {
                return format!(
                    "line {index} run {run_index}: node {:?} font {} {} at {:?} bytes {}..{} instead of {:?} font {} at {:?} bytes {source_start}..{source_end}",
                    run.node,
                    run.font_id,
                    run.font_size,
                    want,
                    run.source_start,
                    run.source_end,
                    node_id,
                    font_id,
                    got,
                );
            }
            let from = *glyph_start as usize;
            let to = from.saturating_add(*glyph_len as usize);
            let old_slice = old_glyphs.get(from..to).unwrap_or_default();
            let glyphs = band.glyphs(first_run(band, line_no) + run_index as u32);
            if glyphs.len() != old_slice.len() || glyphs.len() != *glyph_len as usize {
                return format!(
                    "line {index} run {run_index}: {} glyphs instead of {}",
                    glyphs.len(),
                    old_slice.len()
                );
            }
            for (glyph, old_glyph) in glyphs.iter().zip(old_slice) {
                let want = bits(&[glyph.advance, glyph.x_offset, glyph.y_offset]);
                let got = bits(&[old_glyph.advance, old_glyph.x_offset, old_glyph.y_offset]);
                if want != got
                    || glyph.glyph_id != old_glyph.glyph_id
                    || glyph.cluster != old_glyph.cluster
                {
                    return format!(
                        "line {index} run {run_index}: glyph {} cluster {} {:?} instead of {} cluster {} {:?}",
                        glyph.glyph_id, glyph.cluster, want, old_glyph.glyph_id, old_glyph.cluster, got
                    );
                }
            }
        }
        let old_atoms: Vec<&LineItem> = old_items
            .iter()
            .filter(|item| matches!(item, LineItem::AtomicBox { .. }))
            .collect();
        let atoms = band.atomics(line_no);
        if atoms.len() != old_atoms.len() {
            return format!(
                "line {index}: {} atomics instead of {}",
                atoms.len(),
                old_atoms.len()
            );
        }
        for (atom_index, (atom, old_atom)) in atoms.iter().zip(old_atoms).enumerate() {
            let LineItem::AtomicBox {
                fragment_id,
                x: old_x,
                y: old_y,
            } = old_atom
            else {
                continue;
            };
            let old_fragment = engine.fragments.get(*fragment_id);
            let old_node = old_fragment.and_then(|fragment| fragment.node_id);
            let old_rect = old_fragment.map(|fragment| {
                engine
                    .round_backup
                    .unrounded_rect(&engine.fragments, *fragment_id)
                    .unwrap_or(fragment.border_rect)
            });
            let same = atom.node == old_node && bits(&[atom.x, atom.y]) == bits(&[*old_x, *old_y]);
            let size = old_rect.is_some_and(|rect| {
                bits(&[atom.width, atom.height]) == bits(&[rect.width, rect.height])
            });
            if !same || !size {
                return format!(
                    "line {index} atomic {atom_index}: node {:?} at {:?} size {:?} instead of {:?} at {:?} size {:?}",
                    atom.node,
                    bits(&[atom.x, atom.y]),
                    bits(&[atom.width, atom.height]),
                    old_node,
                    bits(&[*old_x, *old_y]),
                    bits(&[
                        old_rect.map_or(0.0, |rect| rect.width),
                        old_rect.map_or(0.0, |rect| rect.height),
                    ]),
                );
            }
        }
        let old_boxes: Vec<&LineItem> = old_items
            .iter()
            .filter(|item| matches!(item, LineItem::InlineBoxDecoration { .. }))
            .collect();
        let boxes = band.boxes(line_no);
        if boxes.len() != old_boxes.len() {
            return format!(
                "line {index}: {} boxes instead of {}",
                boxes.len(),
                old_boxes.len()
            );
        }
        for (box_index, (rect, old_box)) in boxes.iter().zip(old_boxes).enumerate() {
            let LineItem::InlineBoxDecoration {
                node_id,
                rect: old_rect,
                before,
                cut_start,
                cut_end,
                ..
            } = old_box
            else {
                continue;
            };
            let want = bits(&[rect.x, rect.y, rect.width, rect.height]);
            let got = bits(&[old_rect.x, old_rect.y, old_rect.width, old_rect.height]);
            if want != got
                || rect.node != *node_id
                || rect.before.to_bits() != before.to_bits()
                || rect.cut_start != *cut_start
                || rect.cut_end != *cut_end
            {
                return format!(
                    "line {index} box {box_index}: node {:?} {:?} instead of {:?} {got:?}",
                    rect.node, want, node_id
                );
            }
        }
    }
    String::new()
}

fn first_run(band: &Band, line: u32) -> u32 {
    band.first_run(line)
}
