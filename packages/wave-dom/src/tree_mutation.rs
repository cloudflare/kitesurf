//! Child-list mutation: linking, insertion, removal and detach.
use crate::Document;
use crate::flat_tree;
use crate::child_changes::RemovedChild;
use crate::child_lists::{ChildChange, Neighbors};
use crate::{Damage, Emptied, InsertPos, NodeId, NodeKind, always_makes_box, is_style_element};
use markup5ever::local_name;

impl Document {
    pub(super) fn containing_shadow_root_for(&self, node: NodeId) -> Option<NodeId> {
        flat_tree::containing_shadow_root(self, node)
    }

    fn can_link_child(&self, parent: NodeId, child: NodeId) -> bool {
        if parent == child || child == self.root {
            return false;
        }
        if self.links(parent).is_none() || self.links(child).is_none() {
            return false;
        }
        let Some(child_links) = self.links(child) else {
            return false;
        };
        if matches!(child_links.kind, NodeKind::Document | NodeKind::ShadowRoot) {
            return false;
        }
        let mut current = Some(parent);
        while let Some(id) = current {
            if id == child {
                return false;
            }
            let Some(links) = self.links(id) else {
                break;
            };
            current = if let Some(&slot) = self.assigned_slot.get(&id) {
                Some(slot)
            } else if let Some(parent_id) = links.parent {
                Some(parent_id)
            } else if links.kind == NodeKind::ShadowRoot {
                self.shadow_root_data(id).map(|data| data.host)
            } else {
                None
            };
        }
        true
    }

    /// Append `child` as the last child of `parent`, detaching it from any prior parent.
    pub fn append_child(&mut self, parent: NodeId, child: NodeId) -> bool {
        self.insert_node(parent, child, InsertPos::Tail)
    }

    /// Insert `child` under `parent` at `pos`, detaching it from any prior parent.
    fn insert_node(&mut self, parent: NodeId, child: NodeId, pos: InsertPos) -> bool {
        if !self.can_link_child(parent, child) {
            return false;
        }
        let old_parent = self.links(child).and_then(|links| links.parent);
        let old_removed = old_parent.map(|_| self.removed_child(child));
        let old_neighbors = old_parent.map(|old| self.neighbors_before_removal(old, child));
        let leaves_field = old_parent.is_some_and(|old| self.is_text_of_field(old, child));
        let removed_boxes = old_parent.is_some() && !leaves_field && self.node_makes_boxes(child);
        if old_parent.is_some() {
            self.invalidate_relative_selectors_for_removal(child);
            self.drop_style_snapshots_in_subtree(child);
        }
        self.detach_links(child);
        self.purge_slot_maps_for_subtree(child);
        if old_parent.is_some() {
            self.remove_all_stylesheets_in_subtree(child);
        }
        match pos {
            InsertPos::Tail => self.link_child_at_tail(parent, child),
            InsertPos::Before(reference) => self.link_before(reference, child),
        }
        self.adjust_connected_styles_on_insert(old_parent, parent, child);
        self.mark_slots_dirty(parent, child);
        if let Some(old) = old_parent {
            self.mark_slots_dirty(old, child);
        }
        self.refresh_inserted_inherited_states(parent, child);
        self.note_form_validity_insert(parent, old_parent, child);
        let skip_option_refresh = old_parent.is_none()
            && self.is_html_tag(parent, &local_name!("select"))
            && self.is_html_tag(child, &local_name!("option"))
            && !self.node_in_disabled_form_context(parent);
        if !skip_option_refresh && self.element(child).is_some() {
            self.refresh_element_state(child);
        }
        self.mark_child_inserted(parent, child);
        if let Some(old) = old_parent {
            self.mark_child_removed(old, child, old_neighbors.unwrap_or_default());
        }
        self.invalidate_relative_selectors_for_insertion(child);
        self.after_child_list_change(parent, old_parent, child);
        self.update_control_after_child_insert(parent, child);
        if let Some(old) = old_parent {
            self.update_control_after_child_remove(old, child);
        }
        self.maybe_refresh_base_after_insert(child, matches!(pos, InsertPos::Tail));
        if let Some((old, removed)) = old_parent.zip(old_removed).filter(|_| !leaves_field) {
            self.note_removed_child(old, removed, removed_boxes);
        }
        if !self.is_text_of_field(parent, child) {
            match pos {
                InsertPos::Tail => self.mark_append_damage(parent, child, old_parent.is_none()),
                InsertPos::Before(_) => self.note_new_child(parent, child),
            }
        }
        self.sync_url_target_after_move(child);
        true
    }

