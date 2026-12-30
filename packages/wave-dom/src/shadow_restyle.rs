// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! What a change in or around a shadow host restyles. Rules of a shadow tree match the host, what
//! is in the tree and what its slots take, so nothing outside of the host has to be looked at.

use std::iter::successors;

use markup5ever::local_name;
use rustc_hash::FxHashSet;
use style::stylesheets::CustomMediaMap;
use style::stylist::CascadeDataDifference;

use crate::selector_features::SelectorFeatures;
use crate::{make_stylo_device, Document, NodeId, NodeKind};

impl Document {
    /// Remember what the selectors of a sheet in the tree of `shadow` need. That they reach far is
    /// never forgotten, which only restyles more than it has to.
    pub(crate) fn note_shadow_features(
        &mut self,
        shadow: NodeId,
        owner: Option<NodeId>,
        features: SelectorFeatures,
    ) {
        let rare = self.rare_doc_mut();
        rare.has_far_shadow_rules |= features.has_relative || features.counts_some;
        let (has_relative, has_sibling) = (features.has_relative, features.has_sibling);
        rare.shadow_sheet_features
            .push((shadow, owner, has_relative, has_sibling));
        self.recompute_selector_features();
    }

    /// Whether a shadow tree has a `:has()` or an `:nth-child(… of …)`. On the host or on what a
    /// slot takes, those read elements that the rules of the tree are not looked up for.
    pub(crate) fn has_far_shadow_rules(&self) -> bool {
        let rare = self.rare_doc.as_deref();
        rare.is_some_and(|rare| rare.has_far_shadow_rules)
    }

    /// Rebuild the rules of the shadow trees whose sheets changed, and restyle what they can match.
    pub(crate) fn rebuild_dirty_shadow_styles(&mut self) {
        let is_dirty = |&index: &u32| {
            let data = self.shadows.get(index);
            data.is_some_and(|data| data.author_styles_dirty)
        };
        let dirty: Vec<u32> = (0..self.shadows.len() as u32).filter(is_dirty).collect();
        if dirty.is_empty() {
            return;
        }
        let device = make_stylo_device(
            self.viewport,
            self.quirks_mode,
            self.is_print_media(),
            self.is_dark_color_scheme(),
        );
        let custom_media = CustomMediaMap::default();
        let guard = self.shared_lock.read();
        let mut hosts = Vec::with_capacity(dirty.len());
        for index in dirty {
            let Some(data) = self.shadows.get_mut(index) else {
                continue;
            };
            data.author_styles_dirty = false;
            let sheets = &mut data.author_stylesheets;
            let (flusher, _) = sheets.flush(Some(&device), &custom_media, &guard);
            let mut difference = CascadeDataDifference::default();
            let _ = data.cascade_data.rebuild(
                &device,
                self.quirks_mode,
                flusher.sheets,
                &guard,
                &mut difference,
            );
            hosts.push(data.host);
        }
        drop(guard);
        for host in hosts {
            self.mark_style_subtree_dirty(host);
        }
        self.rare_doc_mut().has_new_shadow_rules = true;
    }

    #[inline]
    fn is_slot(&self, node: NodeId) -> bool {
        self.html_tag(node) == Some(&local_name!("slot"))
    }

    fn holds_slot(&self, root: NodeId) -> bool {
        if self.is_slot(root) {
            return true;
        }
        let mut stack = Vec::new();
        self.push_children(root, &mut stack);
        while let Some(node) = stack.pop() {
            if self.is_slot(node) {
                return true;
            }
            self.push_children(node, &mut stack);
        }
        false
    }

    /// Have the slots filled again that `child` can matter for, as it comes into `parent`, leaves
    /// it or changes one of the attributes that slots go by.
    pub(crate) fn mark_slots_dirty(&mut self, parent: NodeId, child: NodeId) {
        if !self.has_shadow_roots() {
            return;
        }
        if let Some(shadow) = self.element(parent).and_then(|el| el.shadow_root()) {
            self.mark_shadow_root_dirty(shadow);
        }
        if !self.holds_slot(child) {
            return;
        }
        let links = self.links(parent);
        let is_root = links.is_some_and(|links| links.kind == NodeKind::ShadowRoot);
        let shadow = is_root.then_some(parent);
        if let Some(shadow) = shadow.or_else(|| self.containing_shadow_root_for(parent)) {
            self.mark_shadow_root_dirty(shadow);
        }
    }

    pub(crate) fn mark_slots_dirty_for_attr(&mut self, node: NodeId) {
        if let Some(parent) = self.links(node).and_then(|links| links.parent) {
            self.mark_slots_dirty(parent, node);
        }
    }

