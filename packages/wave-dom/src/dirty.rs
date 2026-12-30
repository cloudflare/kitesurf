//! Node dirty bits, dirty marking walks and dirty-set collection.
use crate::Document;
use crate::child_lists::ChildChange;
use crate::stylo_bridge;
use crate::{
    FxHashSet, NODE_LAYOUT_DESCENDANT_DIRTY, NODE_LAYOUT_DIRTY, NODE_STYLE_DESCENDANT_DIRTY,
    NODE_STYLE_DIRTY, NODE_STYLE_SUBTREE_DIRTY, NodeId, NodeKind,
};
use selectors::matching::ElementSelectorFlags;
use style::invalidation::element::restyle_hints::RestyleHint;

impl Document {
    pub(super) fn set_node_flags(&self, node: NodeId, bits: u8) {
        if bits == 0 {
            return;
        }
        if let Some(links) = self.links(node) {
            links.or_flags(bits);
        }
    }

    pub(super) fn is_template_contents(&self, node: NodeId) -> bool {
        self.rare_doc.as_ref().is_some_and(|rare| {
            !rare.template_owners.is_empty() && rare.template_owners.contains_key(&node)
        })
    }

    pub(super) fn next_parent_or_host(&self, node: NodeId) -> Option<NodeId> {
        let links = self.links(node)?;
        if let Some(parent) = links.parent {
            return Some(parent);
        }
        if links.kind == NodeKind::ShadowRoot {
            return self.shadow_root_data(node).map(|data| data.host);
        }
        None
    }

    pub(super) fn next_ancestor_for_dirty(&self, node: NodeId) -> Option<NodeId> {
        let links = self.links(node)?;
        if let Some(parent) = links.parent {
            if links.kind == NodeKind::Document && self.is_template_contents(node) {
                return None;
            }
            return Some(parent);
        }
        if links.kind == NodeKind::ShadowRoot {
            return self.shadow_root_data(node).map(|data| data.host);
        }
        None
    }

    /// Flag the ancestors of `from` in the DOM and in the flat tree. Layout descends the latter,
    /// so a slotted node that only flagged its host stayed stale in a clean shadow wrapper.
    fn propagate_descendant_flags(&mut self, from: NodeId, needed: u8) {
        if needed == 0 {
            return;
        }
        if self.assigned_slot.is_empty() {
            let mut current = self.next_ancestor_for_dirty(from);
            while let Some(parent) = current {
                if !self.add_descendant_flags(parent, needed) {
                    return;
                }
                current = self.next_ancestor_for_dirty(parent);
            }
            return;
        }
        let mut slots = Vec::new();
        let mut current = Some(from);
        while let Some(id) = current {
            slots.extend(self.assigned_slot.get(&id).copied());
            let parent = self.next_ancestor_for_dirty(id);
            current = parent.filter(|&parent| self.add_descendant_flags(parent, needed));
            while current.is_none() {
                let Some(slot) = slots.pop() else {
                    return;
                };
                current = Some(slot).filter(|&slot| self.add_descendant_flags(slot, needed));
            }
        }
    }

    /// Whether `node` lacked some of the `needed` flags. A node that had them all got them from
    /// a walk that also flagged everything above it, so the caller can stop there.
    fn add_descendant_flags(&mut self, node: NodeId, needed: u8) -> bool {
        let Some(links) = self.links_mut(node) else {
            return false;
        };
        let is_new = links.flags() & needed != needed;
        links.or_flags(needed);
        is_new
    }

    /// Mark `node` style/layout dirty and flag its ancestors with descendant dirty bits.
    pub fn mark_node_dirty(&mut self, node: NodeId, style: bool, layout: bool) {
        let self_bits = (if style { NODE_STYLE_DIRTY } else { 0 })
            | (if layout { NODE_LAYOUT_DIRTY } else { 0 });
        self.set_node_flags(node, self_bits);
        let descendant_bits = (if style {
            NODE_STYLE_DESCENDANT_DIRTY
        } else {
            0
        }) | (if layout {
            NODE_LAYOUT_DESCENDANT_DIRTY
        } else {
            0
        });
        self.propagate_descendant_flags(node, descendant_bits);
    }

