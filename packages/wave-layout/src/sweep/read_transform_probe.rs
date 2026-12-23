// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Compares transform and sticky answers from the sweep's records with LayoutView.

use std::collections::HashSet;
use std::fmt::Write as _;

use wave_dom::{Document, NodeId};
use wave_text::TextContext;

use super::island::{node_boxes, Islands, OldLayout};
use super::read::{NodeIndex, ReadStyles, RecordPiece, RecordView};
use super::read_transform::RecordTransform;
use super::record::{RECORD_ANONYMOUS, RECORD_ISLAND};
use super::styles::Styles;
use super::walk::{Records, State, Sweep};
use crate::fc::inline::LineFinder;
use crate::geometry::{PhysicalPoint, PhysicalRect, PhysicalSize};
use crate::query::ScrollState;
use crate::{FragmentId, LayoutEngine};

const MAX_LISTED: usize = 8;
const QUESTIONS: [&str; 18] = [
    "transform_of",
    "transform_origin_pct",
    "composed_transform",
    "viewport_transform",
    "absolute_border_rect",
    "bounding_client_rect",
    "sticky_offset",
    "sticky_shift",
    "sticky_shifts",
    "sticky_insets",
    "sticky_resolved_insets",
    "sticky_raw_insets",
    "sticky_shift_for_node",
    "sticky_nodes",
    "is_sticky",
    "scroll_transform",
    "scroll_rect",
    "scroll_bounding",
];

struct Tally {
    asked: u32,
    equal: u32,
    refused: u32,
    differences: Vec<String>,
}

impl Tally {
    fn new() -> Self {
        Self {
            asked: 0,
            equal: 0,
            refused: 0,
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

    fn refuse(&mut self) {
        self.asked += 1;
        self.refused += 1;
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

    fn refuse(&mut self, name: &str) {
        if let Some((_, tally)) = self.list.iter_mut().find(|(key, _)| *key == name) {
            tally.refuse();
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
                "\"{name}\":{{\"asked\":{},\"equal\":{},\"refused\":{},\"differences\":{:?}}}",
                tally.asked, tally.equal, tally.refused, tally.differences
            );
        }
        out.push('}');
        out
    }
}

#[derive(Debug, Default)]
pub struct ReadTransformProbe {
    report: String,
}

fn bits(values: &[f32]) -> Vec<u32> {
    values.iter().map(|value| value.to_bits()).collect()
}

fn matrix_equal(a: [f32; 6], b: [f32; 6]) -> bool {
    bits(&a) == bits(&b)
}

fn point_equal(a: PhysicalPoint, b: PhysicalPoint) -> bool {
    bits(&[a.x, a.y]) == bits(&[b.x, b.y])
}

fn rect_equal(a: PhysicalRect, b: PhysicalRect) -> bool {
    bits(&[a.x, a.y, a.width, a.height]) == bits(&[b.x, b.y, b.width, b.height])
}

fn opt_matrix(a: Option<[f32; 6]>, b: Option<[f32; 6]>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => matrix_equal(a, b),
        _ => false,
    }
}

fn opt_point(a: Option<PhysicalPoint>, b: PhysicalPoint) -> bool {
    a.is_some_and(|a| point_equal(a, b))
}

fn opt_rect(a: Option<PhysicalRect>, b: Option<PhysicalRect>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => rect_equal(a, b),
        _ => false,
    }
}

fn opt_insets(a: Option<[Option<f32>; 4]>, b: Option<[Option<f32>; 4]>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            a.iter().zip(b.iter()).all(|(x, y)| match (x, y) {
                (None, None) => true,
                (Some(x), Some(y)) => x.to_bits() == y.to_bits(),
                _ => false,
            })
        }
        _ => false,
    }
}

fn opt_origin(a: Option<[f32; 2]>, b: [f32; 2]) -> bool {
    a.is_some_and(|a| bits(&a) == bits(&b))
}

