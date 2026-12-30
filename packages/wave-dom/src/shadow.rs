//! Shadow root payloads, slot assignment maps and template contents.
use crate::Document;
use crate::flat_tree;
use crate::{NO_PAYLOAD, NodeId, NodeKind, ShadowRootData, ShadowRootOptions};

impl Document {
    pub(crate) fn set_shadow_root_options(&mut self, shadow: NodeId, options: ShadowRootOptions) {
        let Some(links) = self.links(shadow).cloned() else {
            return;
        };
        if links.kind != NodeKind::ShadowRoot {
            return;
        }
        if let Some(data) = self.shadows.get_mut(links.payload_idx()) {
            data.options = options;
        }
    }

    /// Borrow a shadow root's data by `NodeId`.
    #[inline]
    pub fn shadow_root_data(&self, node: NodeId) -> Option<&ShadowRootData> {
        let links = self.links(node)?;
        if links.kind != NodeKind::ShadowRoot || links.payload_idx() == NO_PAYLOAD {
            return None;
        }
        self.shadows.get(links.payload_idx())
    }

    pub(super) fn shadow_payload_idx(&self, node: NodeId) -> Option<u32> {
        let links = self.links(node)?;
        if links.kind != NodeKind::ShadowRoot || links.payload_idx() == NO_PAYLOAD {
            return None;
        }
        Some(links.payload_idx())
    }

    /// Whether the document currently has any live shadow roots.
    #[inline]
    pub fn has_shadow_roots(&self) -> bool {
        self.shadows.live_count() > 0
    }

    /// Whether an iframe element was ever created in this document.
    #[inline]
    pub fn has_iframe_elements(&self) -> bool {
        self.rare_doc
            .as_ref()
            .is_some_and(|rare| rare.iframe_elements > 0)
    }

    pub(crate) fn has_selectedcontent_elements(&self) -> bool {
        self.rare_doc
            .as_ref()
            .is_some_and(|rare| rare.selectedcontent_elements > 0)
    }

    /// Return the shadow root enclosing `node`, if any.
    #[inline]
    pub fn containing_shadow_root_id(&self, node: NodeId) -> Option<NodeId> {
        flat_tree::containing_shadow_root(self, node)
    }

    /// Return the slot `node` is assigned to, if any.
    #[inline]
    pub fn assigned_slot(&self, node: NodeId) -> Option<NodeId> {
        self.assigned_slot.get(&node).copied()
    }

    /// Return the nodes assigned to `slot`, if any.
    #[inline]
    pub fn assigned_nodes(&self, slot: NodeId) -> Option<&[NodeId]> {
        if let Some(nodes) = self.slot_assignments.get(&slot) {
            if !nodes.is_empty() {
                return Some(nodes.as_slice());
            }
        }
        let is_slot = self
            .element(slot)
            .is_some_and(|el| el.ns().is_html() && &**self.tag_name(el) == "slot");
        is_slot.then_some(&[][..])
    }

    /// Reassign all dirty shadow-root slots.
    pub fn flush_slot_assignments(&mut self) {
        if self.has_shadow_roots() {
            flat_tree::assign_all_dirty_slots(self);
        }
    }

    pub(super) fn mark_shadow_root_dirty(&mut self, shadow: NodeId) {
        if let Some(payload) = self.shadow_payload_idx(shadow) {
            if let Some(data) = self.shadows.get_mut(payload) {
                data.slot_assignment_dirty = true;
                self.slots_dirty = true;
            }
        }
    }

    pub(super) fn purge_slot_maps_for_node(&mut self, node: NodeId) {
        self.forget_assigned_slot(node);
        self.forget_assigned_nodes(node);
    }

    fn forget_assigned_slot(&mut self, node: NodeId) {
        let Some(slot) = self.assigned_slot.remove(&node) else {
            return;
        };
        let empty = if let Some(list) = self.slot_assignments.get_mut(&slot) {
            list.retain(|&id| id != node);
            list.is_empty()
        } else {
            false
        };
        if empty {
            self.slot_assignments.remove(&slot);
            self.slotted_handles.remove(&slot);
            self.mark_style_subtree_dirty(slot);
        } else if let Some(handles) = self.slotted_handles.get_mut(&slot) {
            handles.retain(|handle| handle.node_id() != node);
        }
        if self.is_auto_dir_scope(slot) {
            self.mark_slot_style_path_dirty(slot);
        }
    }

    fn forget_assigned_nodes(&mut self, slot: NodeId) {
        self.slotted_handles.remove(&slot);
        for id in self.slot_assignments.remove(&slot).into_iter().flatten() {
            if self.assigned_slot.get(&id) == Some(&slot) {
                self.assigned_slot.remove(&id);
            }
        }
    }

    /// Forget which slot takes `root`, as that goes by its parent, and what the slots in it take,
    /// as that goes by their tree. A host in it brings its own slots along, so those stay filled.
    pub(super) fn purge_slot_maps_for_subtree(&mut self, root: NodeId) {
        if self.assigned_slot.is_empty() && self.slot_assignments.is_empty() {
            return;
        }
        self.forget_assigned_slot(root);
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            self.forget_assigned_nodes(id);
            self.push_children(id, &mut stack);
        }
    }

    /// Set or clear the `<template>` contents fragment of `template`.
    pub fn set_template_contents(&mut self, template: NodeId, contents: Option<NodeId>) {
        let old = self.element(template).and_then(|el| el.template_contents());
        if old == contents {
            return;
        }
        if let Some(old) = old {
            if let Some(rare) = self.rare_doc.as_mut() {
                if rare.template_owners.get(&old) == Some(&template) {
                    rare.template_owners.remove(&old);
                }
            }
            if self.links(old).is_some_and(|links| {
                links.kind == NodeKind::Document && links.parent == Some(template)
            }) {
                if let Some(links) = self.links_mut(old) {
                    links.parent = None;
                }
            }
        }
        if let Some(el) = self.element_mut(template) {
            el.ensure_rare().template_contents = contents;
        }
        if let Some(contents) = contents {
            if self
                .links(contents)
                .is_some_and(|links| links.kind == NodeKind::Document)
            {
                if let Some(links) = self.links_mut(contents) {
                    links.parent = Some(template);
                }
            }
            self.rare_doc_mut()
                .template_owners
                .insert(contents, template);
        }
    }
}
