// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The text that runs count in, and the part of it that is selected. The selection counts in the
//! text of the DOM, which can have far more white space.

use std::ops::Range;

use rustc_hash::FxHashSet;
use style::selector_parser::PseudoElement;
use wave_dom::flat_tree::flat_parent;
use wave_dom::{Document, NodeId};
use wave_layout::fragment::LineItem;
use wave_layout::query::RunText;
use wave_layout::view::LayoutView;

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
        let mut background: Option<Rgba8> = None;
        let mut color: Option<Rgba8> = None;
        let mut current = Some(element);
        while let Some(id) = current {
            if background.is_some() && color.is_some() {
                break;
            }
            if let Some(own) = doc.highlight_style(id) {
                let text = current_color(&own.style);
                if own.sets_background && background.is_none() {
                    let fill = &own.style.get_background().background_color;
                    background = Some(resolve_color(fill, &text));
                }
                if own.sets_color && color.is_none() {
                    color = Some(absolute_to_rgba8(&text));
                }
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
    if selected.start >= selected.end {
        return [(glyphs, false), (&[], false), (&[], false)];
    }
    let mut first = glyphs.len();
    let mut last = glyphs.len();
    for (index, glyph) in glyphs.iter().enumerate() {
        let end = glyph.source_end.max(glyph.source_start.saturating_add(1));
        let hit = (glyph.source_start as usize) < selected.end && end as usize > selected.start;
        if !hit {
            continue;
        }
        if first == glyphs.len() {
            first = index;
        }
        last = index + 1;
    }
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
    fn new(
        doc: &'a Document,
        node: NodeId,
        selection: Option<&SelectedTexts>,
        wants_text: bool,
    ) -> Self {
        let selected = selection.and_then(|selection| selection.offsets_in(node));
        let is_needed = wants_text || selected.is_some();
        let text = if is_needed {
            RunText::of_node(doc, node)
        } else {
            None
        };
        let highlight = if selected.is_some() {
            flat_parent(doc, node).map_or(Highlight::DEFAULT, |id| Highlight::of(doc, id))
        } else {
            Highlight::DEFAULT
        };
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
    pub(crate) fn selected_span(&self, view: LayoutView, item: &LineItem) -> Option<Range<f32>> {
        let selected = self.selected.as_ref()?;
        view.span_in_run(self.text.as_ref()?, item, selected)
    }
}

/// The text behind a run, if the run has some and anybody needs it. `last` keeps it for the next
/// run, because a long text has one on every line and collapsing all of it each time is slow.
pub(crate) fn source_text<'a, 'b>(
    doc: Option<&'a Document>,
    selection: Option<&SelectedTexts>,
    item: &LineItem,
    wants_text: bool,
    last: &'b mut Option<SourceText<'a>>,
) -> Option<&'b SourceText<'a>> {
    let doc = doc?;
    if !wants_text && selection.is_none() {
        return None;
    }
    let LineItem::TextRun { node_id, .. } = item else {
        return None;
    };
    let node = (*node_id)?;
    if doc.text(node).is_none() {
        return None;
    }
    if last.as_ref().is_none_or(|text| text.node != node) {
        *last = Some(SourceText::new(doc, node, selection, wants_text));
    }
    last.as_ref()
}

/// A place in the tree: a node, and how much of its text is before the place.
type Point = (NodeId, usize);

/// Which text is selected. Only a walk from one end of the selection to the other tells which nodes
/// are between them, so a frame makes one for all of its text.
#[derive(Debug)]
pub struct SelectedTexts {
    start: Point,
    end: Option<Point>,
    between: FxHashSet<NodeId>,
}

impl SelectedTexts {
    pub(crate) fn of(doc: &Document) -> Option<Self> {
        let selection = doc.text_selection()?;
        let anchor = point_at(doc, selection.anchor, selection.anchor_offset);
        let focus = point_at(doc, selection.focus, selection.focus_offset);
        if let (Some(a), Some(b)) = (anchor, focus) {
            if a.0 == b.0 {
                return Some(Self {
                    start: (a.0, a.1.min(b.1)),
                    end: Some((a.0, a.1.max(b.1))),
                    between: FxHashSet::default(),
                });
            }
        }
        // Nobody says which end comes first. Going on from both at once finds out after as many
        // steps as the selection is long, however long the page is.
        let mut walks = [(anchor, focus), (focus, anchor)].map(|(start, end)| Walk {
            start,
            end,
            at: node_of(start),
            passed: FxHashSet::default(),
        });
        loop {
            let mut active = false;
            for walk in &mut walks {
                if walk.at.is_none() {
                    continue;
                }
                active = true;
                if walk.has_arrived(doc) {
                    return Some(Self {
                        start: walk.start?,
                        end: walk.end,
                        between: std::mem::take(&mut walk.passed),
                    });
                }
            }
            if !active {
                return None;
            }
        }
    }

    /// The selected part of a text node, in UTF-16 offsets. One that goes on after the node has no
    /// end here.
    fn offsets_in(&self, node: NodeId) -> Option<Range<usize>> {
        let starts = self.start.0 == node;
        let end = self.end.filter(|end| end.0 == node);
        let from = if starts { self.start.1 } else { 0 };
        let to = end.map_or(usize::MAX, |end| end.1);
        let is_in = starts || end.is_some() || self.between.contains(&node);
        (is_in && from < to).then_some(from..to)
    }
}

struct Walk {
    start: Option<Point>,
    end: Option<Point>,
    at: Option<NodeId>,
    passed: FxHashSet<NodeId>,
}

impl Walk {
    fn has_arrived(&mut self, doc: &Document) -> bool {
        let Some(at) = self.at else {
            return false;
        };
        self.at = next_node(doc, at);
        if self.at == node_of(self.end) {
            return true;
        }
        let text = self.at.filter(|&node| doc.text(node).is_some());
        self.passed.extend(text);
        false
    }
}

fn node_of(point: Option<Point>) -> Option<NodeId> {
    point.map(|(node, _)| node)
}

/// The place of a boundary point. One between two nodes is at the start of the second, and one at
/// the end of the page is nowhere.
fn point_at(doc: &Document, node: NodeId, offset: usize) -> Option<Point> {
    if doc.text(node).is_some() {
        return Some((node, offset));
    }
    let next = doc.child_at(node, offset);
    let next = next.or_else(|| node_after(doc, node))?;
    Some((next, 0))
}

/// The next node in the order of the page. A shadow tree comes before the children of its host, as
/// it does for the ends of a selection.
fn next_node(doc: &Document, node: NodeId) -> Option<NodeId> {
    #[cfg(test)]
    VISITS.set(VISITS.get() + 1);
    let shadow = doc.element(node).and_then(|element| element.shadow_root());
    let first = shadow.or_else(|| doc.links(node)?.first_child());
    first.or_else(|| node_after(doc, node))
}

/// The next node that is not in `node`.
fn node_after(doc: &Document, node: NodeId) -> Option<NodeId> {
    let mut current = node;
    loop {
        let links = doc.links(current)?;
        let shadow = doc.shadow_root_data(current);
        let next = match shadow {
            Some(shadow) => doc.links(shadow.host)?.first_child(),
            None => links.next_sibling,
        };
        if next.is_some() {
            return next;
        }
        current = links.parent?;
    }
}

#[cfg(test)]
thread_local! {
    static VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
