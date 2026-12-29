// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Carets from a point and the line text runs they read.

use wave_dom::NodeId;

use crate::fragment::{Fragment, FragmentTree, LineBox, LineItem};
use crate::geometry::PhysicalPoint;
use crate::query::{
    fragment_to_viewport, mat_apply, mat_invert, point_in_clipping_ancestors, rect, rect_contains,
    Places, Run, RunText, ScrollState,
};

pub(crate) fn has_vertical_lines(tree: &FragmentTree, fragment: &Fragment) -> bool {
    let lines = tree.lines_for(fragment).iter();
    let mut items = lines.flat_map(|line| tree.line_items(line));
    let first = items.find_map(|item| match item {
        LineItem::TextRun { is_vertical, .. } => Some(*is_vertical),
        _ => None,
    });
    first == Some(true)
}

/// The runs of text nodes on a line. A `<br>` leaves an empty run at the end of its line too, but
/// it has no offsets, so a caret has to stay in the text beside it.
pub(crate) fn text_runs<'a>(
    tree: &'a FragmentTree,
    doc: &'a wave_dom::Document,
    line: &LineBox,
) -> impl Iterator<Item = (NodeId, Run<'a>)> + 'a {
    tree.line_items(line).iter().filter_map(move |item| {
        let LineItem::TextRun {
            node_id: Some(node),
            ..
        } = item
        else {
            return None;
        };
        doc.text(*node)?;
        Some((*node, Run::new(tree.glyphs(), item)?))
    })
}

/// The caret on a line that is nearest to a place along it, and how far that is from its text.
/// Where the direction of the text changes, the run that the place is in decides.
pub(crate) fn caret_on_line(
    tree: &FragmentTree,
    doc: &wave_dom::Document,
    line: &LineBox,
    is_vertical: bool,
    along: f32,
) -> Option<(f32, (NodeId, usize))> {
    let place = |run: &Run<'_>| along - if is_vertical { run.y } else { run.x };
    let distance = |run: &Run<'_>| run.distance_to(place(run));
    let runs = text_runs(tree, doc, line);
    let (node, run) = runs.min_by(|(_, a), (_, b)| distance(a).total_cmp(&distance(b)))?;
    let text = RunText::of_node(doc, node)?;
    let caret = text.caret_offset(run.caret_near(text.text(), place(&run)).first);
    Some((distance(&run), (node, caret)))
}

/// A caret in `fragment`, and how far away the point is along the line. A point in its box counts
/// as on the nearest line. Others need a line at their height, as boxes side by side have.
fn caret_in_fragment(
    tree: &FragmentTree,
    doc: &wave_dom::Document,
    fragment: &Fragment,
    lx: f32,
    ly: f32,
    own: PhysicalPoint,
) -> Option<(f32, (NodeId, usize))> {
    let is_vertical = has_vertical_lines(tree, fragment);
    let (width, height) = (fragment.border_rect.width, fragment.border_rect.height);
    let is_inside = rect_contains(rect(0.0, 0.0, width, height), crate::query::point(lx, ly));
    let (box_along, box_length) = if is_vertical {
        (ly, height)
    } else {
        (lx, width)
    };
    let (lx, ly) = (lx + own.x, ly + own.y);
    let (along, across) = if is_vertical { (ly, lx) } else { (lx, ly) };
    let rows = |line: &LineBox| {
        let rect = line.rect;
        if is_vertical {
            rect.x..rect.x + rect.width
        } else {
            rect.y..rect.y + rect.height
        }
    };
    let gap = |line: &LineBox| (rows(line).start - across).max(across - rows(line).end);
    let lines = tree.lines_for(fragment);
    let line = lines.iter().find(|line| rows(line).contains(&across));
    let line = line.or_else(|| {
        let nearest = lines.iter().min_by(|a, b| gap(a).total_cmp(&gap(b)));
        nearest.filter(|_| is_inside)
    })?;
    let (from_text, caret) = caret_on_line(tree, doc, line, is_vertical, along)?;
    let from_box = (box_along - box_along.clamp(0.0, box_length.max(0.0))).abs();
    Some((from_text.min(from_box), caret))
}

fn caret_in_letter_beside(
    tree: &FragmentTree,
    doc: &wave_dom::Document,
    fragment: &Fragment,
    hit_point: PhysicalPoint,
    scroll: &ScrollState,
) -> Option<(NodeId, usize)> {
    let id = tree.floated_letter_beside(fragment)?;
    let letter = tree.get(id)?;
    let inv = mat_invert(fragment_to_viewport(tree, id, Some(scroll))?)?;
    let (x, y) = mat_apply(inv, hit_point.x, hit_point.y);
    let bounds = rect(
        0.0,
        0.0,
        letter.border_rect.width,
        letter.border_rect.height,
    );
    if !rect_contains(bounds, crate::query::point(x, y)) {
        return None;
    }
    let (_, caret) = caret_in_fragment(tree, doc, letter, x, y, PhysicalPoint::default())?;
    Some(caret)
}

/// Locate the text node and UTF-16 caret offset under a viewport point.
pub(crate) fn caret_from_point(
    tree: &FragmentTree,
    doc: &wave_dom::Document,
    places: &Places,
    hit_point: PhysicalPoint,
    scroll: &ScrollState,
) -> Option<(NodeId, usize)> {
    let mut nearest: Option<(f32, (NodeId, usize))> = None;
    for frag_id in places.at_row(tree, scroll, hit_point.y) {
        let Some(fragment) = tree.get(frag_id) else {
            continue;
        };
        if fragment.visibility_hidden() || fragment.pointer_events_none() {
            continue;
        }
        if tree.lines_for(fragment).is_empty() {
            continue;
        }
        if !point_in_clipping_ancestors(tree, frag_id, hit_point, scroll) {
            continue;
        }
        let Some(matrix) = fragment_to_viewport(tree, frag_id, Some(scroll)) else {
            continue;
        };
        let Some(inv) = mat_invert(matrix) else {
            continue;
        };
        let (lx, ly) = mat_apply(inv, hit_point.x, hit_point.y);
        let own = crate::query::own_line_scroll(tree, frag_id, scroll);
        let Some((away, caret)) = caret_in_fragment(tree, doc, fragment, lx, ly, own) else {
            continue;
        };
        if nearest.is_some_and(|(least, _)| least <= away) {
            continue;
        }
        let in_letter = caret_in_letter_beside(tree, doc, fragment, hit_point, scroll);
        nearest = Some((away, in_letter.unwrap_or(caret)));
        if away == 0.0 {
            break;
        }
    }
    nearest.map(|(_, caret)| caret)
}