    /// The text in `parent` if it is the only child and sure to have a box. The children of a
    /// shadow host do not count, because a slot has to take them before they show up.
    fn only_text(&self, parent: NodeId) -> Option<NodeId> {
        let is_host = self.element(parent)?.shadow_root().is_some();
        let child = self.links(parent)?.first_child()?;
        let links = self.links(child)?;
        let is_only_text = links.kind == NodeKind::Text && links.next_sibling.is_none();
        let has_box = self.text(child).is_some_and(always_makes_box);
        (is_only_text && has_box && !is_host).then_some(child)
    }

    pub(super) fn emptied(&self) -> Option<Emptied> {
        self.rare_doc.as_deref()?.emptied
    }

    pub(crate) fn has_emptied_element(&self) -> bool {
        self.emptied().is_some()
    }

    /// `textContent` takes the only text out of an element to put another in, and then all boxes
    /// stay. Until that text is there, `damage` adds what taking out the first one does to them.
    fn mark_removal_damage(
        &mut self,
        parent: Option<NodeId>,
        removed: RemovedChild,
        emptied: Option<Emptied>,
        removed_boxes: bool,
    ) {
        if emptied.is_none() || self.emptied().is_some() {
            if let Some(parent) = parent {
                self.note_removed_child(parent, removed, removed_boxes);
            }
            return;
        }
        self.rare_doc_mut().emptied = emptied;
        self.keep_damage();
        self.damage.insert(Damage::TEXT);
    }

    fn mark_append_damage(&mut self, parent: NodeId, child: NodeId, was_detached: bool) {
        let is_only_text = was_detached && self.only_text(parent) == Some(child);
        let emptied = self.emptied().filter(|emptied| emptied.parent == parent);
        let Some(emptied) = emptied.filter(|_| is_only_text) else {
            self.note_new_child(parent, child);
            return;
        };
        self.rare_doc_mut().emptied = None;
        self.keep_damage();
        self.damage.insert(Damage::TEXT);
        if self.damage.contains(Damage::CONSTRUCT_BOX) {
            return;
        }
        let texts = &mut self.rare_doc_mut().replaced_texts;
        let laid_out = texts.remove(&emptied.text).unwrap_or(emptied.text);
        texts.insert(child, laid_out);
    }