    /// Restyle for `slot` having other nodes than `before`. Those that it now has inherit from it
    /// and match its `::slotted()` rules, and its own children show up only while it has none.
    pub(crate) fn restyle_for_slot_change(&mut self, slot: NodeId, before: &[NodeId]) {
        let assigned = self.slot_assignments.get(&slot);
        let assigned = assigned.cloned().unwrap_or_default();
        if self.is_auto_dir_scope(slot) {
            self.mark_slot_style_path_dirty(slot);
        }
        if assigned.is_empty() != before.is_empty() {
            self.mark_style_subtree_dirty(slot);
            return;
        }
        let before: FxHashSet<NodeId> = before.iter().copied().collect();
        for node in assigned {
            if !before.contains(&node) && self.element(node).is_some() {
                self.mark_style_subtree_dirty(node);
            }
        }
    }

    /// The slot that takes `node`, the one that takes that slot, and so on.
    pub(crate) fn slots_around(&self, node: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        let slot_of = move |node: &NodeId| self.assigned_slot.get(node).copied();
        successors(slot_of(&node), slot_of)
    }

    /// Restyle the slots with `dir=auto` that `node` is in. Their direction follows its text.
    pub(crate) fn mark_auto_dir_slots(&mut self, node: NodeId) {
        if self.assigned_slot.is_empty() {
            return;
        }
        let slots = self.slots_around(node);
        let slots: Vec<NodeId> = slots.filter(|&slot| self.is_auto_dir_scope(slot)).collect();
        for slot in slots {
            self.mark_slot_style_path_dirty(slot);
        }
    }

    /// Whether an element that only has `node` in it matches `:empty`.
    fn is_blank(&self, node: NodeId) -> bool {
        self.links(node).is_none_or(|links| match links.kind {
            NodeKind::Element => false,
            NodeKind::Text => self.text(node).is_none_or(str::is_empty),
            _ => true,
        })
    }

    /// Whether a host starts or stops to match `:empty` as `child` comes or goes. Unlike other
    /// elements, a host can have rules that lead from there to what is inside of it.
    pub(crate) fn is_emptied_or_filled_host(&self, parent: NodeId, child: NodeId) -> bool {
        if self
            .element(parent)
            .is_none_or(|el| el.shadow_root().is_none())
        {
            return false;
        }
        let first = self.links(parent).and_then(|links| links.first_child());
        let mut children = successors(first, |&id| self.links(id)?.next_sibling);
        children.all(|id| id == child || self.is_blank(id))
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod tag_tests {
    use crate::{Document, NamespaceId};
    use markup5ever::LocalName;

    #[test]
    fn slot_tag_list_matches_only_html_slots() {
        let mut doc = Document::new();
        for (ns, tag, want) in [
            (NamespaceId::Html, "slot", true),
            (NamespaceId::Html, "div", false),
            (NamespaceId::Svg, "slot", false),
        ] {
            let node = doc.create_element(LocalName::from(tag), ns, None);
            assert_eq!(doc.is_slot(node), want, "{tag} {ns:?}");
        }
    }
}

#[cfg(test)]
mod slot_restyle_tests {
    use crate::{Document, NamespaceId, ShadowRootMode};
    use markup5ever::LocalName;

    #[test]
    fn an_unslotted_node_loses_the_style_of_its_slot() {
        let mut doc = Document::from_html(
            "<!doctype html><body><div id=h><span id=a>a</span><span id=b>b</span></div>",
        );
        let h = doc.get_element_by_id("h").expect("host");
        let a = doc.get_element_by_id("a").expect("a");
        let b = doc.get_element_by_id("b").expect("b");
        let shadow = doc.attach_shadow(h, ShadowRootMode::Open).expect("shadow");
        doc.add_shadow_stylesheet(
            shadow,
            "slot{color:rgb(0,0,255)}::slotted(#a){color:rgb(255,0,0)}\
             slot[name=second]{color:rgb(0,0,255)}",
        );
        let first = doc.create_element(LocalName::from("slot"), NamespaceId::Html, None);
        assert!(doc.append_child(shadow, first));
        let second = doc.create_element(LocalName::from("slot"), NamespaceId::Html, None);
        assert!(doc.set_attr(
            second,
            LocalName::from("name"),
            NamespaceId::None,
            None,
            "second"
        ));
        assert!(doc.append_child(shadow, second));
        assert!(doc.set_attr(
            b,
            LocalName::from("slot"),
            NamespaceId::None,
            None,
            "second"
        ));
        doc.resolve_styles();
        let color = |doc: &Document, node| *doc.computed_style(node).expect("style").get_color();
        let red = style::color::AbsoluteColor::srgb_legacy(255, 0, 0, 1.0);
        let blue = style::color::AbsoluteColor::srgb_legacy(0, 0, 255, 1.0);
        assert_eq!(doc.assigned_slot(a), Some(first));
        assert_eq!(color(&doc, a), red);
        assert_eq!(color(&doc, b), blue);

        doc.remove_node(first);
        doc.resolve_styles();
        assert_eq!(doc.assigned_slot(a), None);
        let style = doc.computed_style(a);
        assert!(style.is_none(), "it is not in the flat tree");
        assert_eq!(doc.assigned_slot(b), Some(second));
        assert_eq!(
            color(&doc, b),
            blue,
            "a sibling in another slot keeps its style"
        );
    }
}
