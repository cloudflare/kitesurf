// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Finds the place where a page ended in a layout of another width, whose lines break elsewhere.

use rustc_hash::FxHashSet;
use wave_dom::NodeId;
use wave_layout::fragment::LineItem;
use wave_layout::query::absolute_layout_rect;
use wave_layout::BoxId;

use super::walk_fragments;
use crate::wave_doc::WaveDoc;

const EPSILON: f64 = 0.5;

/// A box or a run of text that every layout of the document has.
pub(super) struct Landmark {
    box_id: BoxId,
    text: Option<TextSpan>,
    top: f32,
}

#[derive(Clone, Copy)]
struct TextSpan {
    node: NodeId,
    start: u32,
    end: u32,
    starts_line: bool,
}

impl Landmark {
    /// The first text of a line.
    fn line_start(&self) -> Option<(NodeId, u32)> {
        let text = self.text.filter(|text| text.starts_line)?;
        Some((text.node, text.start))
    }
}

pub(super) fn collect_landmarks(doc: &WaveDoc) -> Vec<Landmark> {
    let mut out = Vec::new();
    let tree = doc.layout.fragments();
    walk_fragments(tree, &mut |id, fragment| {
        let Some(rect) = absolute_layout_rect(tree, id).filter(|rect| rect.y.is_finite()) else {
            return;
        };
        out.push(Landmark {
            box_id: fragment.box_id,
            text: None,
            top: rect.y,
        });
        for line in tree.lines_for(fragment) {
            let mut starts_line = true;
            for item in tree.line_items(line) {
                let LineItem::TextRun {
                    node_id: Some(node),
                    source_start,
                    source_end,
                    ..
                } = item
                else {
                    continue;
                };
                out.push(Landmark {
                    box_id: fragment.box_id,
                    text: Some(TextSpan {
                        node: *node,
                        start: *source_start,
                        end: *source_end,
                        starts_line,
                    }),
                    top: rect.y + line.rect.y,
                });
                starts_line = false;
            }
        }
    });
    out
}

/// The row of `to` that has the content at row `y` of `from`, or none if nothing follows there.
pub(super) fn same_place(from: &[Landmark], to: &[Landmark], y: f64) -> Option<f64> {
    let mark = from
        .iter()
        .filter(|mark| f64::from(mark.top) >= y - EPSILON)
        .min_by(|a, b| a.top.total_cmp(&b.top))?;
    let found = to.iter().find(|other| {
        other.box_id == mark.box_id
            && match (mark.text, other.text) {
                (None, None) => true,
                (Some(text), Some(other)) => other.node == text.node && other.end > text.start,
                _ => false,
            }
    })?;
    Some(f64::from(found.top) - (f64::from(mark.top) - y))
}

/// Move the page end `end` of `from` up to a line that starts with the same text in `to`, or to the
/// first line of the block. Otherwise the next page would show some words again. Stay at `end` if
/// that is above `lowest`.
pub(super) fn shared_cut(from: &[Landmark], to: &[Landmark], end: f64, lowest: f64) -> f64 {
    let cut = from
        .iter()
        .find(|mark| mark.line_start().is_some() && (f64::from(mark.top) - end).abs() < EPSILON);
    let Some(cut) = cut else {
        return end;
    };
    let starts: FxHashSet<(NodeId, u32)> = to
        .iter()
        .filter(|mark| mark.box_id == cut.box_id)
        .filter_map(Landmark::line_start)
        .collect();
    let lines: Vec<(f64, (NodeId, u32))> = from
        .iter()
        .filter(|mark| mark.box_id == cut.box_id && f64::from(mark.top) < end + EPSILON)
        .filter_map(|mark| Some((f64::from(mark.top), mark.line_start()?)))
        .collect();
    for (index, (top, start)) in lines.iter().enumerate().rev() {
        if *top < lowest {
            break;
        }
        if index == 0 || starts.contains(start) {
            return top.min(end);
        }
    }
    end
}
