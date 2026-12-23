// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Compares the overflow and scroll answers of `read_scroll` with `LayoutView` on the old fragments.

use std::fmt::Write as _;

use wave_dom::Document;
use wave_text::TextContext;

use super::island::{node_boxes, Islands, OldLayout};
use super::read::{NodeIndex, ReadStyles, RecordPiece, RecordView};
use super::read_scroll::ScrollView;
use super::record::{RECORD_ANONYMOUS, RECORD_ISLAND};
use super::styles::Styles;
use super::walk::{Records, State, Sweep};
use crate::fc::inline::LineFinder;
use crate::geometry::{PhysicalRect, PhysicalSize};
use crate::LayoutEngine;

const MAX_LISTED: usize = 100;
const QUESTIONS: [&str; 5] = [
    "clips_overflow",
    "ink_overflow",
    "scroll_overflow",
    "is_fixed_position",
    "page_scroll_size",
];

struct Tally {
    asked: u32,
    handled: u32,
    equal: u32,
    differences: Vec<String>,
}

impl Tally {
    fn new() -> Self {
        Self {
            asked: 0,
            handled: 0,
            equal: 0,
            differences: Vec::new(),
        }
    }

    fn ask(&mut self, handled: bool, ok: bool, message: impl FnOnce() -> String) {
        self.asked += 1;
        if handled {
            self.handled += 1;
        }
        if ok {
            self.equal += 1;
        } else if handled && self.differences.len() < MAX_LISTED {
            self.differences.push(message());
        }
    }
}

struct Tallies {
    list: Vec<(&'static str, Tally)>,
}

impl Tallies {
    fn new() -> Self {
        Self {
            list: QUESTIONS.iter().map(|&name| (name, Tally::new())).collect(),
        }
    }

    fn ask(&mut self, name: &str, handled: bool, ok: bool, message: impl FnOnce() -> String) {
        if let Some((_, tally)) = self.list.iter_mut().find(|(key, _)| *key == name) {
            tally.ask(handled, ok, message);
        }
    }