    /// Texts that took the place of another since the last layout, as the node that layout saw and
    /// the node that is there now. Only meaningful while no damage asks for new boxes.
    pub fn replaced_texts(&self) -> impl Iterator<Item = (NodeId, NodeId)> + '_ {
        let rare = self.rare_doc.as_deref().into_iter();
        rare.flat_map(|rare| rare.replaced_texts.iter().map(|(&new, &old)| (old, new)))
    }

    /// Forget the replaced texts. The caller has given their boxes to the new ones, and the old
    /// nodes may be in use elsewhere by the next layout.
    pub fn clear_replaced_texts(&mut self) {
        if let Some(rare) = self.rare_doc.as_deref_mut() {
            rare.replaced_texts.clear();
        }
    }

    pub(super) fn link_child_at_tail(&mut self, parent: NodeId, child: NodeId) {
        let first = self.links(parent).and_then(|links| links.first_child());
        if let Some(first) = first {
            let last = self
                .links(first)
                .and_then(|links| links.prev_sibling_raw)
                .unwrap_or(first);
            if last == first {
                if let Some(first_links) = self.links_mut(first) {
                    first_links.next_sibling = Some(child);
                    first_links.prev_sibling_raw = Some(child);
                }
            } else if let Some(last_links) = self.links_mut(last) {
                last_links.next_sibling = Some(child);
                if let Some(first_links) = self.links_mut(first) {
                    first_links.prev_sibling_raw = Some(child);
                }
            }
            if let Some(child_links) = self.links_mut(child) {
                child_links.parent = Some(parent);
                child_links.prev_sibling_raw = Some(last);
                child_links.next_sibling = None;
            }
            return;
        }
        if let Some(parent_links) = self.links_mut(parent) {
            parent_links.set_first_child(Some(child));
        }
        if let Some(child_links) = self.links_mut(child) {
            child_links.parent = Some(parent);
            child_links.prev_sibling_raw = Some(child);
            child_links.next_sibling = None;
        }
    }

    fn after_child_list_change(
        &mut self,
        parent: NodeId,
        old_parent: Option<NodeId>,
        child: NodeId,
    ) {
        if is_style_element(self, parent) {
            self.update_style_element(parent);
        }
        if let Some(old) = old_parent {
            if is_style_element(self, old) {
                self.update_style_element(old);
            }
        }
        self.update_style_elements_in_subtree(child);
    }

    /// Append a freshly created `child` at `parent`'s tail without detach or damage.
    pub(crate) fn append_fresh_child(&mut self, parent: NodeId, child: NodeId) {
        self.insert_fresh_node(parent, child, InsertPos::Tail);
    }

    /// Insert a freshly created `child` under `parent` at `pos` without detach or damage.
    fn insert_fresh_node(&mut self, parent: NodeId, child: NodeId, pos: InsertPos) {
        if self.links(parent).is_none() || self.links(child).is_none() {
            return;
        }
        debug_assert!(self.links(child).is_some_and(|l| l.parent.is_none()));
        match pos {
            InsertPos::Tail => self.link_child_at_tail(parent, child),
            InsertPos::Before(reference) => {
                self.link_before(reference, child);
                self.forget_last_index(parent);
            }
        }
        self.mark_slots_dirty(parent, child);
        self.adjust_connected_styles_on_insert(None, parent, child);
        self.refresh_inserted_inherited_states(parent, child);
        self.note_form_validity_insert(parent, None, child);
        if self.element(child).is_some() {
            self.refresh_element_state(child);
        }
        self.mark_control_dirty_for_parent(parent);
        self.maybe_sync_inserted_selectedcontent(parent, child);
        self.maybe_refresh_base_after_insert(child, matches!(pos, InsertPos::Tail));
    }

    /// Insert `child` immediately before `reference` under `reference`'s parent.
    pub fn insert_before(&mut self, reference: NodeId, child: NodeId) -> bool {
        if reference == child {
            return false;
        }
        let Some(parent) = self.links(reference).and_then(|links| links.parent) else {
            return false;
        };
        self.insert_node(parent, child, InsertPos::Before(reference))
    }

    fn link_before(&mut self, reference: NodeId, child: NodeId) {
        let Some(parent) = self.links(reference).and_then(|links| links.parent) else {
            return;
        };
        let prev = self.prev_sibling(reference);
        let prev_raw = if let Some(prev_id) = prev {
            if let Some(prev_links) = self.links_mut(prev_id) {
                prev_links.next_sibling = Some(child);
            }
            Some(prev_id)
        } else {
            let last = self.last_child(parent);
            if let Some(parent_links) = self.links_mut(parent) {
                parent_links.set_first_child(Some(child));
            }
            last
        };
        if let Some(child_links) = self.links_mut(child) {
            child_links.parent = Some(parent);
            child_links.prev_sibling_raw = prev_raw;
            child_links.next_sibling = Some(reference);
        }
        if let Some(ref_links) = self.links_mut(reference) {
            ref_links.prev_sibling_raw = Some(child);
        }
    }

    pub(crate) fn insert_fresh_before(&mut self, reference: NodeId, child: NodeId) {
        if reference == child {
            return;
        }
        let Some(parent) = self.links(reference).and_then(|links| links.parent) else {
            return;
        };
        self.insert_fresh_node(parent, child, InsertPos::Before(reference));
    }

    /// Detach `node` from its parent without freeing it.
    pub fn detach_node(&mut self, node: NodeId) {
        let _ = self.remove_node_inner(node, None);
    }

    fn can_bulk_detach_children(&self, parent: NodeId) -> bool {
        if self.is_html_tag(parent, &local_name!("select"))
            || self.is_html_tag(parent, &local_name!("optgroup"))
            || self.is_html_tag(parent, &local_name!("textarea"))
            || self.is_html_tag(parent, &local_name!("input"))
            || self.is_html_tag(parent, &local_name!("style"))
        {
            return false;
        }
        if self.has_shadow_roots()
            || !self.assigned_slot.is_empty()
            || !self.slot_assignments.is_empty()
            || self.style_snapshots.is_some()
        {
            return false;
        }
        if let Some(rare) = self.rare_doc.as_deref() {
            if rare.has_has_selector
                || rare.contenteditable_attr_count != 0
                || rare.style_elements != 0
                || !rare.url_fragment_names.is_empty()
                || !rare.unparsed_styles.is_empty()
                || rare
                    .first_base_href
                    .is_some_and(|b| self.is_descendant_of(b, parent, false))
            {
                return false;
            }
        }
        !self.has_owned_stylesheet_under(parent, false)
    }

    /// Detach every child of `parent`, returning the detached direct children in order.
    pub fn detach_all_children(&mut self, parent: NodeId) -> Vec<NodeId> {
        let Some(first) = self.links(parent).and_then(|links| links.first_child()) else {
            return Vec::new();
        };
        let second = self.links(first).and_then(|links| links.next_sibling);
        if second.is_none() || !self.can_bulk_detach_children(parent) {
            let mut detached = Vec::new();
            while let Some(child) = self.links(parent).and_then(|links| links.first_child()) {
                self.detach_node(child);
                detached.push(child);
            }
            return detached;
        }
        let mut removed_boxes = false;
        let mut cur = Some(first);
        while let Some(child) = cur {
            if self.node_makes_boxes(child) {
                removed_boxes = true;
                break;
            }
            cur = self.links(child).and_then(|links| links.next_sibling);
        }
        let mut detached = Vec::new();
        if let Some(parent_links) = self.links_mut(parent) {
            parent_links.set_first_child(None);
        }
        let mut cur = Some(first);
        while let Some(child) = cur {
            detached.push(child);
            if let Some(links) = self.links_mut(child) {
                cur = links.next_sibling;
                links.parent = None;
                links.prev_sibling_raw = None;
                links.next_sibling = None;
            } else {
                break;
            }
        }
        for &child in &detached {
            self.mark_node_dirty(child, true, true);
        }
        self.mark_child_list_dirty(parent);
        self.restyle_for_emptied_parent(parent);
        self.note_child_change(parent, None, removed_boxes);
        detached
    }

    /// Mark what `child` changes in its new parent. The content of a text field has no boxes, so
    /// only selectors such as `:empty` can tell there.
    fn mark_child_inserted(&mut self, parent: NodeId, child: NodeId) {
        let change = ChildChange::Inserted;
        if self.is_text_of_field(parent, child) {
            self.restyle_for_child_list_change(parent, child, change);
            return;
        }
        self.mark_child_list_dirty(parent);
        self.mark_inserted_dirty(child);
        self.mark_child_list_change(parent, child, change);
    }

    /// Mark what `child` leaves behind in its old parent. A text field had no boxes for its
    /// content, so none have to go.
    fn mark_child_removed(&mut self, parent: NodeId, child: NodeId, neighbors: Neighbors) {
        let change = ChildChange::Removed(neighbors);
        if self.is_text_of_field(parent, child) {
            self.restyle_for_child_list_change(parent, child, change);
            return;
        }
        self.mark_child_list_dirty(parent);
        self.mark_child_list_change(parent, child, change);
    }

    fn emptied_by_removal(&self, text: NodeId) -> Option<Emptied> {
        let parent = self.links(text)?.parent?;
        (self.only_text(parent) == Some(text)).then_some(Emptied { parent, text })
    }

    /// Detach `node` and free its entire subtree from the arenas.
    pub fn remove_node(&mut self, node: NodeId) {
        let _ = self.remove_node_inner(node, Some(&mut |_| {}));
    }

    /// Detach and free `node`'s subtree, reporting every freed node to `on_drop`.
    pub fn remove_and_drop_node_with(
        &mut self,
        node: NodeId,
        on_drop: &mut dyn FnMut(NodeId),
    ) -> bool {
        self.remove_node_inner(node, Some(on_drop))
    }

    /// Remove `node` from its parent, freeing the subtree when `on_drop` is given.
    fn remove_node_inner(&mut self, node: NodeId, on_drop: Option<&mut dyn FnMut(NodeId)>) -> bool {
        if node == self.root || self.links(node).is_none() {
            return false;
        }
        self.flush_pending_inline_style(node);
        let old_parent = self.links(node).and_then(|links| links.parent);
        let leaves_field = old_parent.is_some_and(|old| self.is_text_of_field(old, node));
        let removed_boxes = !leaves_field && self.node_makes_boxes(node);
        let (removed, emptied) = (self.removed_child(node), self.emptied_by_removal(node));
        let old_neighbors = old_parent.map(|old| self.neighbors_before_removal(old, node));
        self.clear_states_under(node);
        self.invalidate_relative_selectors_for_removal(node);
        self.drop_style_snapshots_in_subtree(node);
        self.subtract_connected_styles(node);
        self.detach_links(node);
        self.purge_slot_maps_for_subtree(node);
        self.remove_all_stylesheets_in_subtree(node);
        self.propagate_contenteditable(node, false);
        self.note_form_validity_remove(node);
        if let Some(parent) = old_parent {
            self.mark_slots_dirty(parent, node);
        }
        self.mark_node_dirty(node, true, true);
        if let Some(parent) = old_parent {
            self.mark_child_removed(parent, node, old_neighbors.unwrap_or_default());
        }
        self.after_child_list_change(old_parent.unwrap_or(node), old_parent, node);
        if let Some(parent) = old_parent {
            self.update_control_after_child_remove(parent, node);
        }
        self.maybe_refresh_base_after_removal(node);
        let freeing = on_drop.is_some();
        if let Some(on_drop) = on_drop {
            self.free_subtree(node, on_drop);
            if old_parent == Some(self.root)
                && self
                    .links(self.root)
                    .and_then(|links| links.first_child())
                    .is_none()
            {
                self.clear_style_snapshots();
            }
        }
        if !leaves_field {
            self.mark_removal_damage(old_parent, removed, emptied, removed_boxes);
        }
        if freeing {
            self.sync_url_target_if_dirty();
        } else {
            self.sync_url_target_after_move(node);
        }
        true
    }
}
