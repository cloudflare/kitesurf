// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Compares the overflow and scroll answers of `read_scroll` with `LayoutView` on the old fragments.

use std::fmt::Write as _;

use wave_dom::Document;
use wave_text::TextContext;

use super::island::{Islands, OldLayout};
use super::read::{NodeIndex, ReadStyles, RecordPiece, RecordView};
use super::read_scroll::ScrollView;
use super::record::{RECORD_ANONYMOUS, RECORD_ISLAND};
use super::styles::Styles;
use super::walk::{Records, State, Sweep};
use crate::fc::inline::LineFinder;
use crate::geometry::{PhysicalRect, PhysicalSize};
use crate::LayoutEngine;

const MAX_LISTED: usize = 12;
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

#[derive(Default)]
struct InkStats {
    asked: u32,
    answered: u32,
    equal: u32,
    larger: u32,
    smaller: u32,
    big: u32,
}

fn sticks_out(old: PhysicalRect, ours: PhysicalRect) -> bool {
    let eps = 1.0 / 64.0;
    old.x < ours.x - eps
        || old.y < ours.y - eps
        || old.x + old.width > ours.x + ours.width + eps
        || old.y + old.height > ours.y + ours.height + eps
}

fn ink_smaller(
    engine: &LayoutEngine,
    old_view: &crate::view::LayoutView<'_>,
    old_piece: crate::view::Piece,
    ours: PhysicalRect,
) -> bool {
    let Some(root) = old_view.piece_id(old_piece) else {
        return false;
    };
    let Some(origin) = old_view.absolute_layout_rect(old_piece) else {
        return false;
    };
    let our_abs = PhysicalRect {
        x: origin.x + ours.x,
        y: origin.y + ours.y,
        width: ours.width,
        height: ours.height,
    };
    let tree = engine.fragments();
    let mut stack = vec![(root, origin.x, origin.y)];
    while let Some((id, abs_x, abs_y)) = stack.pop() {
        let Some(fragment) = tree.get(id) else {
            continue;
        };
        let has_lines = matches!(
            fragment.payload(),
            crate::fragment::FragmentPayload::LineRange { .. }
                | crate::fragment::FragmentPayload::EvictedInline { .. }
        );
        let old_abs = if has_lines {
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
        if (fragment.node_id.is_some() || has_lines)
            && old_abs.width > 0.0
            && old_abs.height > 0.0
            && sticks_out(old_abs, our_abs)
        {
            return true;
        }
        let mut child = fragment.first_child;
        while let Some(child_id) = child {
            let Some(c) = tree.get(child_id) else {
                break;
            };
            stack.push((child_id, abs_x + c.border_rect.x, abs_y + c.border_rect.y));
            child = c.next_sibling;
        }
    }
    false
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
        let old = OldLayout {
            boxes: &engine.boxes,
            fragments: &engine.fragments,
            backup: &engine.round_backup,
        };
        let mut islands = Islands::record(old);
        let (mut records, mut state) = (Records::default(), State::default());
        let (mut styles, mut finder) = (Styles::new(doc), LineFinder::new(text));
        Sweep::new(
            doc,
            &mut styles,
            &mut finder,
            &mut islands,
            &mut records,
            &mut state,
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
    let mut ink_stats = InkStats::default();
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
        let smaller = ours.is_some_and(|ours| ink_smaller(engine, &old_view, old_piece, ours));
        let mut bigger = 0.0f32;
        if let Some(ours) = ours {
            ink_stats.answered += 1;
            if smaller {
                ink_stats.smaller += 1;
            } else if let Some(expected) = expected {
                if bits_rect(ours) == bits_rect(expected) {
                    ink_stats.equal += 1;
                } else {
                    ink_stats.larger += 1;
                    bigger = (ours.x - expected.x)
                        .max(ours.y - expected.y)
                        .max((ours.x + ours.width) - (expected.x + expected.width))
                        .max((ours.y + ours.height) - (expected.y + expected.height));
                    if bigger > 32.0 {
                        ink_stats.big += 1;
                    }
                }
            }
        }
        let ok = match (ours, expected) {
            (Some(ours), Some(expected)) => !smaller && bits_rect(ours) == bits_rect(expected),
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
            (Some(ours), Some(expected)) => bits_size(ours) == bits_size(expected),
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
    let mut report = String::from("{");
    let _ = write!(
        report,
        "\"records\":{},\"own\":{},\"questions\":",
        records.blocks.len(),
        own.len()
    );
    report.push_str(&tallies.json());
    let _ = write!(
        report,
        ",\"ink_stats\":{{\"asked\":{},\"answered\":{},\"equal\":{},\"larger\":{},\"smaller\":{},\"big\":{}}}",
        ink_stats.asked,
        ink_stats.answered,
        ink_stats.equal,
        ink_stats.larger,
        ink_stats.smaller,
        ink_stats.big
    );
    report.push('}');
    report
}
