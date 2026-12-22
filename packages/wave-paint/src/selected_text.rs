// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The text that runs count in, and the part of it that is selected. The selection counts in the
//! text of the DOM, which can have far more white space.

use std::cmp::Ordering;
use std::ops::Range;

use wave_dom::{Document, NodeId};
use wave_layout::fragment::{FragmentTree, LineItem};
use wave_layout::query::RunText;

#[cfg(test)]
mod tests;

pub(crate) struct SourceText<'a> {
    node: NodeId,
    text: Option<RunText<'a>>,
    selected: Option<Range<usize>>,
}

impl<'a> SourceText<'a> {
    fn new(doc: &'a Document, node: NodeId, wants_text: bool) -> Self {
        let selected = selected_offsets(doc, node);
        let is_needed = wants_text || selected.is_some();
        let text = is_needed.then(|| RunText::of_node(doc, node)).flatten();
        let selected = text.as_ref().zip(selected);
        Self {
            node,
            selected: selected.map(|(text, offsets)| text.run_range(offsets)),
            text,
        }
    }

    pub(crate) fn text(&self) -> Option<&str> {
        self.text.as_ref().map(RunText::text)
    }

    /// How far the selected letters of a run reach along it, from its left or top.
    /// No letter of it has to be selected.
    pub(crate) fn selected_span(&self, tree: &FragmentTree, item: &LineItem) -> Option<Range<f32>> {
        let selected = self.selected.as_ref()?;
        self.text.as_ref()?.span_in_run(tree, item, selected)
    }
}

/// The text behind a run, if the run has some and anybody needs it. `last` keeps it for the next
/// run, because a long text has one on every line and collapsing all of it each time is slow.
pub(crate) fn source_text<'a, 'b>(
    doc: Option<&'a Document>,
    item: &LineItem,
    wants_text: bool,
    last: &'b mut Option<SourceText<'a>>,
) -> Option<&'b SourceText<'a>> {
    let doc = doc.filter(|doc| wants_text || doc.text_selection().is_some())?;
    let LineItem::TextRun { node_id, .. } = item else {
        return None;
    };
    let node = node_id.filter(|&node| doc.text(node).is_some())?;
    if last.as_ref().is_none_or(|text| text.node != node) {
        *last = Some(SourceText::new(doc, node, wants_text));
    }
    last.as_ref()
}

/// The selected part of a text node, in UTF-16 offsets. One that goes on after the node has no end
/// here.
fn selected_offsets(doc: &Document, node: NodeId) -> Option<Range<usize>> {
    let selection = doc.text_selection()?;
    let a = (selection.anchor, selection.anchor_offset);
    let b = (selection.focus, selection.focus_offset);
    let (start, end) = match compare_boundary_points(doc, a, b) {
        Ordering::Equal => return None,
        Ordering::Less => (a, b),
        Ordering::Greater => (b, a),
    };
    let from = if start.0 == node {
        start.1
    } else if compare_boundary_points(doc, start, (node, 0)) == Ordering::Greater {
        return None;
    } else {
        0
    };
    let to = if end.0 == node {
        end.1
    } else if compare_boundary_points(doc, end, (node, 0)) == Ordering::Less {
        return None;
    } else {
        usize::MAX
    };
    (from < to).then_some(from..to)
}

fn dom_ancestor_path(doc: &Document, mut node: NodeId) -> Vec<NodeId> {
    let mut path = Vec::new();
    for _ in 0..4096 {
        path.push(node);
        let Some(parent) = doc.links(node).and_then(|links| links.parent) else {
            break;
        };
        node = parent;
    }
    path.reverse();
    path
}

fn child_index_in_parent(doc: &Document, parent: NodeId, target: NodeId) -> Option<usize> {
    doc.children(parent)
        .iter()
        .position(|&child| child == target)
}

fn compare_boundary_points(doc: &Document, a: (NodeId, usize), b: (NodeId, usize)) -> Ordering {
    if a.0 == b.0 {
        return a.1.cmp(&b.1);
    }
    let path_a = dom_ancestor_path(doc, a.0);
    let path_b = dom_ancestor_path(doc, b.0);
    let common = path_a
        .iter()
        .zip(path_b.iter())
        .take_while(|(x, y)| x == y)
        .count();
    if common == path_a.len() {
        let idx = child_index_in_parent(doc, a.0, path_b[common]).unwrap_or(0);
        return if a.1 <= idx {
            Ordering::Less
        } else {
            Ordering::Greater
        };
    }
    if common == path_b.len() {
        let idx = child_index_in_parent(doc, b.0, path_a[common]).unwrap_or(0);
        return if b.1 <= idx {
            Ordering::Greater
        } else {
            Ordering::Less
        };
    }
    if common == 0 {
        return Ordering::Equal;
    }
    let parent = path_a[common - 1];
    let idx_a = child_index_in_parent(doc, parent, path_a[common]).unwrap_or(0);
    let idx_b = child_index_in_parent(doc, parent, path_b[common]).unwrap_or(0);
    idx_a.cmp(&idx_b)
}
