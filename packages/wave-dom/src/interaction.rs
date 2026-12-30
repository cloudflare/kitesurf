//! Element state, focus, hover, active and text-selection state.
use crate::Document;
use crate::element::{EL_CONTENTEDITABLE, EL_IS_LINK};
use crate::names::{TAG_PLAIN_STATE, TAG_STATE_CONTROL};
use crate::{Damage, ElementState, NodeId, TextSelection, managed_static_state, static_element_state};
use markup5ever::LocalName;

/// Tags whose validity refresh also updates the form control state.
pub(super) fn is_state_control_tag(name: &LocalName) -> bool {
    matches!(&**name, "input" | "select" | "textarea" | "button")
}

/// The state an element shows: the bits it keeps, its static part and its dynamic part.
fn combined_state(
    old_state: ElementState,
    static_state: ElementState,
    dynamic: ElementState,
) -> ElementState {
    let mut new_state = old_state;
    new_state.remove(managed_static_state());
    if !static_state.contains(ElementState::UNVISITED) && !dynamic.contains(ElementState::VISITED) {
        new_state.remove(ElementState::VISITED);
    }
    new_state.insert(static_state);
    new_state.insert(dynamic);
    new_state
}

impl Document {
    /// Whether any stylesheet rule depends on the given element state bits.
    fn style_depends_on_state(&self, state: ElementState) -> bool {
        if self.stylist.iter_origins().any(|(data, _)| {
            data.has_state_dependency(state) || data.has_nth_of_state_dependency(state)
        }) {
            return true;
        }
        let count = self.shadows.len() as u32;
        for index in 0..count {
            let Some(data) = self.shadows.get(index) else {
                continue;
            };
            if data.cascade_data.has_state_dependency(state)
                || data.cascade_data.has_nth_of_state_dependency(state)
            {
                return true;
            }
        }
        false
    }

