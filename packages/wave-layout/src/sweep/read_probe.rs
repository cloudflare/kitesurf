// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Compares the answers of `read` from the sweep's records with `LayoutView` on the old fragments.

use std::collections::HashMap;
use std::fmt::Write as _;

use wave_dom::{Document, NodeId};
use wave_text::TextContext;

use super::island::{node_boxes, Islands, OldLayout};
use super::probe::OldPage;
use super::read::{NodeIndex, ReadStyles, RecordPiece, RecordView};
use super::record::{RECORD_ANONYMOUS, RECORD_ISLAND};
use super::styles::Styles;
use super::walk::{Records, State, Sweep};
use crate::fc::inline::LineFinder;
use crate::geometry::{PhysicalEdges, PhysicalPoint, PhysicalRect};
use crate::LayoutEngine;

const MAX_LISTED: usize = 5;
const QUESTIONS: [&str; 15] = [
    "first_piece",
    "node",
    "parent",
    "children",
    "border_box_exact",
    "border_box",
    "edges",
    "margin",
    "padding_box",
    "content_box",
    "doc_position",
    "absolute_layout_rect",
    "baselines",
    "node_y_ranges",
    "pieces_in",
];

struct Tally {
    asked: u32,
    equal: u32,
    differences: Vec<String>,
}

impl Tally {
    fn new() -> Self {
        Self {
            asked: 0,
            equal: 0,
            differences: Vec::new(),
        }
    }

    fn ask(&mut self, ok: bool, message: impl FnOnce() -> String) {
        self.asked += 1;
        if ok {
            self.equal += 1;
        } else if self.differences.len() < MAX_LISTED {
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

    fn ask(&mut self, name: &str, ok: bool, message: impl FnOnce() -> String) {
        if let Some((_, tally)) = self.list.iter_mut().find(|(key, _)| *key == name) {
            tally.ask(ok, message);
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
                "\"{name}\":{{\"asked\":{},\"equal\":{},\"differences\":{:?}}}",
                tally.asked, tally.equal, tally.differences
            );
        }
        out.push('}');
        out
    }
}

/// What the probe found on the last run.
#[derive(Debug, Default)]
pub struct ReadProbe {
    report: String,
}

fn near(a: f32, b: f32) -> bool {
    a.is_finite() && b.is_finite() && (a - b).abs() <= 1.0 / 64.0
}

fn close_rect(a: PhysicalRect, b: PhysicalRect) -> bool {
    near(a.x, b.x) && near(a.y, b.y) && near(a.width, b.width) && near(a.height, b.height)
}

fn bits_rect(rect: PhysicalRect) -> [u32; 4] {
    [rect.x, rect.y, rect.width, rect.height].map(|value| (value + 0.0).to_bits())
}

fn rect_equal(a: PhysicalRect, b: PhysicalRect, tiny: bool) -> bool {
    bits_rect(a) == bits_rect(b) || (tiny && close_rect(a, b))
}

fn edges_equal(a: PhysicalEdges, b: PhysicalEdges, tiny: bool) -> bool {
    let bits = |edges: PhysicalEdges| {
        [edges.top, edges.right, edges.bottom, edges.left].map(|value| (value + 0.0).to_bits())
    };
    bits(a) == bits(b)
        || (tiny
            && near(a.top, b.top)
            && near(a.right, b.right)
            && near(a.bottom, b.bottom)
            && near(a.left, b.left))
}

fn opt_baseline_equal(a: Option<f32>, b: Option<f32>, tiny: bool) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => (a + 0.0).to_bits() == (b + 0.0).to_bits() || (tiny && near(a, b)),
        _ => false,
    }
}

fn point_equal(a: PhysicalPoint, b: PhysicalPoint, tiny: bool) -> bool {
    let bits = |point: PhysicalPoint| [point.x, point.y].map(|value| (value + 0.0).to_bits());
    bits(a) == bits(b) || (tiny && near(a.x, b.x) && near(a.y, b.y))
}

fn intersects(a: PhysicalRect, b: PhysicalRect) -> bool {
    a.x < b.x + b.width && b.x < a.x + a.width && a.y < b.y + b.height && b.y < a.y + a.height
}

fn show_rect(rect: PhysicalRect) -> String {
    format!("({} {} {} {})", rect.x, rect.y, rect.width, rect.height)
}

fn own_blocks(records: &Records, index: &NodeIndex) -> Vec<(u32, NodeId)> {
    let positioned: std::collections::HashSet<NodeId> = records
        .positioned
        .iter()
        .map(|record| record.node)
        .collect();
    records
        .blocks
        .live()
        .filter(|(_, block)| block.flags & (RECORD_ISLAND | RECORD_ANONYMOUS) == 0)
        .filter(|(_, block)| !positioned.contains(&block.node))
        .filter(|(id, block)| index.get(records, block.node) == Some(*id))
        .map(|(id, block)| (id, block.node))
        .collect()
}