fn scroll_states(
    old_view: crate::view::LayoutView<'_>,
    records: &Records,
) -> (ScrollState, ScrollState) {
    let mut ours = ScrollState::default();
    let mut old = ScrollState::default();
    for (id, block) in records.blocks.live() {
        if block.flags & RECORD_ANONYMOUS != 0 {
            continue;
        }
        let Some(old_piece) = old_view.first_piece(block.node) else {
            continue;
        };
        let Some(old_id) = old_view.piece_id(old_piece) else {
            continue;
        };
        let Some(our_id) = FragmentId::from_index(id) else {
            continue;
        };
        let offset = PhysicalPoint {
            x: 7.0 + (id % 13) as f32,
            y: 11.0 + (id % 17) as f32,
        };
        ours.set(our_id, offset);
        old.set(old_id, offset);
    }
    (ours, old)
}

fn compare(
    engine: &LayoutEngine,
    doc: &Document,
    records: &Records,
    view: &RecordView<'_>,
    transform: &RecordTransform<'_>,
) -> String {
    let old_view = engine.view();
    let vp = doc.viewport();
    let viewport = PhysicalSize {
        width: vp.width,
        height: vp.height,
    };
    let (our_scroll, old_scroll) = scroll_states(old_view, records);
    let zero = ScrollState::default();
    let mut tallies = Tallies::new();
    let mut compared = 0u32;
    let mut refused_live = 0u32;
    let mut refused_other = 0u32;
    let mut refused_text = 0u32;
    let mut geometry_diff = 0u32;
    for (id, block) in records.blocks.live() {
        if block.flags & RECORD_ANONYMOUS != 0 {
            continue;
        }
        let piece = RecordPiece(id);
        let live = block.flags & RECORD_ISLAND != 0;
        let Some(old_piece) = old_view.first_piece(block.node) else {
            if live {
                refused_live += 1;
            } else {
                refused_other += 1;
            }
            continue;
        };
        let label = || format!("node {} record {id}", block.node.raw());
        if live {
            refused_live += 1;
            let refused = transform.transform_of(piece).is_none()
                && transform.composed_transform(piece).is_none()
                && transform.viewport_transform(piece, &zero).is_none()
                && transform.absolute_border_rect(piece, &zero).is_none();
            if !refused {
                tallies.ask("is_sticky", false, || {
                    format!("{} live box answered", label())
                });
            }
            for name in [
                "transform_of",
                "transform_origin_pct",
                "composed_transform",
                "viewport_transform",
                "absolute_border_rect",
                "bounding_client_rect",
                "sticky_offset",
                "sticky_shift",
                "sticky_shifts",
                "sticky_insets",
                "sticky_resolved_insets",
                "sticky_raw_insets",
                "sticky_shift_for_node",
                "is_sticky",
                "scroll_transform",
                "scroll_rect",
                "scroll_bounding",
            ] {
                tallies.refuse(name);
            }
            continue;
        }
        let our_layout = view.absolute_layout_rect(piece);
        let old_layout = old_view.absolute_layout_rect(old_piece);
        let same_geometry = match (our_layout, old_layout) {
            (Some(ours), Some(theirs)) => rect_equal(ours, theirs),
            _ => false,
        };
        if !same_geometry {
            geometry_diff += 1;
            continue;
        }
        compared += 1;
        let text_node = doc.element(block.node).is_none();
        if text_node {
            refused_text += 1;
        }
        let old_matrix = old_view.transform(old_piece);
        let our_matrix = transform.transform_of(piece);
        tallies.ask("transform_of", opt_matrix(our_matrix, old_matrix), || {
            format!("{} transform {:?} instead of {:?}", label(), our_matrix, old_matrix)
        });
        let old_origin = old_view.transform_origin_pct(old_piece);
        let our_origin = transform.transform_origin_pct(piece);
        tallies.ask(
            "transform_origin_pct",
            opt_origin(our_origin, old_origin),
            || format!("{} origin {:?} instead of {:?}", label(), our_origin, old_origin),
        );
        let old_composed = old_view.composed_transform(old_piece);
        let our_composed = transform.composed_transform(piece);
        tallies.ask(
            "composed_transform",
            opt_matrix(our_composed, Some(old_composed)),
            || {
                format!(
                    "{} composed {:?} instead of {:?}",
                    label(),
                    our_composed,
                    old_composed
                )
            },
        );
        for (slot, (our_scroll, old_scroll)) in [
            (&zero, &zero),
            (&our_scroll, &old_scroll),
        ]
        .into_iter()
        .enumerate()
        {
            let old_viewport = old_view.viewport_transform(old_piece, old_scroll);
            let our_viewport = transform.viewport_transform(piece, our_scroll);
            let key = if slot == 0 { "viewport_transform" } else { "scroll_transform" };
            tallies.ask(
                key,
                our_viewport.is_some_and(|m| matrix_equal(m, old_viewport)),
                || {
                    format!(
                        "{} scroll {slot} viewport {:?} instead of {:?}",
                        label(),
                        our_viewport,
                        old_viewport
                    )
                },
            );
            let old_abs = old_view.absolute_border_rect(old_piece, old_scroll);
            let our_abs = transform.absolute_border_rect(piece, our_scroll);
            let key = if slot == 0 { "absolute_border_rect" } else { "scroll_rect" };
            tallies.ask(key, opt_rect(our_abs, old_abs), || {
                format!(
                    "{} scroll {slot} rect {:?} instead of {:?}",
                    label(),
                    our_abs,
                    old_abs
                )
            });
            let key = if slot == 0 { "bounding_client_rect" } else { "scroll_bounding" };
            if text_node {
                tallies.refuse(key);
            } else {
                let old_bounding = old_view.bounding_client_rect(block.node, old_scroll);
                let our_bounding = transform.bounding_client_rect(block.node, our_scroll);
                tallies.ask(key, opt_rect(our_bounding, old_bounding), || {
                    format!(
                        "{} scroll {slot} bounding {:?} instead of {:?}",
                        label(),
                        our_bounding,
                        old_bounding
                    )
                });
            }
            let old_offset = old_view.sticky_offset(old_piece, old_scroll);
            let our_offset = transform.sticky_offset(piece, our_scroll);
            tallies.ask(
                "sticky_offset",
                opt_point(our_offset, old_offset),
                || {
                    format!(
                        "{} scroll {slot} sticky offset {:?} instead of {:?}",
                        label(),
                        our_offset,
                        old_offset
                    )
                },
            );
            let old_shift = old_view.sticky_shift(old_piece, old_scroll);
            let our_shift = transform.sticky_shift(piece, our_scroll);
            tallies.ask("sticky_shift", opt_point(our_shift, old_shift), || {
                format!(
                    "{} scroll {slot} sticky shift {:?} instead of {:?}",
                    label(),
                    our_shift,
                    old_shift
                )
            });
            let old_shifts: Vec<PhysicalPoint> =
                old_view.sticky_shifts(old_piece, old_scroll).collect();
            let our_shifts = transform.sticky_shifts(piece, our_scroll);
            let shifts_ok = our_shifts.as_ref().is_some_and(|shifts| {
                shifts.len() == old_shifts.len()
                    && shifts
                        .iter()
                        .zip(old_shifts.iter())
                        .all(|(a, b)| point_equal(*a, *b))
            });
            tallies.ask("sticky_shifts", shifts_ok, || {
                format!(
                    "{} scroll {slot} sticky shifts {:?} instead of {:?}",
                    label(),
                    our_shifts,
                    old_shifts
                )
            });
            let old_node_shift = old_view.sticky_shift_for_node(block.node, old_scroll);
            let our_node_shift = transform.sticky_shift_for_node(block.node, our_scroll);
            tallies.ask(
                "sticky_shift_for_node",
                opt_point(our_node_shift, old_node_shift),
                || {
                    format!(
                        "{} scroll {slot} node shift {:?} instead of {:?}",
                        label(),
                        our_node_shift,
                        old_node_shift
                    )
                },
            );
        }
        let old_insets = old_view.sticky_insets(old_piece);
        let our_insets = transform.sticky_insets(piece);
        tallies.ask("sticky_insets", opt_insets(our_insets, old_insets), || {
            format!("{} insets {:?} instead of {:?}", label(), our_insets, old_insets)
        });
        let old_resolved = old_view.sticky_resolved_insets(block.node);
        let our_resolved = transform.sticky_resolved_insets(block.node);
        tallies.ask(
            "sticky_resolved_insets",
            opt_insets(our_resolved, old_resolved),
            || {
                format!(
                    "{} resolved insets {:?} instead of {:?}",
                    label(),
                    our_resolved,
                    old_resolved
                )
            },
        );
        let old_raw = old_view.sticky_raw_insets(block.node, viewport);
        let our_raw = transform.sticky_raw_insets(block.node, viewport);
        tallies.ask("sticky_raw_insets", opt_insets(our_raw, old_raw), || {
            format!("{} raw insets {:?} instead of {:?}", label(), our_raw, old_raw)
        });
        let old_is_sticky = old_view.is_sticky(old_piece);
        let our_is_sticky = transform.is_sticky(piece);
        tallies.ask(
            "is_sticky",
            our_is_sticky == Some(old_is_sticky),
            || format!("{} sticky {:?} instead of {:?}", label(), our_is_sticky, old_is_sticky),
        );
    }
    let old_sticky: Vec<NodeId> = old_view
        .sticky_nodes()
        .into_iter()
        .filter_map(|(_, node)| node)
        .collect();
    let our_sticky: Vec<NodeId> = transform
        .sticky_nodes()
        .into_iter()
        .filter_map(|(_, node)| node)
        .collect();
    let our_set: HashSet<NodeId> = our_sticky.iter().copied().collect();
    let non_live_node = |node: NodeId| {
        records.blocks.live().any(|(_, block)| {
            block.node == node && block.flags & (RECORD_ISLAND | RECORD_ANONYMOUS) == 0
        })
    };
    let expected_sticky: HashSet<NodeId> = old_sticky
        .iter()
        .copied()
        .filter(|node| non_live_node(*node))
        .collect();
    let missing: Vec<NodeId> = expected_sticky
        .iter()
        .copied()
        .filter(|node| !our_set.contains(node))
        .collect();
    let extra: Vec<NodeId> = our_set
        .iter()
        .copied()
        .filter(|node| !expected_sticky.contains(node))
        .collect();
    let refused_sticky = old_sticky.len() - expected_sticky.len();
    tallies.ask(
        "sticky_nodes",
        missing.is_empty() && extra.is_empty(),
        || {
            format!(
                "sticky nodes missing {:?} extra {:?}",
                missing
                    .iter()
                    .take(6)
                    .map(|node| node.raw())
                    .collect::<Vec<_>>(),
                extra
                    .iter()
                    .take(6)
                    .map(|node| node.raw())
                    .collect::<Vec<_>>()
            )
        },
    );
    let mut report = String::from("{");
    let _ = write!(
        report,
        "\"records\":{},\"compared\":{},\"geometryDiff\":{},\"refusedLive\":{},\"refusedOther\":{},\"refusedText\":{},\"oldSticky\":{},\"ourSticky\":{},\"refusedSticky\":{},\"questions\":",
        records.blocks.len(),
        compared,
        geometry_diff,
        refused_live,
        refused_other,
        refused_text,
        old_sticky.len(),
        our_sticky.len(),
        refused_sticky
    );
    report.push_str(&tallies.json());
    report.push('}');
    report
}

impl ReadTransformProbe {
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
        let transform = RecordTransform::new(doc, view, &records, &index);
        let report = compare(engine, doc, &records, &view, &transform);
        Self { report }
    }

    pub fn report(&self) -> &str {
        &self.report
    }

    pub fn into_report(self) -> String {
        self.report
    }
}