    /// Set or clear dynamic element state bits used by pseudo-class matching.
    pub fn set_element_state(&mut self, node: NodeId, state: ElementState, enabled: bool) -> bool {
        if self.element(node).is_none() {
            return false;
        }
        let depends = self.style_depends_on_state(state);
        let state_changed = self
            .element(node)
            .is_some_and(|el| el.state().contains(state) != enabled);
        let precise = depends && (!state_changed || self.snapshot_before_change(node, None));
        let remove_entry = {
            let rare = self.rare_doc_mut();
            let entry = rare
                .dynamic_state
                .entry(node)
                .or_insert_with(ElementState::empty);
            if enabled {
                entry.insert(state);
            } else {
                entry.remove(state);
            }
            entry.is_empty()
        };
        if remove_entry {
            if let Some(rare) = self.rare_doc.as_mut() {
                rare.dynamic_state.remove(&node);
            }
        }
        let Some(el) = self.element_mut(node) else {
            return false;
        };
        let mut current = el.state();
        if enabled {
            current.insert(state);
        } else {
            current.remove(state);
        }
        el.set_state(current);
        if depends {
            self.mark_node_dirty(node, true, true);
            if !precise {
                self.mark_style_change_at(node);
            }
            self.damage
                .insert(Damage::STYLE | Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
        }
        true
    }

    fn nearest_element_ancestor(&self, node: NodeId) -> Option<NodeId> {
        let mut current = Some(node);
        while let Some(id) = current {
            if self.element(id).is_some() {
                return Some(id);
            }
            current = self.links(id).and_then(|links| links.parent);
        }
        None
    }

    fn element_chain(&self, node: Option<NodeId>) -> Vec<NodeId> {
        let mut chain = Vec::new();
        let mut current = node;
        while let Some(id) = current {
            if self.element(id).is_none() {
                break;
            }
            chain.push(id);
            current = self.links(id).and_then(|links| links.parent);
        }
        chain
    }

    fn update_state_chain(
        &mut self,
        old: Option<NodeId>,
        new: Option<NodeId>,
        state: ElementState,
    ) {
        let old_chain = self.element_chain(old);
        let new_chain = self.element_chain(new);
        for id in old_chain.iter().copied() {
            if !new_chain.contains(&id) {
                self.set_element_state(id, state, false);
            }
        }
        for id in new_chain.iter().copied() {
            if !old_chain.contains(&id) {
                self.set_element_state(id, state, true);
            }
        }
    }

    /// Clear focus, hover and active state chains when `removed` holds their node, while the
    /// ancestors of the removed subtree can still be walked.
    pub(super) fn clear_states_under(&mut self, removed: NodeId) {
        let under = |doc: &Self, node: NodeId| {
            let mut current = Some(node);
            while let Some(id) = current {
                if id == removed {
                    return true;
                }
                current = doc.links(id).and_then(|links| links.parent);
            }
            false
        };
        let Some(rare) = self.rare_doc.as_deref() else {
            return;
        };
        let (focus, hover, active) = (rare.focus_node, rare.hover_node, rare.active_node);
        if let Some(node) = focus.filter(|&node| under(self, node)) {
            self.set_element_state(node, ElementState::FOCUS | ElementState::FOCUSRING, false);
            self.update_state_chain(Some(node), None, ElementState::FOCUS_WITHIN);
            self.rare_doc_mut().focus_node = None;
        }
        if let Some(node) = hover.filter(|&node| under(self, node)) {
            self.update_state_chain(Some(node), None, ElementState::HOVER);
            self.rare_doc_mut().hover_node = None;
        }
        if let Some(node) = active.filter(|&node| under(self, node)) {
            self.update_state_chain(Some(node), None, ElementState::ACTIVE);
            self.rare_doc_mut().active_node = None;
        }
    }

    /// Move focus to `node`, updating `:focus` and `:focus-within`.
    pub fn set_focus_to(&mut self, node: NodeId) -> bool {
        let Some(node) = self.nearest_element_ancestor(node) else {
            return false;
        };
        if !self.is_in_document(node) {
            return false;
        }
        let old = self.rare_doc.as_deref().and_then(|rare| rare.focus_node);
        if old == Some(node) {
            return false;
        }
        if let Some(old) = old {
            self.set_element_state(old, ElementState::FOCUS | ElementState::FOCUSRING, false);
            self.update_state_chain(Some(old), None, ElementState::FOCUS_WITHIN);
        }
        self.set_element_state(node, ElementState::FOCUS | ElementState::FOCUSRING, true);
        self.update_state_chain(None, Some(node), ElementState::FOCUS_WITHIN);
        self.rare_doc_mut().focus_node = Some(node);
        true
    }

    /// Return the explicitly focused node, if any.
    #[inline]
    pub fn get_focussed_node_id(&self) -> Option<NodeId> {
        self.rare_doc.as_deref().and_then(|rare| rare.focus_node)
    }

    /// Clear focus and its pseudo-class states.
    pub fn clear_focus(&mut self) {
        let Some(node) = self
            .rare_doc
            .as_mut()
            .and_then(|rare| rare.focus_node.take())
        else {
            return;
        };
        self.set_element_state(node, ElementState::FOCUS | ElementState::FOCUSRING, false);
        self.update_state_chain(Some(node), None, ElementState::FOCUS_WITHIN);
    }

    /// Set the hovered node, updating `:hover` on it and its ancestors.
    pub fn set_hover_node(&mut self, node: impl Into<Option<NodeId>>) -> bool {
        let new = node.into().and_then(|id| self.nearest_element_ancestor(id));
        let old = self.rare_doc.as_deref().and_then(|rare| rare.hover_node);
        if old == new {
            return false;
        }
        self.update_state_chain(old, new, ElementState::HOVER);
        self.rare_doc_mut().hover_node = new;
        self.style_depends_on_state(ElementState::HOVER)
    }

    /// Clear hover state from the document.
    pub fn clear_hover(&mut self) -> bool {
        self.set_hover_node(Option::<NodeId>::None)
    }

    /// Set the active node, updating `:active` on it and its ancestors.
    pub fn set_active_node(&mut self, node: impl Into<Option<NodeId>>) -> bool {
        let new = node.into().and_then(|id| self.nearest_element_ancestor(id));
        let old = self.rare_doc.as_deref().and_then(|rare| rare.active_node);
        if old == new {
            return false;
        }
        self.update_state_chain(old, new, ElementState::ACTIVE);
        self.rare_doc_mut().active_node = new;
        true
    }

    /// Set the DOM text selection range.
    pub fn set_dom_selection(
        &mut self,
        anchor: NodeId,
        anchor_offset: usize,
        focus: NodeId,
        focus_offset: usize,
    ) -> bool {
        if self.links(anchor).is_none() || self.links(focus).is_none() {
            self.clear_text_selection();
            return false;
        }
        self.rare_doc_mut().text_selection = Some(TextSelection {
            anchor,
            anchor_offset,
            focus,
            focus_offset,
        });
        self.damage.insert(Damage::PAINT);
        true
    }

    /// Clear the DOM text selection range.
    pub fn clear_text_selection(&mut self) {
        let had = self
            .rare_doc
            .as_mut()
            .and_then(|rare| rare.text_selection.take())
            .is_some();
        if had {
            self.damage.insert(Damage::PAINT);
        }
    }

    /// Return the current DOM text selection range.
    #[inline]
    pub fn text_selection(&self) -> Option<TextSelection> {
        self.rare_doc
            .as_deref()
            .and_then(|rare| rare.text_selection)
    }
    /// The state that selectors have to see, which the element may not have yet.
    /// This is `None` for a node that is no element.
    pub(super) fn state_now(&self, node: NodeId) -> Option<ElementState> {
        let el = self.element(node)?;
        let static_state = static_element_state(self, node, el);
        Some(combined_state(
            el.state(),
            static_state,
            self.dynamic_state(node),
        ))
    }

    /// Dynamic state bits of `node`, read without probing the map while nothing is recorded.
    fn dynamic_state(&self, node: NodeId) -> ElementState {
        let Some(rare) = self.rare_doc.as_deref() else {
            return ElementState::empty();
        };
        if rare.dynamic_state.is_empty() {
            return ElementState::empty();
        }
        rare.dynamic_state
            .get(&node)
            .copied()
            .unwrap_or_else(ElementState::empty)
    }

    pub(super) fn refresh_element_state(&mut self, node: NodeId) -> bool {
        // Almost every element is a plain-state tag with no link or editable bit, so its state
        // is the constant DEFINED|READONLY and one borrow of its word settles it.
        let Some(el) = self.element(node) else {
            return false;
        };
        let old_state = el.state();
        let plain = el.flags & (EL_IS_LINK | EL_CONTENTEDITABLE) == 0
            && el.ns().is_html()
            && self.attr_pool.names.has(el.name, TAG_PLAIN_STATE);
        let static_state = if plain {
            ElementState::DEFINED | ElementState::READONLY
        } else {
            static_element_state(self, node, el)
        };
        let new_state = combined_state(old_state, static_state, self.dynamic_state(node));
        let is_control = el.ns().is_html() && self.attr_pool.names.has(el.name, TAG_STATE_CONTROL);
        let invalid = new_state.contains(ElementState::INVALID);
        let changed = old_state != new_state;
        if changed {
            if let Some(el) = self.element_mut(node) {
                el.set_state(new_state);
            }
        }
        if is_control && self.set_control_invalid(node, invalid) {
            self.rare_doc_mut().form_validity_dirty = true;
        }
        if let Some(rare) = self.rare_doc.as_mut() {
            if !rare.parse_state_pending.is_empty() {
                rare.parse_state_pending.remove(&node);
            }
        }
        changed
    }

    pub(super) fn refresh_state_and_mark(&mut self, node: NodeId) {
        let mark = self.links(node).is_some_and(|links| links.parent.is_some());
        let precise = mark && self.snapshot_before_change(node, None);
        if self.refresh_element_state(node) && mark {
            if precise {
                self.mark_node_dirty(node, true, true);
            } else {
                self.mark_style_change_at(node);
            }
        }
    }

    /// Give the state to parsed elements that never reached an insert.
    pub(super) fn flush_parse_state(&mut self) {
        let pending = match self.rare_doc.as_mut() {
            Some(rare) if !rare.parse_state_pending.is_empty() => {
                std::mem::take(&mut rare.parse_state_pending)
            }
            _ => return,
        };
        for id in pending {
            if self.links(id).is_some() && self.element(id).is_some() {
                self.refresh_element_state(id);
            }
        }
    }
}

#[cfg(test)]
mod tests;