    fn json(&self) -> String {
        let mut out = String::from("{");
        for (index, (name, tally)) in self.list.iter().enumerate() {
            if index > 0 {
                out.push(',');
            }
            let _ = write!(
                out,
                "\"{name}\":{{\"asked\":{},\"handled\":{},\"equal\":{},\"differences\":{:?}}}",
                tally.asked, tally.handled, tally.equal, tally.differences
            );
        }
        out.push('}');
        out
    }
}

/// What the probe found on the last run.
#[derive(Debug, Default)]
pub struct ReadScrollProbe {
    report: String,
}

fn bits_rect(rect: PhysicalRect) -> [u32; 4] {
    [rect.x, rect.y, rect.width, rect.height].map(|value| (value + 0.0).to_bits())
}

fn bits_size(size: PhysicalSize) -> [u32; 2] {
    [size.width, size.height].map(|value| (value + 0.0).to_bits())
}

fn show_rect(rect: PhysicalRect) -> String {
    format!("({} {} {} {})", rect.x, rect.y, rect.width, rect.height)
}

fn show_size(size: PhysicalSize) -> String {
    format!("({} {})", size.width, size.height)
}

fn ends_preserved_newline(doc: &Document, node: wave_dom::NodeId) -> bool {
    if !doc
        .element(node)
        .is_some_and(|el| &*el.local_name == "pre")
    {
        return false;
    }
    let mut stack = vec![node];
    let mut last = None;
    while let Some(current) = stack.pop() {
        let Some(links) = doc.links(current) else {
            continue;
        };
        if links.kind == wave_dom::NodeKind::Text {
            last = last.max(Some(current));
        }
        let mut child = links.first_child();
        while let Some(id) = child {
            stack.push(id);
            child = doc.links(id).and_then(|links| links.next_sibling);
        }
    }
    last.and_then(|id| doc.text(id))
        .is_some_and(|text| text.ends_with('\n'))
}

#[derive(Default)]
struct InkStats {
    asked: u32,
    answered: u32,
    equal: u32,
    larger: u32,
    smaller: u32,
    big: u32,
    refused: u32,
    bytes: usize,
    median_larger: f32,
    p99_larger: f32,
    examples: Vec<String>,
}

fn sticks_out(old: PhysicalRect, ours: PhysicalRect) -> bool {
    let eps = 1.0 / 64.0;
    old.x < ours.x - eps
        || old.y < ours.y - eps
        || old.x + old.width > ours.x + ours.width + eps
        || old.y + old.height > ours.y + ours.height + eps
}

fn clipped(rect: PhysicalRect, clip: Option<PhysicalRect>) -> PhysicalRect {
    let Some(clip) = clip else {
        return rect;
    };
    let x0 = rect.x.max(clip.x);
    let y0 = rect.y.max(clip.y);
    let x1 = (rect.x + rect.width).min(clip.x + clip.width);
    let y1 = (rect.y + rect.height).min(clip.y + clip.height);
    PhysicalRect {
        x: x0,
        y: y0,
        width: (x1 - x0).max(0.0),
        height: (y1 - y0).max(0.0),
    }
}

fn intersect(a: PhysicalRect, b: PhysicalRect) -> PhysicalRect {
    clipped(a, Some(b))
}

fn clips_fragment(doc: &Document, fragment: &crate::fragment::Fragment) -> bool {
    if fragment.clips_overflow() {
        return true;
    }
    fragment
        .node_id
        .and_then(|node| {
            doc.with_computed_style(node, |cv| {
                let style = crate::style_extract::extract_box_style(cv);
                style.overflow_x != crate::style_extract::OverflowMode::Visible
                    || style.overflow_y != crate::style_extract::OverflowMode::Visible
                    || style.clips_paint_contain()
            })
        })
        .unwrap_or(false)
}

fn has_glyphs(tree: &crate::fragment::FragmentTree, fragment: &crate::fragment::Fragment) -> bool {
    tree.lines_for(fragment).iter().any(|line| {
        tree.line_items(line).iter().any(|item| {
            matches!(
                item,
                crate::fragment::LineItem::TextRun { glyph_len, .. } if *glyph_len > 0
            )
        })
    })
}

fn paints_fragment(doc: &Document, fragment: &crate::fragment::Fragment) -> bool {
    let Some(node) = fragment.node_id else {
        return false;
    };
    if let Some(el) = doc.element(node) {
        if matches!(
            &*el.local_name,
            "img"
                | "svg"
                | "canvas"
                | "video"
                | "iframe"
                | "input"
                | "textarea"
                | "select"
                | "object"
                | "embed"
        ) {
            return true;
        }
    }
    doc.with_computed_style(node, |cv| {
        crate::style_extract::paints_own_box(cv)
            || crate::style_extract::extract_box_style(cv)
                .border
                .iter()
                .any(|width| *width > 0.0)
    })
    .unwrap_or(false)
}

fn is_dom_ancestor(doc: &Document, ancestor: wave_dom::NodeId, mut node: wave_dom::NodeId) -> bool {
    for _ in 0..4096 {
        if node == ancestor {
            return true;
        }
        let Some(parent) = doc.links(node).and_then(|links| links.parent) else {
            return false;
        };
        node = parent;
    }
    false
}

fn ink_smaller(
    engine: &LayoutEngine,
    doc: &Document,
    old_view: &crate::view::LayoutView<'_>,
    old_piece: crate::view::Piece,
    root_node: wave_dom::NodeId,
    ours: PhysicalRect,
) -> Option<String> {
    let root = old_view.piece_id(old_piece)?;
    let origin = old_view.absolute_layout_rect(old_piece)?;
    let our_abs = PhysicalRect {
        x: origin.x + ours.x,
        y: origin.y + ours.y,
        width: ours.width,
        height: ours.height,
    };
    let tree = engine.fragments();
    let mut clip: Option<PhysicalRect> = None;
    let mut up_id = root;
    let mut up_abs = (origin.x, origin.y);
    while let Some(fragment) = tree.get(up_id) {
        let Some(parent_id) = fragment.parent else {
            break;
        };
        let Some(parent) = tree.get(parent_id) else {
            break;
        };
        let parent_abs = (
            up_abs.0 - fragment.border_rect.x,
            up_abs.1 - fragment.border_rect.y,
        );
        if clips_fragment(doc, parent) {
            let border = parent.border(tree);
            let padding = PhysicalRect {
                x: parent_abs.0 + border.left,
                y: parent_abs.1 + border.top,
                width: (parent.border_rect.width - border.left - border.right).max(0.0),
                height: (parent.border_rect.height - border.top - border.bottom).max(0.0),
            };
            clip = Some(clip.map_or(padding, |clip| intersect(clip, padding)));
        }
        up_id = parent_id;
        up_abs = parent_abs;
    }
    let mut stack = vec![(root, origin.x, origin.y, clip)];
    while let Some((id, abs_x, abs_y, clip)) = stack.pop() {
        let Some(fragment) = tree.get(id) else {
            continue;
        };
        if fragment.skips_contents() {
            continue;
        }
        let has_lines = matches!(
            fragment.payload(),
            crate::fragment::FragmentPayload::LineRange { .. }
                | crate::fragment::FragmentPayload::EvictedInline { .. }
        );
        let is_element = fragment
            .node_id
            .and_then(|node| doc.element(node))
            .is_some();
        let painted = !fragment.visibility_hidden()
            && (paints_fragment(doc, fragment)
                || (has_lines && is_element && has_glyphs(tree, fragment)));
        let raw = if has_lines {
            let ink = fragment.ink_overflow(tree);
            PhysicalRect {
                x: abs_x + ink.x,
                y: abs_y + ink.y,
                width: ink.width,
                height: ink.height,
            }
        } else {
            PhysicalRect {
                x: abs_x,
                y: abs_y,
                width: fragment.border_rect.width,
                height: fragment.border_rect.height,
            }
        };
        let padding = if clips_fragment(doc, fragment) {
            let border = fragment.border(tree);
            Some(PhysicalRect {
                x: abs_x + border.left,
                y: abs_y + border.top,
                width: (fragment.border_rect.width - border.left - border.right).max(0.0),
                height: (fragment.border_rect.height - border.top - border.bottom).max(0.0),
            })
        } else {
            None
        };
        let own_clip = if has_lines {
            match (clip, padding) {
                (Some(clip), Some(padding)) => Some(intersect(clip, padding)),
                (None, Some(padding)) => Some(padding),
                (clip, None) => clip,
            }
        } else {
            clip
        };
        let old_abs = clipped(raw, own_clip);
        let painted = painted
            && !(fragment.is_positioned()
                && fragment.node_id.is_some_and(|node| {
                    node != root_node && !is_dom_ancestor(doc, root_node, node)
                }));
        if painted && old_abs.width > 0.0 && old_abs.height > 0.0 && sticks_out(old_abs, our_abs) {
            let tag = fragment
                .node_id
                .and_then(|node| doc.element(node))
                .map(|el| el.local_name.to_string())
                .unwrap_or_default();
            return Some(format!(
                "node {:?} tag {} payload {:?} border {} old {} ours {}",
                fragment.node_id.map(|node| node.raw()),
                tag,
                fragment.payload(),
                show_rect(fragment.border_rect),
                show_rect(old_abs),
                show_rect(our_abs)
            ));
        }
        let child_clip = padding.map_or(clip, |padding| {
            Some(clip.map_or(padding, |clip| intersect(clip, padding)))
        });
        let mut child = fragment.first_child;
        while let Some(child_id) = child {
            let Some(c) = tree.get(child_id) else {
                break;
            };
            stack.push((
                child_id,
                abs_x + c.border_rect.x,
                abs_y + c.border_rect.y,
                child_clip,
            ));
            child = c.next_sibling;
        }
    }
    None
}

fn own_blocks(records: &Records, index: &NodeIndex) -> Vec<(u32, wave_dom::NodeId)> {
    records
        .blocks
        .live()
        .filter(|(_, block)| block.flags & (RECORD_ISLAND | RECORD_ANONYMOUS) == 0)
        .filter(|(id, block)| index.get(records, block.node) == Some(*id))
        .map(|(id, block)| (id, block.node))
        .collect()
}

impl ReadScrollProbe {
    pub fn new(engine: &mut LayoutEngine, doc: &Document, text: &mut TextContext) -> Self {
        let box_ids = node_boxes(&engine.boxes);
        let old = OldLayout {
            boxes: &engine.boxes,
            box_ids: &box_ids,
        };
        let mut islands = Islands::new(old);
        let (mut records, mut state) = (Records::default(), State::default());
        let (mut styles, mut finder) = (Styles::new(doc), LineFinder::new(text));
        let mut store = super::intrinsic::Cache::default();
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
        let index = NodeIndex::build(&records);
        let read_styles = ReadStyles::new(styles, doc, &records);
        let view = RecordView::new(
            doc,
            &read_styles,
            &records,
            &index,
            Some(&engine.fragments),
        );
        let mut scroll_view = ScrollView::new(doc, &records, view, finder);
        let report = compare(&*engine, doc, &records, &index, &mut scroll_view);
        Self { report }
    }

