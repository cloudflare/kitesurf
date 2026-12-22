// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! What changed since the last layout, and whether the boxes can stay. Most changes are to one
//! text, and must not cost more on a longer page.

use rustc_hash::FxHashSet;
use style::selector_parser::PseudoElement;
use wave_dom::flat_tree::flat_parent;
use wave_dom::{Document, NodeId};

pub(crate) struct DirtyNodes<'a> {
    doc: &'a Document,
    nodes: Vec<NodeId>,
}

impl<'a> DirtyNodes<'a> {
    pub(crate) fn of(doc: &'a Document) -> Self {
        let nodes = doc.layout_dirty_nodes();
        Self { doc, nodes }
    }

    pub(crate) fn nodes(&self) -> &[NodeId] {
        &self.nodes
    }

    /// Text has no style of its own, so every box keeps the style it has. Looking for the boxes of
    /// restyled elements would be in vain.
    pub(crate) fn are_only_texts(&self) -> bool {
        self.nodes.iter().all(|&node| self.is_text(node))
    }

    /// The state of a control changes its natural size, which its box holds. No style change
    /// tells about that.
    pub(crate) fn have_form_control(&self) -> bool {
        let elements = self.nodes.iter().filter_map(|&node| self.doc.element(node));
        let mut names = elements.map(|element| &*element.local_name);
        names.any(|name| matches!(name, "input" | "textarea" | "select"))
    }

    /// Whether a changed text is in an element with a `::first-letter`. The boxes do not tell where
    /// the search for a letter went, so a rule on any element around the text counts.
    pub(crate) fn may_move_first_letter(&self) -> bool {
        if !self.doc.may_have_pseudo_rules(&PseudoElement::FirstLetter) {
            return false;
        }
        let mut seen = FxHashSet::default();
        let mut texts = self.nodes.iter().filter(|&&node| self.is_text(node));
        texts.any(|&text| self.is_in_first_letter_rule(text, &mut seen))
    }

    fn is_in_first_letter_rule(&self, text: NodeId, seen: &mut FxHashSet<NodeId>) -> bool {
        let parent = |&node: &NodeId| flat_parent(self.doc, node);
        std::iter::successors(parent(&text), parent)
            .take_while(|&node| seen.insert(node))
            .any(|node| {
                let style = self
                    .doc
                    .probe_pseudo_style(node, PseudoElement::FirstLetter);
                style.is_some()
            })
    }

    pub(crate) fn is_text(&self, node: NodeId) -> bool {
        self.doc.text(node).is_some()
    }
}
