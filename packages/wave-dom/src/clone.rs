//! Shallow and deep node cloning.
use crate::Document;
use crate::element::{EL_CONTENTEDITABLE, EL_HAS_STYLESHEET};
use crate::{
    AttrEntry, CLONE_COPIED_EL_FLAGS, CloneOptions, EL_HAS_ID, EL_HAS_STYLE_ATTR, EL_IS_LINK,
    ElementData, ElementState, FragmentKey, NODE_INLINE_TEXT, NamespaceId, NodeId, NodeKind,
    TextSpan, TreeLinks, clone_skips_element, size_of, tag_has_state_work,
};
use markup5ever::local_name;
use smallvec::SmallVec;

impl Document {
    fn clone_text_or_comment_shallow(&mut self, links: TreeLinks) -> Option<NodeId> {
        let mut copy = TreeLinks::new(links.kind);
        if links.is_inline_text() {
            copy.data = links.data;
            copy.flags.set(copy.flags.get() | NODE_INLINE_TEXT);
        } else {
            let span = links.text_span()?;
            self.text_buf.mark_shared(span);
            copy.set_text_span(span);
        }
        Some(self.alloc_node(copy))
    }

    /// Returns `(cloned_id, is_plain)` where `is_plain` means detached linking needs no hooks.
    fn clone_node_shallow(
        &mut self,
        node: NodeId,
        options: CloneOptions,
    ) -> Option<(NodeId, bool)> {
        let links = self.links(node)?.clone();
        match links.kind {
            NodeKind::Text | NodeKind::Comment => self
                .clone_text_or_comment_shallow(links)
                .map(|id| (id, true)),
            NodeKind::Element => self.clone_element_shallow(node, options),
            NodeKind::DocumentType => {
                let info = self.doctype_info(node)?.clone();
                let id = self.create_document_type(&info.name, &info.public_id, &info.system_id);
                Some((id, true))
            }
            NodeKind::ProcessingInstruction => {
                let info = self.pi_info(node)?.clone();
                let id = self.create_processing_instruction(&info.target, &info.data);
                Some((id, true))
            }
            NodeKind::Document => Some((self.create_node(NodeKind::Document), true)),
            NodeKind::ShadowRoot => None,
        }
    }

    pub(super) fn can_fast_clone_element(&self, el: &ElementData) -> bool {
        // Exclude create_element counters, form/fieldset, and stateful tags.
        if tag_has_state_work(&self.attr_pool, el)
            || str::eq_ignore_ascii_case(self.tag_name(el), "iframe")
            || (el.ns().is_html()
                && (*self.tag_name(el) == local_name!("form")
                    || *self.tag_name(el) == local_name!("fieldset")))
            || el.flags & (EL_CONTENTEDITABLE | EL_HAS_STYLESHEET) != 0
        {
            return false;
        }
        if el.ns().is_html()
            && self
                .rare_doc
                .as_deref()
                .is_some_and(|rare| rare.contenteditable_attr_count > 0)
            && el.has_attr(&self.attr_pool, &local_name!("contenteditable"))
        {
            return false;
        }
        true
    }

    fn clone_element_shallow(
        &mut self,
        node: NodeId,
        options: CloneOptions,
    ) -> Option<(NodeId, bool)> {
        if options.skip_embedded
            && self
                .element(node)
                .is_some_and(|el| clone_skips_element(&self.attr_pool, el))
        {
            return None;
        }
        let fast = self
            .element(node)
            .is_some_and(|el| self.can_fast_clone_element(el));
        if fast {
            self.clone_element_fast(node).map(|id| (id, true))
        } else {
            self.clone_element_slow(node, options).map(|id| (id, false))
        }
    }

    fn copy_cloned_attrs(
        &mut self,
        src_start: usize,
        attr_len: usize,
        has_inline_style: bool,
    ) -> u32 {
        let dst_start =
            u32::try_from(self.attr_pool.attrs.len()).expect("attribute pool exceeded u32");
        let has_prefixes = !self.attr_pool.prefixes.is_empty();
        let has_custom_ns = self
            .attr_pool
            .custom_ns
            .as_deref()
            .is_some_and(|map| !map.is_empty());
        if !has_inline_style && !has_prefixes && !has_custom_ns {
            self.attr_pool
                .attrs
                .extend_from_within(src_start..src_start + attr_len);
            self.attr_pool.added_bytes += attr_len * size_of::<AttrEntry>();
            return dst_start;
        }
        self.attr_pool.attrs.reserve(attr_len);
        for rel in 0..attr_len {
            let src_slot = (src_start + rel) as u32;
            let dst_slot = dst_start + rel as u32;
            let mut entry = self.attr_pool.attrs[src_start + rel];
            let is_style = has_inline_style
                && entry.name.ns() == NamespaceId::None
                && self.attr_pool.names.name(entry.name) == &local_name!("style");
            if is_style {
                let cloned_val = self.strings.clone_attr_value(entry.value);
                if cloned_val != entry.value {
                    self.attr_pool.added_bytes += size_of::<TextSpan>();
                }
                entry.value = cloned_val;
            }
            self.attr_pool.attrs.push(entry);
            if has_prefixes {
                if let Some(p) = self.attr_pool.prefixes.get(&src_slot).cloned() {
                    self.attr_pool.prefixes.insert(dst_slot, p);
                }
            }
            if has_custom_ns {
                if let Some(ns_val) = self.attr_pool.custom_attr_ns(src_slot).cloned() {
                    self.attr_pool.set_custom_attr_ns(dst_slot, ns_val);
                }
            }
        }
        self.attr_pool.added_bytes += attr_len * size_of::<AttrEntry>();
        dst_start
    }