impl ReadProbe {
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
        let index = NodeIndex::build(&records);
        let read_styles = ReadStyles::new(styles, doc, &records);
        let view = RecordView::new(doc, &read_styles, &records, &index, None);
        let page = OldPage {
            boxes: &engine.boxes,
            fragments: &engine.fragments,
            backup: &engine.round_backup,
        };
        let report = compare(engine, doc, &page, &records, &index, &view);
        Self { report }
    }

    /// The comparison as JSON.
    pub fn report(&self) -> &str {
        &self.report
    }

    pub fn into_report(self) -> String {
        self.report
    }
}

fn compare(
    engine: &LayoutEngine,
    doc: &Document,
    old: &OldPage,
    records: &Records,
    index: &NodeIndex,
    view: &RecordView<'_>,
) -> String {
    let old_view = engine.view();
    let own = own_blocks(records, index);
    let mut tallies = Tallies::new();
    let mut page_height = 0.0f32;
    for &(_, node) in &own {
        let Some(old_piece) = old_view.first_piece(node) else {
            continue;
        };
        if let Some(rect) = old_view.absolute_layout_rect(old_piece) {
            page_height = page_height.max(rect.y + rect.height);
        }
    }
    if !page_height.is_finite() || page_height <= 0.0 {
        page_height = 800.0;
    }
    let width = doc.viewport().width.max(1.0);
    let screens = [
        PhysicalRect {
            x: 0.0,
            y: 0.0,
            width,
            height: 800.0,
        },
        PhysicalRect {
            x: 0.0,
            y: ((page_height - 800.0) * 0.5).max(0.0),
            width,
            height: 800.0,
        },
        PhysicalRect {
            x: 0.0,
            y: (page_height - 800.0).max(0.0),
            width,
            height: 800.0,
        },
    ];
    let mut sets: Vec<Vec<u32>> = Vec::new();
    let mut visited = [0u32; 3];
    for (slot, screen) in screens.iter().enumerate() {
        let pieces = view.pieces_in(*screen);
        let (_, count) = view.pieces_in_visited(*screen);
        let mut ids: Vec<u32> = pieces.into_iter().map(|piece| piece.0).collect();
        ids.sort_unstable();
        sets.push(ids);
        visited[slot] = count;
    }
    let mut ranges: HashMap<NodeId, Vec<(f32, f32)>> = HashMap::new();
    for (node, y0, y1) in view.node_y_ranges() {
        ranges.entry(node).or_default().push((y0, y1));
    }
    for &(id, node) in &own {
        let piece = RecordPiece(id);
        let old_piece = old_view.first_piece(node);
        let old_frag = old.fragments.fragments_for_node(node).first().copied();
        let Some(old_piece) = old_piece else {
            for name in QUESTIONS {
                tallies.ask(name, false, || {
                    format!("record {id} node {} has no old piece", node.raw())
                });
            }
            continue;
        };
        let old_exact = old_frag.and_then(|frag| old.exact_rect(frag));
        let our_exact = view.border_box_exact(piece);
        let our_baselines = view.baselines(piece).unwrap_or((None, None));
        let old_frag_ref = old_frag.and_then(|frag| old.fragments.get(frag));
        let old_first = old_frag_ref.and_then(|fragment| fragment.first_baseline());
        let old_last = old_frag_ref.and_then(|fragment| fragment.last_baseline());
        let page_y = view.origin(piece).map_or(0.0, |origin| origin.exact.1);
        let close_own = old_exact
            .is_some_and(|exact| our_exact.is_some_and(|ours| close_rect(ours, exact)))
            || (close_baseline(our_baselines.0, old_first)
                && close_baseline(our_baselines.1, old_last));
        let tiny = page_y > 65_536.0 && close_own;
        let name = doc
            .element(node)
            .map(|el| el.local_name.to_string())
            .unwrap_or_default();
        let label = || format!("{name} {} record {id}", node.raw());

        let our_first = view.first_piece(node);
        let first_ok = our_first == Some(piece)
            && view.node(piece) == old_view.node(old_piece)
            && match (view.border_box_exact(piece), old_exact) {
                (Some(ours), Some(expected)) => rect_equal(ours, expected, tiny),
                (None, None) => true,
                _ => false,
            };
        tallies.ask("first_piece", first_ok, || {
            format!(
                "{} first piece {:?} instead of node {:?}",
                label(),
                our_first.map(|p| p.0),
                old_view.node(old_piece).map(NodeId::raw)
            )
        });

        let node_ok = view.node(piece) == old_view.node(old_piece);
        tallies.ask("node", node_ok, || {
            format!(
                "{} node {:?} instead of {:?}",
                label(),
                view.node(piece).map(NodeId::raw),
                old_view.node(old_piece).map(NodeId::raw)
            )
        });

        let our_parent = view.parent(piece);
        let old_parent =
            std::iter::successors(old_view.parent(old_piece), |&piece| old_view.parent(piece))
                .find(|&piece| old_view.node(piece).is_some());
        let parent_ok = match (our_parent, old_parent) {
            (None, None) => true,
            (Some(ours), Some(theirs)) => {
                view.node(ours) == old_view.node(theirs)
                    && match (view.border_box(ours), old_view.border_box(theirs)) {
                        (Some(ours), Some(theirs)) => rect_equal(ours.0, theirs.0, tiny),
                        _ => false,
                    }
            }
            _ => false,
        };
        tallies.ask("parent", parent_ok, || {
            format!(
                "{} parent {:?} instead of {:?}",
                label(),
                our_parent.map(|p| p.0),
                old_view.node(old_piece).map(NodeId::raw)
            )
        });

        let our_children: Vec<RecordPiece> = view.children(piece).collect();
        let old_children: Vec<_> = old_view.children(old_piece).collect();
        let children_ok = our_children.len() == old_children.len()
            && our_children
                .iter()
                .zip(&old_children)
                .all(|(ours, theirs)| {
                    view.node(*ours) == old_view.node(*theirs)
                        && match (view.border_box(*ours), old_view.border_box(*theirs)) {
                            (Some(ours), Some(theirs)) => rect_equal(ours.0, theirs.0, tiny),
                            _ => false,
                        }
                });
        tallies.ask("children", children_ok, || {
            format!(
                "{} {} children instead of {}",
                label(),
                our_children.len(),
                old_children.len()
            )
        });

        let exact_ok = match (our_exact, old_exact) {
            (Some(ours), Some(expected)) => rect_equal(ours, expected, tiny),
            (None, None) => true,
            _ => false,
        };
        tallies.ask("border_box_exact", exact_ok, || {
            format!(
                "{} exact {} instead of {}",
                label(),
                show_rect(our_exact.unwrap_or_default()),
                show_rect(old_exact.unwrap_or_default())
            )
        });

        let our_box = view.border_box(piece).map(|rounded| rounded.0);
        let old_box = old_view.border_box(old_piece).map(|rounded| rounded.0);
        let box_ok = match (our_box, old_box) {
            (Some(ours), Some(theirs)) => rect_equal(ours, theirs, tiny),
            _ => false,
        };
        tallies.ask("border_box", box_ok, || {
            format!(
                "{} border {} instead of {}",
                label(),
                show_rect(our_box.unwrap_or_default()),
                show_rect(old_box.unwrap_or_default())
            )
        });

        let our_edges = view.edges(piece);
        let old_edges = old_view.edges(old_piece);
        let edges_ok = match (our_edges, old_edges) {
            (Some(ours), Some(theirs)) => {
                edges_equal(ours.border, theirs.border, tiny)
                    && edges_equal(ours.padding, theirs.padding, tiny)
            }
            _ => false,
        };
        tallies.ask("edges", edges_ok, || {
            let show = |edges: Option<crate::view::Edges>| match edges {
                Some(edges) => format!(
                    "border {} padding {}",
                    show_edges(edges.border),
                    show_edges(edges.padding)
                ),
                None => "none".to_string(),
            };
            format!(
                "{} edges {} instead of {}",
                label(),
                show(our_edges),
                show(old_edges)
            )
        });

        let our_margin = view.margin(piece);
        let old_margin = old_view.margin(old_piece);
        let margin_ok = match (our_margin, old_margin) {
            (Some(ours), Some(theirs)) => edges_equal(ours, theirs, tiny),
            _ => false,
        };
        tallies.ask("margin", margin_ok, || {
            format!(
                "{} margin {} instead of {}",
                label(),
                show_edges(our_margin.unwrap_or_default()),
                show_edges(old_margin.unwrap_or_default())
            )
        });

        let our_padding_box = view.padding_box(piece).map(|rounded| rounded.0);
        let old_padding_box = old_view.padding_box(old_piece).map(|rounded| rounded.0);
        let padding_ok = match (our_padding_box, old_padding_box) {
            (Some(ours), Some(theirs)) => rect_equal(ours, theirs, tiny),
            _ => false,
        };
        tallies.ask("padding_box", padding_ok, || {
            format!(
                "{} padding box {} instead of {}",
                label(),
                show_rect(our_padding_box.unwrap_or_default()),
                show_rect(old_padding_box.unwrap_or_default())
            )
        });

        let our_content_box = view.content_box(piece).map(|rounded| rounded.0);
        let old_content_box = old_view.content_box(old_piece).map(|rounded| rounded.0);
        let content_ok = match (our_content_box, old_content_box) {
            (Some(ours), Some(theirs)) => rect_equal(ours, theirs, tiny),
            _ => false,
        };
        tallies.ask("content_box", content_ok, || {
            format!(
                "{} content box {} instead of {}",
                label(),
                show_rect(our_content_box.unwrap_or_default()),
                show_rect(old_content_box.unwrap_or_default())
            )
        });

        let our_position = view.doc_position(piece);
        let old_position = old_view.doc_position(old_piece);
        let position_ok = match (our_position, old_position) {
            (Some(ours), Some(theirs)) => point_equal(ours, theirs, tiny),
            _ => false,
        };
        tallies.ask("doc_position", position_ok, || {
            format!(
                "{} doc position {:?} instead of {:?}",
                label(),
                our_position.map(|p| (p.x, p.y)),
                old_position.map(|p| (p.x, p.y))
            )
        });

        let our_layout = view.absolute_layout_rect(piece);
        let old_layout = old_view.absolute_layout_rect(old_piece);
        let layout_ok = match (our_layout, old_layout) {
            (Some(ours), Some(theirs)) => rect_equal(ours, theirs, tiny),
            _ => false,
        };
        tallies.ask("absolute_layout_rect", layout_ok, || {
            format!(
                "{} layout rect {} instead of {}",
                label(),
                show_rect(our_layout.unwrap_or_default()),
                show_rect(old_layout.unwrap_or_default())
            )
        });

        let baselines_ok = opt_baseline_equal(our_baselines.0, old_first, tiny)
            && opt_baseline_equal(our_baselines.1, old_last, tiny);
        tallies.ask("baselines", baselines_ok, || {
            format!(
                "{} baselines {:?} instead of {:?}",
                label(),
                our_baselines,
                (old_first, old_last)
            )
        });

        let old_y = old_view.doc_position(old_piece).map(|point| point.y);
        let old_height = old_view
            .border_box(old_piece)
            .map(|rounded| rounded.0.height);
        let expected_range = old_y
            .zip(old_height)
            .filter(|(y, h)| y.is_finite() && h.is_finite() && *h > 0.0);
        let our_ranges = ranges.get(&node).map(Vec::as_slice).unwrap_or(&[]);
        let range_ok = match expected_range {
            Some((y, height)) => our_ranges.iter().any(|&(y0, y1)| {
                let ours = PhysicalRect {
                    x: 0.0,
                    y: y0,
                    width: 0.0,
                    height: y1 - y0,
                };
                let theirs = PhysicalRect {
                    x: 0.0,
                    y,
                    width: 0.0,
                    height,
                };
                rect_equal(ours, theirs, tiny)
            }),
            None => our_ranges.is_empty(),
        };
        tallies.ask("node_y_ranges", range_ok, || {
            format!(
                "{} ranges {:?} instead of {:?}",
                label(),
                our_ranges,
                expected_range
            )
        });

        let old_abs = old_view.absolute_layout_rect(old_piece).unwrap_or_default();
        for (slot, screen) in screens.iter().enumerate() {
            let contained = sets[slot].binary_search(&id).is_ok();
            let expected = intersects(old_abs, *screen);
            tallies.ask("pieces_in", contained == expected, || {
                format!(
                    "{} screen {slot} in={contained} expected={expected} rect {}",
                    label(),
                    show_rect(old_abs)
                )
            });
        }
    }
    let mut report = String::from("{");
    let _ = write!(
        report,
        "\"records\":{},\"indexBytes\":{},\"indexSlots\":{},\"indexEntries\":{},\"positioned\":{},\"own\":{},\"pageHeight\":{},\"visited\":{:?},\"questions\":",
        records.blocks.len(),
        index.bytes(),
        index.slots(),
        index.len(),
        records.positioned.len(),
        own.len(),
        page_height,
        visited
    );
    report.push_str(&tallies.json());
    report.push('}');
    report
}

fn close_baseline(a: Option<f32>, b: Option<f32>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => near(a, b),
        _ => false,
    }
}

fn show_edges(edges: PhysicalEdges) -> String {
    format!(
        "({} {} {} {})",
        edges.top, edges.right, edges.bottom, edges.left
    )
}
