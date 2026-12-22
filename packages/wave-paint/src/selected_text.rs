// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The text that runs count in, and the part of it that is selected. The selection counts in the
//! text of the DOM, which can have far more white space.

use std::cmp::Ordering;
use std::ops::Range;

use style::selector_parser::PseudoElement;
use wave_dom::flat_tree::flat_parent;
use wave_dom::{Document, NodeId};
use wave_layout::fragment::{FragmentTree, LineItem};
use wave_layout::query::RunText;

use crate::style_extract::{absolute_to_rgba8, current_color, resolve_color};
use crate::{PaintGlyph, Rgba8};

#[cfg(test)]
mod tests;

/// The colours of selected text. Without a `color` it keeps the one it has.
/// The default pair is what a page with no `::selection` colours gets.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Highlight {
    pub(crate) background: Rgba8,
    pub(crate) color: Option<Rgba8>,
}

impl Highlight {
    pub(crate) const DEFAULT: Self = Self {
        background: Rgba8::new(51, 103, 209, 255),
        color: Some(Rgba8::WHITE),
    };

    /// The highlight in `element`. Each colour comes from the nearest element whose `::selection`
    /// sets it. If one does, the default for the other colour no longer applies.
    pub(crate) fn of(doc: &Document, element: NodeId) -> Self {
        if !doc.may_have_pseudo_rules(&PseudoElement::Selection) {
            return Self::DEFAULT;
        }
        let (mut background, mut color) = (None, None);
        let mut current = Some(element);
        while let Some(id) = current.filter(|_| background.is_none() || color.is_none()) {
            if let Some(own) = doc.highlight_style(id) {
                let text = current_color(&own.style);
                let fill = &own.style.get_background().background_color;
                let own_background = own.sets_background.then(|| resolve_color(fill, &text));
                let own_color = own.sets_color.then(|| absolute_to_rgba8(&text));
                (background, color) = (background.or(own_background), color.or(own_color));
            }
            current = flat_parent(doc, id);
        }
        if background.is_none() && color.is_none() {
            return Self::DEFAULT;
        }
        Self {
            background: background.unwrap_or(Rgba8::TRANSPARENT),
            color,
        }
    }
}

/// Split the glyphs of a run where the selection starts and ends, each part with whether it is
/// selected. A run has one direction, so its selected glyphs are side by side if there are any.
pub(crate) fn split_selected<'g>(
    glyphs: &'g [PaintGlyph],
    selected: &Range<usize>,
) -> [(&'g [PaintGlyph], bool); 3] {
    let is_selected = |glyph: &PaintGlyph| {
        let end = glyph.source_end.max(glyph.source_start.saturating_add(1));
        (glyph.source_start as usize) < selected.end && end as usize > selected.start
    };
    let first = glyphs.iter().position(is_selected).unwrap_or(glyphs.len());
    let last = glyphs.iter().rposition(is_selected);
    let last = last.map_or(first, |last| last + 1);
    [
        (&glyphs[..first], false),
        (&glyphs[first..last], true),
        (&glyphs[last..], false),
    ]
}

pub(crate) struct SourceText<'a> {
    node: NodeId,
    text: Option<RunText<'a>>,
    selected: Option<Range<usize>>,
    highlight: Highlight,
}

impl<'a> SourceText<'a> {
    fn new(doc: &'a Document, node: NodeId, wants_text: bool) -> Self {
        let selected = selected_offsets(doc, node);
        let is_needed = wants_text || selected.is_some();
        let text = is_needed.then(|| RunText::of_node(doc, node)).flatten();
        let element = selected.as_ref().and_then(|_| flat_parent(doc, node));
        let highlight = element.map_or(Highlight::DEFAULT, |id| Highlight::of(doc, id));
        let selected = text.as_ref().zip(selected);
        Self {
            node,
            selected: selected.map(|(text, offsets)| text.run_range(offsets)),
            text,
            highlight,
        }
    }

    pub(crate) fn background(&self) -> Rgba8 {
        self.highlight.background
    }

    /// The parts of a run to draw, each with the colour that the selection gives it.
    /// Text whose colour does not change stays in one part.
    pub(crate) fn parts<'g>(
        &self,
        glyphs: &'g [PaintGlyph],
    ) -> [(&'g [PaintGlyph], Option<Rgba8>); 3] {
        let color = self.highlight.color;
        let selected = self.selected.clone().filter(|_| color.is_some());
        split_selected(glyphs, &selected.unwrap_or_default())
            .map(|(part, is_selected)| (part, color.filter(|_| is_selected)))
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