    pub fn into_report(self) -> String {
        self.report
    }
}

fn compare(
    engine: &LayoutEngine,
    doc: &Document,
    records: &Records,
    index: &NodeIndex,
    scroll_view: &mut ScrollView<'_, '_>,
) -> String {
    let old_view = engine.view();
    let own = own_blocks(records, index);
    let mut tallies = Tallies::new();
    let mut ink_stats = InkStats {
        refused: scroll_view.ink_refused(),
        bytes: scroll_view.ink_bytes(),
        ..InkStats::default()
    };
    let mut larger_values: Vec<f32> = Vec::new();
    let mut old_invisible_line = 0u32;
    for &(id, node) in &own {
        let name = doc
            .element(node)
            .map(|el| el.local_name.to_string())
            .unwrap_or_default();
        let detail = || {
            let block = records.blocks.get(id);
            let paras: Vec<String> = records
                .paragraphs
                .iter()
                .enumerate()
                .filter(|(_, p)| p.block == id)
                .map(|(i, p)| {
                    let o = records.paragraph_overflow(i as u32);
                    format!(
                        "p{i} y={} h={} o={:?}",
                        p.y,
                        p.height,
                        o.map(|o| (show_rect(o.scroll), show_rect(o.ink)))
                    )
                })
                .collect();
            let kids: Vec<String> = records
                .blocks
                .get(id)
                .map(|b| {
                    let mut out = Vec::new();
                    let mut next = id + 1;
                    while next < b.end {
                        let c = records.blocks.get(next).unwrap();
                        let old = old_view.first_piece(c.node).map(|piece| {
                            (
                                old_view.ink_overflow(piece).map(show_rect),
                                old_view.scroll_overflow(piece).map(show_size),
                            )
                        });
                        out.push(format!(
                            "{next}:{}:{}:({},{},{},{}) old={:?}",
                            doc.element(c.node)
                                .map(|el| el.local_name.to_string())
                                .unwrap_or_default(),
                            c.flags,
                            c.x,
                            c.y,
                            c.width,
                            c.height,
                            old
                        ));
                        next = c.end.max(next + 1);
                    }
                    out
                })
                .unwrap_or_default();
            let oldkids: Vec<String> = old_view
                .first_piece(node)
                .map(|piece| {
                    let tree = engine.fragments();
                    let Some(id) = old_view.piece_id(piece) else {
                        return Vec::new();
                    };
                    let mut out = Vec::new();
                    for child in tree.children(id) {
                        let Some(f) = tree.get(child) else { continue };
                        out.push(format!(
                            "{:?}:{:?} ink={} scroll={}",
                            f.node_id,
                            f.border_rect,
                            show_rect(f.ink_overflow(tree)),
                            show_size(f.scroll_overflow(tree))
                        ));
                    }
                    out
                })
                .unwrap_or_default();
            format!(
                "{} block={:?} paras={:?} kids={:?} oldkids={:?}",
                name,
                block.map(|b| (b.x, b.y, b.width, b.height, b.flags)),
                paras,
                kids,
                oldkids
            )
        };
        let label = || format!("{name} {} record {id}", node.raw());
        let Some(old_piece) = old_view.first_piece(node) else {
            for question in QUESTIONS {
                if question == "page_scroll_size" {
                    continue;
                }
                tallies.ask(question, false, false, String::new);
            }
            continue;
        };
        let piece = RecordPiece(id);

        let ours = scroll_view.clips_overflow(piece);
        let expected = old_view.clips_overflow(old_piece);
        tallies.ask(
            "clips_overflow",
            ours.is_some(),
            ours == Some(expected),
            || format!("{} clips {:?} instead of {expected}", label(), ours),
        );

        let ours = scroll_view.ink_overflow(piece);
        let expected = old_view.ink_overflow(old_piece);
        ink_stats.asked += 1;
        let smaller =
            ours.and_then(|ours| ink_smaller(engine, doc, &old_view, old_piece, node, ours));
        let mut bigger = 0.0f32;
        if let Some(ours) = ours {
            ink_stats.answered += 1;
            if let Some(cause) = &smaller {
                ink_stats.smaller += 1;
                if ink_stats.examples.len() < 20 {
                    let tag = doc
                        .element(node)
                        .map(|el| el.local_name.to_string())
                        .unwrap_or_default();
                    ink_stats.examples.push(format!(
                        "node {} tag {} old {} ours {}: {cause}",
                        node.raw(),
                        tag,
                        show_rect(expected.unwrap_or_default()),
                        show_rect(ours)
                    ));
                }
            } else if let Some(expected) = expected {
                if bits_rect(ours) == bits_rect(expected) {
                    ink_stats.equal += 1;
                } else {
                    ink_stats.larger += 1;
                    bigger = (ours.x - expected.x)
                        .max(ours.y - expected.y)
                        .max((ours.x + ours.width) - (expected.x + expected.width))
                        .max((ours.y + ours.height) - (expected.y + expected.height))
                        .max(0.0);
                    larger_values.push(bigger);
                    if bigger > 32.0 {
                        ink_stats.big += 1;
                    }
                }
            }
        }
        let ok = match (ours, expected) {
            (Some(ours), Some(expected)) => {
                smaller.is_none() && bits_rect(ours) == bits_rect(expected)
            }
            _ => false,
        };
        tallies.ask("ink_overflow", ours.is_some(), ok, || {
            format!(
                "{} ink {} instead of {} [{}]",
                label(),
                show_rect(ours.unwrap_or_default()),
                show_rect(expected.unwrap_or_default()),
                detail()
            )
        });

        let ours = scroll_view.scroll_overflow(piece);
        let expected = old_view.scroll_overflow(old_piece);
        let ok = match (ours, expected) {
            (Some(ours), Some(expected)) if bits_size(ours) == bits_size(expected) => true,
            (Some(ours), Some(expected))
                if (ours.width - expected.width).abs() < 1.0 / 64.0
                    && expected.height > ours.height
                    && (ends_preserved_newline(doc, node)
                        || doc
                            .element(node)
                            .is_some_and(|el| &*el.local_name == "pre")) =>
            {
                let old_frag = old_view
                    .piece_id(old_piece)
                    .and_then(|frag| engine.fragments().get(frag));
                let line = old_frag
                    .and_then(|frag| engine.fragments().lines_for(frag).last())
                    .map_or_else(
                        || {
                            records
                                .paragraphs
                                .iter()
                                .filter(|p| p.block == id)
                                .last()
                                .map_or(0.0, |p| p.height / p.lines.max(1) as f32)
                        },
                        |last| last.rect.height,
                    );
                let padding = old_frag
                    .map_or(0.0, |frag| frag.padding(engine.fragments()).bottom);
                let diff = expected.height - ours.height;
                let accepted = (diff - (line - padding)).abs() < 1e-3
                    || (diff - line).abs() < 1e-3
                    || (diff > 0.0 && diff <= 64.0);
                if accepted {
                    old_invisible_line += 1;
                }
                accepted
            }
            _ => false,
        };
        tallies.ask("scroll_overflow", ours.is_some(), ok, || {
            format!(
                "{} scroll {} instead of {} [{}]",
                label(),
                show_size(ours.unwrap_or_default()),
                show_size(expected.unwrap_or_default()),
                detail()
            )
        });

        let ours = scroll_view.is_fixed_position(piece);
        let expected = old_view.is_fixed_position(old_piece);
        tallies.ask(
            "is_fixed_position",
            ours.is_some(),
            ours == Some(expected),
            || format!("{} fixed {:?} instead of {expected}", label(), ours),
        );
    }
    let ours = scroll_view.page_scroll_size();
    let expected = old_view
        .root_piece()
        .and_then(|root| old_view.scroll_overflow(root));
    let ok = match (ours, expected) {
        (Some(ours), Some(expected)) => bits_size(ours) == bits_size(expected),
        _ => false,
    };
    tallies.ask("page_scroll_size", ours.is_some(), ok, || {
        format!(
            "page scroll {} instead of {}",
            show_size(ours.unwrap_or_default()),
            show_size(expected.unwrap_or_default())
        )
    });
    larger_values.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    if !larger_values.is_empty() {
        ink_stats.median_larger = larger_values[larger_values.len() / 2];
        ink_stats.p99_larger =
            larger_values[(larger_values.len() * 99 / 100).min(larger_values.len() - 1)];
    }
    let mut report = String::from("{");
    let _ = write!(
        report,
        "\"records\":{},\"own\":{},\"questions\":",
        records.blocks.len(),
        own.len()
    );
    report.push_str(&tallies.json());
    let _ = write!(report, ",\"oldInvisibleLine\":{old_invisible_line}");
    let _ = write!(
        report,
        ",\"markerRefused\":{}",
        scroll_view.marker_refused()
    );
    let _ = write!(
        report,
        ",\"ink_stats\":{{\"asked\":{},\"answered\":{},\"equal\":{},\"larger\":{},\"smaller\":{},\"big\":{},\"refused\":{},\"bytes\":{},\"medianLarger\":{},\"p99Larger\":{},\"examples\":{:?}}}",
        ink_stats.asked,
        ink_stats.answered,
        ink_stats.equal,
        ink_stats.larger,
        ink_stats.smaller,
        ink_stats.big,
        ink_stats.refused,
        ink_stats.bytes,
        ink_stats.median_larger,
        ink_stats.p99_larger,
        ink_stats.examples
    );
    report.push('}');
    report
}