    fn mark_layout_dirty_if_needed(&mut self, node: NodeId) {
        if self.assigned_slot.is_empty() {
            if let Some(links) = self.links(node) {
                if links.flags.get() & NODE_LAYOUT_DIRTY != 0 {
                    let parent_marked = links.parent.is_none_or(|parent| {
                        self.links(parent)
                            .is_some_and(|p| p.flags.get() & NODE_LAYOUT_DESCENDANT_DIRTY != 0)
                    });
                    if parent_marked {
                        return;
                    }
                }
            }
        }
        self.mark_node_dirty(node, false, true);
    }

    pub(super) fn mark_attr_dirty(
        &mut self,
        node: NodeId,
        is_in_doc: bool,
        layout_dirty: bool,
        precise: bool,
        is_dir: bool,
    ) {
        if !is_in_doc {
            let self_bits = NODE_STYLE_DIRTY
                | NODE_STYLE_SUBTREE_DIRTY
                | if layout_dirty { NODE_LAYOUT_DIRTY } else { 0 };
            let has_parent = if let Some(links) = self.links_mut(node) {
                links.flags.set(links.flags.get() | self_bits);
                links.parent.is_some()
            } else {
                false
            };
            if has_parent || !self.assigned_slot.is_empty() {
                let desc_bits = NODE_STYLE_DESCENDANT_DIRTY
                    | if layout_dirty {
                        NODE_LAYOUT_DESCENDANT_DIRTY
                    } else {
                        0
                    };
                self.propagate_descendant_flags(node, desc_bits);
            }
            return;
        }
        if self.full_restyle_needed {
            if layout_dirty {
                self.mark_layout_dirty_if_needed(node);
            }
            return;
        }
        self.mark_node_dirty(node, true, layout_dirty);
        if !precise {
            self.mark_style_change_at(node);
        }
        if is_dir {
            self.mark_style_subtree_dirty(node);
        }
    }

    /// Whether `node` itself is marked layout dirty.
    #[inline]
    pub fn is_layout_dirty(&self, node: NodeId) -> bool {
        self.links(node)
            .is_some_and(|links| links.flags() & NODE_LAYOUT_DIRTY != 0)
    }

    /// Whether `node` has a layout-dirty descendant.
    #[inline]
    pub fn has_dirty_layout_descendants(&self, node: NodeId) -> bool {
        self.links(node)
            .is_some_and(|links| links.flags() & NODE_LAYOUT_DESCENDANT_DIRTY != 0)
    }

    /// Mark `node` layout dirty and flag its ancestors.
    pub fn mark_layout_dirty(&mut self, node: NodeId) {
        self.mark_node_dirty(node, false, true);
    }

    /// Only the child list of `parent` changed, so its other content can keep its layouts. Children
    /// of a shadow host show up anywhere in its shadow tree, so there all of it is laid out again.
    pub(super) fn mark_child_list_dirty(&mut self, parent: NodeId) {
        let is_host = self
            .element(parent)
            .is_some_and(|el| el.shadow_root().is_some());
        self.mark_node_dirty(parent, true, is_host);
        self.set_node_flags(parent, NODE_LAYOUT_DESCENDANT_DIRTY);
        self.propagate_descendant_flags(parent, NODE_LAYOUT_DESCENDANT_DIRTY);
        let may_affect_empty_siblings = self
            .selector_flags_of(parent)
            .contains(ElementSelectorFlags::HAS_EMPTY_SELECTOR)
            && self.tree_has_sibling_selector(self.containing_shadow_root_for(parent));
        if !may_affect_empty_siblings {
            return;
        }
        let mut counting = 0u8;
        let mut child = self.links(parent).and_then(|links| links.first_child());
        while let Some(id) = child {
            let Some(links) = self.links(id) else {
                break;
            };
            child = links.next_sibling;
            let counts = links.kind == NodeKind::Element
                || (links.kind == NodeKind::Text && self.text_len(id) > 0);
            counting += u8::from(counts);
            if counting >= 2 {
                return;
            }
        }
        self.mark_sibling_subtrees_dirty(parent);
    }