    fn clone_element_fast(&mut self, node: NodeId) -> Option<NodeId> {
        let (
            name,
            flags,
            src_attr_start,
            attr_len,
            src_class_start,
            class_len,
            prefix,
            custom_ns,
            inline_style,
            is_value,
            id_val,
            anchor_name,
        ) = {
            let el = self.element(node)?;
            let attr_len = el.attr_len();
            let id_val = (el.flags & EL_HAS_ID != 0)
                .then(|| el.id_str(&self.attr_pool, &self.strings).map(str::to_owned))
                .flatten();
            let anchor_name =
                (attr_len > 0 && el.ns().is_html() && *self.tag_name(el) == local_name!("a"))
                    .then(|| {
                        el.attr(&self.attr_pool, &self.strings, &local_name!("name"))
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned)
                    })
                    .flatten();
            (
                el.name,
                el.flags & CLONE_COPIED_EL_FLAGS,
                el.attr_start as usize,
                attr_len,
                el.class_start,
                el.class_len(),
                el.prefix().cloned(),
                el.custom_namespace().cloned(),
                el.inline_style().cloned(),
                el.is_value().map(Box::<str>::from),
                id_val,
                anchor_name,
            )
        };
        let ns = name.ns();
        let has_style_attr = flags & EL_HAS_STYLE_ATTR != 0;
        let has_inline_style = has_style_attr && inline_style.is_some();
        let mut el_data = ElementData::new(name, prefix);
        if attr_len > 0 {
            let dst_start =
                self.copy_cloned_attrs(src_attr_start, attr_len as usize, has_inline_style);
            el_data.attr_start = dst_start;
            el_data.set_attr_len(attr_len);
        }
        if class_len > 0 {
            // `attr_pool.classes` is append-only between compactions, so clones share the slice.
            el_data.class_start = src_class_start;
            el_data.set_class_len(class_len);
        }
        el_data.flags = flags;
        let mut state = ElementState::DEFINED | ElementState::READONLY;
        if flags & EL_IS_LINK != 0 {
            state.insert(ElementState::UNVISITED);
        }
        el_data.set_state(state);
        if ns == NamespaceId::Custom {
            if let Some(custom_ns) = custom_ns {
                el_data.ensure_rare().custom_ns = Some(custom_ns);
            }
        }
        if let Some(style) = inline_style {
            el_data.set_inline_style(Some(style));
        }
        if let Some(is_value) = is_value {
            el_data.ensure_rare().is_value = Some(is_value);
        }
        let payload_idx = self.alloc_element_payload(el_data);
        let mut links = TreeLinks::new(NodeKind::Element);
        links.set_payload_idx(payload_idx);
        let clone = self.alloc_node(links);
        if has_style_attr && !has_inline_style {
            self.rare_doc_mut().unparsed_styles.insert(clone);
        }
        if let Some(id) = id_val.as_deref() {
            self.index_add_name(FragmentKey::Id, clone, id);
        }
        if let Some(name) = anchor_name.as_deref() {
            self.index_add_name(FragmentKey::AnchorName, clone, name);
        }
        if id_val.is_some() || anchor_name.is_some() {
            self.sync_url_target_if_dirty();
        }
        Some(clone)
    }

    pub(super) fn clone_element_slow(
        &mut self,
        node: NodeId,
        options: CloneOptions,
    ) -> Option<NodeId> {
        let (local, ns, prefix, custom_ns, attrs, inline_style, is_value) = {
            let el = self.element(node)?;
            if options.skip_embedded && clone_skips_element(&self.attr_pool, el) {
                return None;
            }
            let start = el.attr_start as usize;
            let len = el.attr_len() as usize;
            let mut attrs = Vec::with_capacity(len);
            for rel in 0..len {
                let slot = (start + rel) as u32;
                let entry = &self.attr_pool.attrs[start + rel];
                attrs.push((
                    self.attr_pool.names.name(entry.name).clone(),
                    entry.name.ns(),
                    self.attr_pool.prefix(slot).cloned(),
                    self.attr_pool.custom_attr_ns(slot).cloned(),
                    self.strings.get(entry.value).to_owned(),
                ));
            }
            (
                self.tag_name(el).clone(),
                el.ns(),
                el.prefix().cloned(),
                el.custom_namespace().cloned(),
                attrs,
                el.inline_style().cloned(),
                el.is_value().map(str::to_owned),
            )
        };
        let clone = self.create_element(local, ns, prefix);
        if ns == NamespaceId::Custom {
            if let Some(custom_ns) = custom_ns {
                self.set_element_custom_namespace(clone, custom_ns);
            }
        }
        for (local, attr_ns, prefix, custom_ns, value) in attrs {
            if attr_ns == NamespaceId::Custom {
                self.set_attr_with_custom_ns(
                    clone,
                    local,
                    attr_ns,
                    prefix,
                    custom_ns.as_ref(),
                    &value,
                );
            } else {
                self.set_attr(clone, local, attr_ns, prefix, &value);
            }
        }
        let is_control = self.element(clone).is_some_and(|el| {
            el.ns().is_html()
                && matches!(
                    &**self.tag_name(el),
                    "input" | "select" | "textarea" | "button"
                )
        });
        let invalid = if let Some(el) = self.element_mut(clone) {
            el.set_inline_style(inline_style);
            let mut state = el.state();
            state.remove(ElementState::URLTARGET);
            let invalid = state.contains(ElementState::INVALID);
            el.set_state(state);
            invalid
        } else {
            false
        };
        if is_control && self.set_control_invalid(clone, invalid) {
            self.rare_doc_mut().form_validity_dirty = true;
        }
        if let Some(is_value) = is_value {
            self.set_is_value(clone, &is_value);
        }
        Some(clone)
    }

    /// Clone `node` and its subtree with DOM `cloneNode(true)` semantics.
    pub fn deep_clone_node(&mut self, node: NodeId) -> NodeId {
        self.clone_subtree(node, CloneOptions::DOM).unwrap_or(node)
    }

    /// Clone `node`'s subtree under the element and shadow-root rules of `options`.
    pub(crate) fn clone_subtree(&mut self, node: NodeId, options: CloneOptions) -> Option<NodeId> {
        let (root_clone, root_is_plain) = self.clone_node_shallow(node, options)?;
        let doc_has_inherited_hooks = self.rare_doc.as_deref().is_some_and(|rare| {
            rare.contenteditable_attr_count > 0
                || rare.disabled_container_attr_count > 0
                || rare.selectedcontent_elements > 0
        });
        let has_containers = |doc: &Self, id: NodeId| {
            doc.element(id).is_some_and(|el| {
                el.template_contents().is_some()
                    || (options.clone_shadow_roots && el.shadow_root().is_some())
            })
        };
        let mut stack: SmallVec<[(NodeId, NodeId, bool); 16]> = SmallVec::new();
        if !root_is_plain
            || has_containers(self, node)
            || self.links(node).is_some_and(|l| l.first_child().is_some())
        {
            stack.push((node, root_clone, root_is_plain));
        }
        while let Some((source, target, target_is_plain)) = stack.pop() {
            self.push_clone_containers(source, target, &mut stack, options);
            let mut child = self.links(source).and_then(|links| links.first_child());
            while let Some(child_id) = child {
                child = self.links(child_id).and_then(|links| links.next_sibling);
                let Some((cloned, cloned_is_plain)) = self.clone_node_shallow(child_id, options)
                else {
                    continue;
                };
                if !doc_has_inherited_hooks && target_is_plain && cloned_is_plain {
                    self.link_child_at_tail(target, cloned);
                } else {
                    self.append_fresh_child(target, cloned);
                }
                if !cloned_is_plain
                    || has_containers(self, child_id)
                    || self
                        .links(child_id)
                        .is_some_and(|l| l.first_child().is_some())
                {
                    stack.push((child_id, cloned, cloned_is_plain));
                }
            }
        }
        self.compact_grown_attr_pools();
        Some(root_clone)
    }

    /// Clone the template contents and the clonable shadow root of `source` onto `target`.
    fn push_clone_containers(
        &mut self,
        source: NodeId,
        target: NodeId,
        stack: &mut SmallVec<[(NodeId, NodeId, bool); 16]>,
        options: CloneOptions,
    ) {
        let (template_contents, shadow) = {
            let Some(el) = self.element(source) else {
                return;
            };
            let template_contents =
                if el.ns().is_html() && *self.tag_name(el) == local_name!("template") {
                    el.template_contents()
                } else {
                    None
                };
            (template_contents, el.shadow_root())
        };
        if let Some(contents) = template_contents {
            if self.links(contents).map(|links| links.kind) == Some(NodeKind::Document) {
                let clone_contents = self.create_node(NodeKind::Document);
                self.set_template_contents(target, Some(clone_contents));
                stack.push((contents, clone_contents, true));
            }
        }
        let Some(shadow) = shadow.filter(|_| options.clone_shadow_roots) else {
            return;
        };
        let Some((mode, shadow_options)) = self
            .shadow_root_data(shadow)
            .map(|data| (data.mode, data.options))
        else {
            return;
        };
        if !shadow_options.clonable {
            return;
        }
        if let Some(clone_shadow) = self.attach_shadow(target, mode) {
            self.set_shadow_root_options(clone_shadow, shadow_options);
            stack.push((shadow, clone_shadow, false));
        }
    }
}
