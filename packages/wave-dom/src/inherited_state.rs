//! Inherited element state: contenteditable and disabled form context.
use crate::element::EL_CONTENTEDITABLE;
use crate::{
    Document, LocalName, NamespaceId, NodeId, NodeKind, is_form_control_element, select_ancestor,
};
use markup5ever::local_name;

impl Document {
    pub(super) fn handle_attr_descendant_state_refresh(
        &mut self,
        node: NodeId,
        local: &LocalName,
        ns: NamespaceId,
    ) {
        if ns != NamespaceId::None {
            return;
        }
        if !matches!(
            &**local,
            "contenteditable" | "disabled" | "multiple" | "required" | "selected"
        ) {
            return;
        }
        let Some(el) = self.element(node) else {
            return;
        };
        if !el.ns().is_html() {
            return;
        }
        let name: &str = self.tag_name(el);
        if local == &local_name!("contenteditable") {
            self.handle_contenteditable_attr_change(node);
            return;
        }
        if local == &local_name!("disabled") && name == "fieldset" {
            self.refresh_descendant_states(node, false);
            return;
        }
        if local == &local_name!("disabled") && name == "optgroup" {
            self.refresh_descendant_states(node, false);
            if let Some(select) = select_ancestor(self, node) {
                self.refresh_select_and_options(select);
            }
            return;
        }
        if name == "select" && matches!(&**local, "multiple" | "disabled" | "required") {
            self.refresh_select_and_options(node);
            return;
        }
        if matches!(name, "optgroup" | "option") && matches!(&**local, "selected" | "disabled") {
            if let Some(select) = select_ancestor(self, node) {
                self.refresh_select_and_options(select);
            }
        }
    }

    #[inline]
    pub fn has_contenteditable_attr(&self) -> bool {
        self.rare_doc
            .as_ref()
            .is_some_and(|rare| rare.contenteditable_attr_count != 0)
    }

    fn own_contenteditable_state(&self, node: NodeId) -> Option<bool> {
        let el = self.element(node)?;
        if !el.ns().is_html() {
            return None;
        }
        let value = self.attr(node, &local_name!("contenteditable"))?;
        let value = value.trim();
        if value.is_empty()
            || value.eq_ignore_ascii_case("true")
            || value.eq_ignore_ascii_case("plaintext-only")
        {
            return Some(true);
        }
        if value.eq_ignore_ascii_case("false") {
            return Some(false);
        }
        None
    }

    fn effective_parent_contenteditable(&self, parent: NodeId) -> bool {
        let Some(links) = self.links(parent) else {
            return false;
        };
        if links.kind != NodeKind::Element {
            return false;
        }
        self.element(parent)
            .is_some_and(|el| el.flags & EL_CONTENTEDITABLE != 0)
    }

    /// Push `node`'s light-DOM children onto `stack`.
    pub(crate) fn push_children(&self, node: NodeId, stack: &mut Vec<NodeId>) {
        let mut child = self.links(node).and_then(|links| links.first_child());
        while let Some(id) = child {
            child = self.links(id).and_then(|links| links.next_sibling);
            stack.push(id);
        }
    }

    /// Push `node`'s light-DOM children in reverse so `stack` pops them in document order.
    pub(crate) fn push_children_reversed(&self, node: NodeId, stack: &mut Vec<NodeId>) {
        let mut child = self.last_child(node);
        while let Some(id) = child {
            stack.push(id);
            child = self.prev_sibling(id);
        }
    }

    pub(super) fn propagate_contenteditable(&mut self, node: NodeId, parent_effective: bool) {
        let own = self.own_contenteditable_state(node);
        let effective = own.unwrap_or(parent_effective);
        let old = self
            .element(node)
            .is_some_and(|el| el.flags & EL_CONTENTEDITABLE != 0);
        if old == effective {
            return;
        }
        self.set_contenteditable_bit(node, effective);
        self.refresh_element_state(node);
        let mut stack = Vec::new();
        self.push_children(node, &mut stack);
        while let Some(id) = stack.pop() {
            if self.element(id).is_none() {
                continue;
            }
            let child_own = self.own_contenteditable_state(id);
            let child_effective = child_own.unwrap_or(effective);
            let child_old = self
                .element(id)
                .is_some_and(|el| el.flags & EL_CONTENTEDITABLE != 0);
            if child_old != child_effective {
                self.set_contenteditable_bit(id, child_effective);
                self.refresh_element_state(id);
            }
            if child_own.is_some() {
                continue;
            }
            self.push_children(id, &mut stack);
        }
    }

    fn set_contenteditable_bit(&mut self, node: NodeId, editable: bool) {
        if let Some(el) = self.element_mut(node) {
            if editable {
                el.flags |= EL_CONTENTEDITABLE;
            } else {
                el.flags &= !EL_CONTENTEDITABLE;
            }
        }
    }

    pub(super) fn handle_contenteditable_attr_change(&mut self, node: NodeId) {
        let parent_effective = self
            .links(node)
            .and_then(|links| links.parent)
            .is_some_and(|parent| self.effective_parent_contenteditable(parent));
        self.propagate_contenteditable(node, parent_effective);
    }

    fn is_disabled_form_container(&self, node: NodeId) -> bool {
        (self.is_html_tag(node, &local_name!("fieldset"))
            || self.is_html_tag(node, &local_name!("optgroup")))
            && self.attr(node, &local_name!("disabled")).is_some()
    }

    pub(super) fn node_in_disabled_form_context(&self, node: NodeId) -> bool {
        let has_disabled = self
            .rare_doc
            .as_ref()
            .is_some_and(|rare| rare.disabled_container_attr_count > 0);
        if !has_disabled {
            return false;
        }
        let mut current = Some(node);
        while let Some(id) = current {
            if self.is_disabled_form_container(id) {
                return true;
            }
            current = self.next_ancestor_for_dirty(id);
        }
        false
    }

    pub(super) fn refresh_inserted_inherited_states(&mut self, parent: NodeId, child: NodeId) {
        let leaf = self.element(child).is_none() && self.last_child(child).is_none();
        if leaf {
            return;
        }
        if let Some(el) = self.element(child) {
            let child_editable = el.flags & EL_CONTENTEDITABLE != 0;
            if self.has_contenteditable_attr() || child_editable {
                let parent_effective = self.effective_parent_contenteditable(parent);
                self.propagate_contenteditable(child, parent_effective);
            }
        }
        let has_disabled_container = self
            .rare_doc
            .as_ref()
            .is_some_and(|rare| rare.disabled_container_attr_count > 0);
        if !has_disabled_container {
            return;
        }
        let disabled_context =
            self.is_disabled_form_container(child) || self.node_in_disabled_form_context(parent);
        if disabled_context {
            self.refresh_descendant_states(child, false);
        }
    }

    pub(super) fn refresh_descendant_states(&mut self, root: NodeId, include_non_controls: bool) {
        let mut stack = Vec::new();
        self.push_children(root, &mut stack);
        while let Some(id) = stack.pop() {
            let is_element = self.element(id).is_some();
            if is_element {
                let should_refresh = include_non_controls
                    || self
                        .element(id)
                        .is_some_and(|el| is_form_control_element(&self.attr_pool, el));
                if should_refresh {
                    self.refresh_element_state(id);
                }
                self.push_children(id, &mut stack);
            }
        }
    }
}