    pub(super) fn mark_style_subtree_dirty(&mut self, root: NodeId) {
        if self.links(root).is_none() {
            return;
        }
        if let Some(links) = self.links_mut(root) {
            links.or_flags(NODE_STYLE_DIRTY | NODE_STYLE_SUBTREE_DIRTY);
        }
        self.propagate_descendant_flags(root, NODE_STYLE_DESCENDANT_DIRTY);
    }

    /// Skip or unlock Stylo's styling of `node`'s descendants, for an offscreen
    /// `content-visibility: auto` container. Unlocking marks the subtree style-dirty, so the next
    /// style pass restyles only that subtree, and returns true when that pass is needed.
    pub fn set_subtree_style_skipped(&mut self, node: NodeId, skipped: bool) -> bool {
        let is_element = self
            .links(node)
            .is_some_and(|links| links.kind == NodeKind::Element);
        if !is_element || self.is_subtree_style_skipped(node) == skipped {
            return false;
        }
        if skipped {
            self.rare_doc_mut().style_skipped.insert(node);
            return false;
        }
        if let Some(rare) = self.rare_doc.as_deref_mut() {
            rare.style_skipped.remove(&node);
        }
        self.mark_style_subtree_dirty(node);
        true
    }

    /// Synchronize the style-skipped set against layout's `candidates` filtered by `should_skip`.
    /// Any previously skipped node that leaves the set is unlocked and marked style-dirty so
    /// `content-visibility: auto -> visible`, detachment, focus, or materialization never leaks.
    pub fn sync_style_skipped(
        &mut self,
        candidates: &FxHashSet<NodeId>,
        should_skip: impl Fn(NodeId) -> bool,
    ) -> bool {
        let mut unlocked_nodes: Vec<NodeId> = Vec::new();
        if let Some(rare) = self.rare_doc.as_deref_mut() {
            rare.style_skipped.retain(|&id| {
                if should_skip(id) {
                    true
                } else {
                    unlocked_nodes.push(id);
                    false
                }
            });
        }
        let mut unlocked = false;
        for id in unlocked_nodes {
            if self
                .links(id)
                .is_some_and(|links| links.kind == NodeKind::Element)
            {
                self.mark_style_subtree_dirty(id);
                unlocked = true;
            }
        }
        for &id in candidates {
            if should_skip(id) {
                self.set_subtree_style_skipped(id, true);
            }
        }
        unlocked
    }

    /// True when Stylo skips styling `node`'s descendants because it is offscreen.
    #[inline]
    pub fn is_subtree_style_skipped(&self, node: NodeId) -> bool {
        self.rare_doc.as_deref().is_some_and(|rare| {
            !rare.style_skipped.is_empty() && rare.style_skipped.contains(&node)
        })
    }

    /// Unlock and style the skipped ancestors of `node` so an on-demand read such as
    /// `getComputedStyle` sees real styles, then skip them again. Costs one ancestor walk.
    pub fn ensure_subtree_styled(&mut self, node: NodeId) {
        let mut skipped: Vec<NodeId> = Vec::new();
        let mut cur = self.links(node).and_then(|links| links.parent);
        while let Some(id) = cur {
            if self.is_subtree_style_skipped(id) {
                skipped.push(id);
            }
            cur = self.links(id).and_then(|links| links.parent);
        }
        if skipped.is_empty() {
            return;
        }
        let mut needs_style = false;
        for id in skipped.iter().copied() {
            needs_style |= self.set_subtree_style_skipped(id, false);
        }
        if needs_style {
            self.resolve_unlocked_styles();
        }
        for id in skipped {
            self.set_subtree_style_skipped(id, true);
        }
    }

