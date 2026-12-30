//! Connected `<style>` accounting for the document's style elements.
use crate::Document;
use crate::names::TAG_STYLE;
use crate::{NodeId, NodeKind};
use markup5ever::LocalName;

/// The one HTML tag whose elements are style sheets.
pub(super) fn is_style_tag(name: &LocalName) -> bool {
    &**name == "style"
}

impl Document {
    #[inline]
    pub(super) fn is_in_document_fast(&self, node: NodeId) -> bool {
        let Some(links) = self.links(node) else {
            return false;
        };
        if links.parent.is_none() && links.kind == NodeKind::Element {
            return false;
        }
        self.is_node_connected(node)
    }

    pub(super) fn is_node_connected(&self, node: NodeId) -> bool {
        let mut current = Some(node);
        while let Some(id) = current {
            if id == self.root {
                return true;
            }
            current = self.next_ancestor_for_dirty(id);
        }
        false
    }

    pub(super) fn is_style_element(&self, id: NodeId) -> bool {
        self.element(id)
            .is_some_and(|el| el.ns().is_html() && self.attr_pool.names.has(el.name, TAG_STYLE))
    }

    fn subtree_style_count(&self, root: NodeId) -> u32 {
        let live = self.rare_doc.as_ref().map_or(0, |rare| rare.style_elements);
        if live == 0 {
            return 0;
        }
        let Some(links) = self.links(root) else {
            return 0;
        };
        match links.kind {
            NodeKind::Element | NodeKind::Document | NodeKind::ShadowRoot => {}
            _ => return 0,
        }
        let mut count = u32::from(self.is_style_element(root));
        let first = links.first_child();
        let shadow = self.element(root).and_then(|el| el.shadow_root());
        if first.is_none() && shadow.is_none() {
            return count;
        }
        if shadow.is_none() {
            let mut current = first;
            while let Some(id) = current {
                if self.is_style_element(id) {
                    count += 1;
                }
                if let Some(child) = self.links(id).and_then(|links| links.first_child()) {
                    current = Some(child);
                } else {
                    current = self.next_subtree_node(id, root);
                }
            }
            return count;
        }
        let mut stack = Vec::new();
        if let Some(shadow) = shadow {
            stack.push(shadow);
        }
        self.push_children(root, &mut stack);
        while let Some(id) = stack.pop() {
            if let Some(el) = self.element(id) {
                if el.ns().is_html() && self.attr_pool.names.has(el.name, TAG_STYLE) {
                    count += 1;
                }
                if let Some(shadow) = el.shadow_root() {
                    stack.push(shadow);
                }
            }
            self.push_children(id, &mut stack);
        }
        count
    }

    fn next_subtree_node(&self, mut node: NodeId, root: NodeId) -> Option<NodeId> {
        loop {
            if node == root {
                return None;
            }
            if let Some(sibling) = self.links(node).and_then(|links| links.next_sibling) {
                return Some(sibling);
            }
            node = self.links(node).and_then(|links| links.parent)?;
        }
    }

    pub(super) fn adjust_connected_styles_on_insert(
        &mut self,
        old_parent: Option<NodeId>,
        new_parent: NodeId,
        child: NodeId,
    ) {
        let Some(links) = self.links(child) else {
            return;
        };
        if !matches!(
            links.kind,
            NodeKind::Element | NodeKind::Document | NodeKind::ShadowRoot
        ) {
            return;
        }
        let live = self.rare_doc.as_ref().map_or(0, |rare| rare.style_elements);
        if live == 0 {
            return;
        }
        let was_connected = old_parent.is_some_and(|parent| self.is_node_connected(parent));
        let now_connected = self.is_node_connected(new_parent);
        if was_connected == now_connected {
            return;
        }
        let count = self.subtree_style_count(child);
        if count == 0 {
            return;
        }
        let rare = self.rare_doc_mut();
        if now_connected {
            rare.connected_style_elements = rare.connected_style_elements.saturating_add(count);
        } else {
            rare.connected_style_elements = rare.connected_style_elements.saturating_sub(count);
        }
    }

    pub(super) fn subtract_connected_styles(&mut self, node: NodeId) {
        let live = self.rare_doc.as_ref().map_or(0, |rare| rare.style_elements);
        if live == 0 {
            return;
        }
        let count = self.subtree_style_count(node);
        if count == 0 || !self.is_node_connected(node) {
            return;
        }
        if let Some(rare) = self.rare_doc.as_mut() {
            rare.connected_style_elements = rare.connected_style_elements.saturating_sub(count);
        }
    }

    /// Whether any connected `<style>` element exists in the document tree.
    #[inline]
    pub fn has_style_elements(&self) -> bool {
        self.rare_doc
            .as_ref()
            .is_some_and(|rare| rare.connected_style_elements > 0)
    }
}