    /// A moved node arrives with descendants matched under its old ancestors, so `:dir()`,
    /// `:lang()` and descendant selectors need all of it matched again; new nodes always are.
    pub(super) fn mark_inserted_dirty(&mut self, child: NodeId) {
        self.mark_node_dirty(child, true, true);
        if stylo_bridge::with_computed_style(self, child, |_| ()).is_some() {
            self.mark_style_subtree_dirty(child);
        }
    }

    pub(super) fn mark_slot_style_path_dirty(&mut self, slot: NodeId) {
        if self.links(slot).is_none() {
            return;
        }
        if let Some(links) = self.links_mut(slot) {
            links.or_flags(NODE_STYLE_DIRTY | NODE_STYLE_DESCENDANT_DIRTY);
        }
        self.propagate_descendant_flags(slot, NODE_STYLE_DESCENDANT_DIRTY);
        if self.is_auto_dir_scope(slot) {
            self.mark_style_subtree_dirty(slot);
            self.mark_sibling_subtrees_dirty(slot);
        }
    }

    fn mark_sibling_subtrees_dirty(&mut self, node: NodeId) {
        let mut prev = self.prev_sibling(node);
        while let Some(id) = prev {
            prev = self.prev_sibling(id);
            if self.element(id).is_some() {
                self.mark_style_subtree_dirty(id);
            }
        }
        let mut next = self.links(node).and_then(|links| links.next_sibling);
        while let Some(id) = next {
            next = self.links(id).and_then(|links| links.next_sibling);
            if self.element(id).is_some() {
                self.mark_style_subtree_dirty(id);
            }
        }
    }

    pub(super) fn is_auto_dir_scope(&self, node: NodeId) -> bool {
        let Some(el) = self.element(node) else {
            return false;
        };
        if !el.ns().is_html() {
            return false;
        }
        match crate::sand_dom::dir_state(self, node) {
            Some(state) => state == crate::sand_dom::DirState::Auto,
            None => &**self.tag_name(el) == "bdi",
        }
    }

    /// Whether a control's descendants take their state from `node` itself.
    pub(super) fn owns_descendant_state(&self, node: NodeId) -> bool {
        matches!(self.html_tag(node), Some(tag) if matches!(&**tag, "select" | "textarea"))
    }

    pub(crate) fn mark_style_change_at(&mut self, node: NodeId) {
        if self.links(node).is_none() {
            return;
        }
        if !self.is_in_document(node) {
            self.mark_style_subtree_dirty(node);
            return;
        }
        if self.has_has_selector() {
            let root = self.root;
            self.mark_style_subtree_dirty(root);
            return;
        }
        if let Some(&slot) = self.assigned_slot.get(&node) {
            self.mark_slot_style_path_dirty(slot);
        }
        let mut tree = self.containing_shadow_root_for(node);
        self.mark_style_subtree_dirty(node);
        if self.tree_has_sibling_selector(tree) {
            self.mark_sibling_subtrees_dirty(node);
        }
        let mut ancestor = self.next_ancestor_for_dirty(node);
        while let Some(id) = ancestor {
            if let Some(&slot) = self.assigned_slot.get(&id) {
                self.mark_slot_style_path_dirty(slot);
            }
            self.mark_node_dirty(id, true, false);
            if tree == Some(id) {
                tree = self.containing_shadow_root_for(id);
            }
            let is_auto_dir = self.is_auto_dir_scope(id);
            if is_auto_dir {
                self.mark_style_subtree_dirty(id);
            }
            if self.tree_has_sibling_selector(tree)
                && (is_auto_dir || self.owns_descendant_state(id))
            {
                self.mark_sibling_subtrees_dirty(id);
            }
            ancestor = self.next_ancestor_for_dirty(id);
        }
    }

    pub(super) fn selector_flags_of(&self, node: NodeId) -> ElementSelectorFlags {
        if let Some(el) = self.element(node) {
            return el.selector_flags();
        }
        if let Some(data) = self.shadow_root_data(node) {
            return data.selector_flags.get();
        }
        if self
            .links(node)
            .is_some_and(|links| links.kind == NodeKind::Document)
        {
            let bits = self
                .rare_doc
                .as_deref()
                .map_or(0, |rare| rare.document_selector_flags.get());
            return ElementSelectorFlags::from_bits_truncate(bits);
        }
        ElementSelectorFlags::empty()
    }

    /// OR selector flags onto the document node.
    pub(crate) fn or_document_selector_flags(&self, flags: ElementSelectorFlags) {
        let rare = self.rare_doc.as_deref().expect("document rare data");
        rare.document_selector_flags
            .set(rare.document_selector_flags.get() | flags.bits());
    }

    pub(super) fn apply_restyle_hint(&mut self, node: NodeId, hint: RestyleHint) {
        if let Some(data) = self.stylo_data(node) {
            data.borrow_mut().hint.insert(hint);
        }
        // The restyle marks the node for layout if its style turns out to be another one. Doing
        // it here would lay out everything in the node again for each change in its child list.
        self.mark_node_dirty(node, true, false);
    }

    pub(super) fn mark_child_list_change(
        &mut self,
        parent: NodeId,
        child: NodeId,
        change: ChildChange,
    ) {
        self.restyle_for_child_list_change(parent, child, change);
        if self.has_far_shadow_rules() {
            self.mark_style_change_at(parent);
        }
        if self.is_auto_dir_scope(parent) {
            self.mark_style_subtree_dirty(parent);
            self.mark_sibling_subtrees_dirty(parent);
        }
        self.mark_auto_dir_slots(parent);
        let mut ancestor = self.next_ancestor_for_dirty(parent);
        while let Some(id) = ancestor {
            self.mark_node_dirty(id, true, false);
            self.mark_auto_dir_slots(id);
            if self.is_auto_dir_scope(id) {
                self.mark_style_subtree_dirty(id);
                self.mark_sibling_subtrees_dirty(id);
            }
            ancestor = self.next_ancestor_for_dirty(id);
        }
    }

    /// Flag `id` as having style-dirty descendants. Stylo goes from a host straight to the content
    /// of its shadow tree, so the shadow root between them is flagged along with the host.
    pub(crate) fn flag_style_dirty_descendants(&self, id: NodeId) {
        self.set_node_flags(id, NODE_STYLE_DESCENDANT_DIRTY);
        if let Some(shadow) = self.element(id).and_then(|el| el.shadow_root()) {
            self.set_node_flags(shadow, NODE_STYLE_DESCENDANT_DIRTY);
        }
    }

    fn push_dirty_children(&self, id: NodeId, bits: u8, stack: &mut Vec<NodeId>) {
        let mut child = self.links(id).and_then(|links| links.first_child());
        while let Some((child_id, links)) = child.and_then(|id| Some((id, self.links(id)?))) {
            child = links.next_sibling;
            if links.flags() & bits != 0 {
                stack.push(child_id);
            }
        }
        let shadow = self.element(id).and_then(|el| el.shadow_root());
        if let Some(shadow) = shadow {
            if self
                .links(shadow)
                .is_some_and(|links| links.flags() & bits != 0)
            {
                stack.push(shadow);
            }
        }
        if let Some(assigned) = self.slot_assignments.get(&id) {
            for &assigned_id in assigned {
                let dirty = self.links(assigned_id).is_some_and(|links| {
                    links.kind == NodeKind::Element && links.flags() & bits != 0
                });
                if dirty {
                    stack.push(assigned_id);
                }
            }
        }
    }

    fn has_traversal_children(&self, id: NodeId) -> bool {
        if self
            .links(id)
            .and_then(|links| links.first_child())
            .is_some()
        {
            return true;
        }
        if self.element(id).and_then(|el| el.shadow_root()).is_some() {
            return true;
        }
        self.slot_assignments
            .get(&id)
            .is_some_and(|assigned| !assigned.is_empty())
    }

    fn mark_children_subtree_dirty(&mut self, id: NodeId, stack: &mut Vec<NodeId>) {
        let mut child = self.links(id).and_then(|links| links.first_child());
        while let Some(child_id) = child {
            child = self.links(child_id).and_then(|links| links.next_sibling);
            let kind = self.links(child_id).map(|links| links.kind);
            match kind {
                Some(NodeKind::Element) => {
                    if let Some(links) = self.links_mut(child_id) {
                        links.or_flags(NODE_STYLE_DIRTY | NODE_STYLE_SUBTREE_DIRTY);
                    }
                    stack.push(child_id);
                }
                Some(NodeKind::ShadowRoot) | Some(NodeKind::Document) => {
                    if let Some(links) = self.links_mut(child_id) {
                        links.or_flags(NODE_STYLE_SUBTREE_DIRTY);
                    }
                    stack.push(child_id);
                }
                _ => {}
            }
        }
        let shadow = self.element(id).and_then(|el| el.shadow_root());
        if let Some(shadow) = shadow {
            if let Some(links) = self.links_mut(shadow) {
                links.or_flags(NODE_STYLE_SUBTREE_DIRTY);
            }
            stack.push(shadow);
        }
        let assigned = self.slot_assignments.get(&id).cloned();
        if let Some(assigned) = assigned {
            for assigned_id in assigned {
                if self
                    .links(assigned_id)
                    .is_some_and(|links| links.kind == NodeKind::Element)
                {
                    if let Some(links) = self.links_mut(assigned_id) {
                        links.or_flags(NODE_STYLE_DIRTY | NODE_STYLE_SUBTREE_DIRTY);
                    }
                    stack.push(assigned_id);
                }
            }
        }
    }

    fn clear_dirty_bits(&mut self, bits: u8, descendant_bit: u8) {
        let root = self.root;
        if !self
            .links(root)
            .is_some_and(|links| links.flags() & bits != 0)
        {
            return;
        }
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            let Some(links) = self.links(id).cloned() else {
                continue;
            };
            if links.flags() & bits == 0 {
                continue;
            }
            let has_dirty_descendants = links.flags() & descendant_bit != 0;
            if let Some(links) = self.links_mut(id) {
                links.clear_flags(bits);
            }
            if has_dirty_descendants {
                self.push_dirty_children(id, bits, &mut stack);
            }
        }
    }

    /// Every layout-dirty node of the page. This visits only dirty subtrees, so a small change
    /// stays cheap, and a dirty node outside of the document does not count.
    pub fn layout_dirty_nodes(&self) -> Vec<NodeId> {
        let bits = NODE_LAYOUT_DIRTY | NODE_LAYOUT_DESCENDANT_DIRTY;
        let has_slots = self.has_shadow_roots();
        let mut seen = FxHashSet::default();
        let mut dirty = Vec::new();
        let mut stack = vec![self.root];
        while let Some(id) = stack.pop() {
            // A slotted node comes from its host and from its slot, and slots can nest.
            // Visiting it from both would double the walk at every level.
            if has_slots && !seen.insert(id) {
                continue;
            }
            let flags = self.links(id).map_or(0, |links| links.flags());
            if flags & NODE_LAYOUT_DIRTY != 0 {
                dirty.push(id);
            }
            if flags & NODE_LAYOUT_DESCENDANT_DIRTY != 0 {
                self.push_dirty_children(id, bits, &mut stack);
            }
        }
        dirty
    }

    /// Clear every layout dirty bit by visiting only dirty subtrees.
    pub fn clear_all_layout_dirty(&mut self) {
        self.clear_dirty_bits(
            NODE_LAYOUT_DIRTY | NODE_LAYOUT_DESCENDANT_DIRTY,
            NODE_LAYOUT_DESCENDANT_DIRTY,
        );
    }

    pub(crate) fn clear_style_dirty(&mut self) {
        self.clear_dirty_bits(
            NODE_STYLE_DIRTY | NODE_STYLE_DESCENDANT_DIRTY | NODE_STYLE_SUBTREE_DIRTY,
            NODE_STYLE_DESCENDANT_DIRTY,
        );
    }

    /// Clear the style and layout dirty bits together. Every walk for some reads all siblings of
    /// each marked node, which a long list makes slow.
    pub(crate) fn clear_all_dirty(&mut self) {
        let style = NODE_STYLE_DIRTY | NODE_STYLE_DESCENDANT_DIRTY | NODE_STYLE_SUBTREE_DIRTY;
        let layout = NODE_LAYOUT_DIRTY | NODE_LAYOUT_DESCENDANT_DIRTY;
        self.clear_dirty_bits(
            style | layout,
            NODE_STYLE_DESCENDANT_DIRTY | NODE_LAYOUT_DESCENDANT_DIRTY,
        );
    }

    pub(crate) fn collect_style_dirty_elements(&mut self) -> Vec<NodeId> {
        let root = self.root;
        let bits = NODE_STYLE_DIRTY | NODE_STYLE_DESCENDANT_DIRTY | NODE_STYLE_SUBTREE_DIRTY;
        if !self
            .links(root)
            .is_some_and(|links| links.flags() & bits != 0)
        {
            return Vec::new();
        }
        let mut dirty = Vec::new();
        let mut stack = vec![root];
        // What a slot takes is reached from the slot and from the host, so each host around a node
        // would double the walk. A node is only looked at again if all below it became dirty.
        let mut walked = self.has_shadow_roots().then(FxHashSet::default);
        while let Some(id) = stack.pop() {
            let Some(links) = self.links(id).cloned() else {
                continue;
            };
            if links.flags() & bits == 0 {
                continue;
            }
            let is_all_dirty = links.flags() & NODE_STYLE_SUBTREE_DIRTY != 0;
            // An offscreen `content-visibility: auto` subtree keeps its dirty bits until it
            // unlocks, and unlocking restyles all of it, so the walk stops at the container.
            let style_skipped = self.is_subtree_style_skipped(id);
            if let Some(walked) = walked.as_mut() {
                if walked.contains(&(id, true)) || !walked.insert((id, is_all_dirty)) {
                    if let Some(links) = self.links_mut(id) {
                        links.clear_flags(NODE_STYLE_SUBTREE_DIRTY);
                    }
                    continue;
                }
            }
            if is_all_dirty {
                let has_children = self.has_traversal_children(id);
                if let Some(mut_links) = self.links_mut(id) {
                    mut_links.clear_flags(NODE_STYLE_SUBTREE_DIRTY);
                    if mut_links.kind == NodeKind::Element {
                        mut_links.or_flags(NODE_STYLE_DIRTY);
                    }
                    if has_children {
                        mut_links.or_flags(NODE_STYLE_DESCENDANT_DIRTY);
                    }
                }
                if links.kind == NodeKind::Element {
                    dirty.push(id);
                }
                if !style_skipped {
                    self.mark_children_subtree_dirty(id, &mut stack);
                }
                continue;
            }
            if links.kind == NodeKind::Element && links.flags() & NODE_STYLE_DIRTY != 0 {
                dirty.push(id);
            }
            if !style_skipped && links.flags() & NODE_STYLE_DESCENDANT_DIRTY != 0 {
                self.push_dirty_children(id, bits, &mut stack);
            }
        }
        dirty
    }
}
