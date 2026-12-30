//! Node slot allocation, node creation, doctype and processing-instruction payloads.
use crate::Document;
use crate::{
    Damage, DocTypeData, ElementData, ElementDataWrapper, ElementState, LocalName, MAX_NODES,
    NO_PAYLOAD, NamespaceId, NodeId, NodeKind, PiData, Prefix, RareDocumentData, ShadowRootData,
    ShadowRootMode, TreeLinks, is_valid_shadow_host,
};
use crate::names::{TAG_PLAIN_STATE, TAG_STATE_FROM_CHILDREN, TAG_STYLE};
use markup5ever::{local_name, Namespace};

impl Document {
    /// Node slot budget for this document, clamped to the addressable index space.
    pub(super) fn node_limit(&self) -> usize {
        self.rare_doc
            .as_deref()
            .and_then(|rare| rare.node_limit)
            .unwrap_or(MAX_NODES) as usize
    }

    /// Whether another node slot can be allocated, reusing a free slot when one exists.
    fn can_alloc_node(&self) -> bool {
        self.nodes.has_free_slot() || self.nodes.len() < self.node_limit()
    }

    /// Override the node slot budget, for tests and bounded parses.
    pub fn set_node_limit(&mut self, limit: u32) {
        self.rare_doc_mut().node_limit = Some(limit.min(MAX_NODES));
    }

    pub(super) fn alloc_node(&mut self, links: TreeLinks) -> NodeId {
        if !self.can_alloc_node() {
            return NodeId::OVERFLOW;
        }
        let index = self.nodes.alloc(links);
        let generation = self.nodes.generation(index).unwrap_or(1);
        if let Some(stored) = self.nodes.get_mut(index) {
            stored.generation = generation;
        }
        NodeId::from_parts(index, generation).unwrap_or(NodeId::OVERFLOW)
    }

    /// Allocate a raw detached node with no side payload.
    pub fn create_node(&mut self, kind: NodeKind) -> NodeId {
        if !self.can_alloc_node() {
            return NodeId::OVERFLOW;
        }
        let mut links = TreeLinks::new(kind);
        if matches!(kind, NodeKind::Text | NodeKind::Comment) {
            links.set_inline_text("");
        }
        self.alloc_node(links)
    }

    /// Return the document's persistent scratch root for fragment parsing.
    pub(crate) fn fragment_scratch_node(&mut self) -> NodeId {
        if let Some(id) = self
            .rare_doc
            .as_deref()
            .and_then(|rare| rare.fragment_scratch)
        {
            if self.links(id).is_some() {
                return id;
            }
        }
        if self.nodes.len() >= self.node_limit() {
            return NodeId::OVERFLOW;
        }
        let index = self.nodes.alloc_fresh(TreeLinks::new(NodeKind::Document));
        let generation = self.nodes.generation(index).unwrap_or(1);
        let id = NodeId::from_parts(index, generation).unwrap_or(NodeId::OVERFLOW);
        self.rare_doc_mut().fragment_scratch = Some(id);
        id
    }

    /// Store an element payload and its style slot, which share one index.
    pub(super) fn alloc_element_payload(&mut self, data: ElementData) -> u32 {
        self.has_svg_elements |= data.ns().is_svg();
        let payload_idx = self.elements.alloc(data);
        let styles_idx = self.element_styles.alloc(ElementDataWrapper::default());
        debug_assert_eq!(payload_idx, styles_idx);
        payload_idx
    }

    /// Allocate a detached element node with an `ElementData` payload.
    pub fn create_element(
        &mut self,
        local_name: LocalName,
        ns: NamespaceId,
        prefix: Option<Prefix>,
    ) -> NodeId {
        self.create_element_with_state(local_name, ns, prefix, true)
    }

    /// Allocate a parser-created element without the state refresh that an insert repeats.
    pub fn create_element_parsed(
        &mut self,
        local_name: LocalName,
        ns: NamespaceId,
        prefix: Option<Prefix>,
    ) -> NodeId {
        self.create_element_with_state(local_name, ns, prefix, false)
    }

    fn create_element_with_state(
        &mut self,
        local_name: LocalName,
        ns: NamespaceId,
        prefix: Option<Prefix>,
        refresh_state: bool,
    ) -> NodeId {
        if !self.can_alloc_node() {
            return NodeId::OVERFLOW;
        }
        let name = self.attr_pool.names.key(&local_name, ns);
        let has = |flag| ns.is_html() && self.attr_pool.names.has(name, flag);
        let is_plain = !ns.is_html() || has(TAG_PLAIN_STATE);
        let from_children = has(TAG_STATE_FROM_CHILDREN);
        let is_style = has(TAG_STYLE);
        let is_base = ns.is_html() && local_name == local_name!("base");
        let is_selectedcontent = ns.is_html() && local_name == local_name!("selectedcontent");
        let is_iframe = str::eq_ignore_ascii_case(&local_name, "iframe");
        let payload_idx = self.alloc_element_payload(ElementData::new(name, prefix));
        let mut links = TreeLinks::new(NodeKind::Element);
        links.set_payload_idx(payload_idx);
        let id = self.alloc_node(links);
        if is_base {
            let rare = self.rare_doc_mut();
            rare.base_elements = rare.base_elements.saturating_add(1);
        }
        if is_style {
            let rare = self.rare_doc_mut();
            rare.style_elements = rare.style_elements.saturating_add(1);
        }
        if is_selectedcontent {
            let rare = self.rare_doc_mut();
            rare.selectedcontent_elements = rare.selectedcontent_elements.saturating_add(1);
        }
        if is_iframe {
            let rare = self.rare_doc_mut();
            rare.iframe_elements = rare.iframe_elements.saturating_add(1);
        }
        if from_children {
            self.rare_doc_mut().has_state_from_children = true;
        }
        if is_plain {
            if let Some(el) = self.element_mut(id) {
                el.set_state(ElementState::DEFINED | ElementState::READONLY);
            }
        } else if refresh_state {
            self.refresh_element_state(id);
        } else {
            self.rare_doc_mut().parse_state_pending.insert(id);
        }
        id
    }

    /// Allocate a detached text node storing its bytes in its links or the chunked text buffer.
    pub fn create_text(&mut self, text: &str) -> NodeId {
        if !self.can_alloc_node() {
            return NodeId::OVERFLOW;
        }
        let mut links = TreeLinks::new(NodeKind::Text);
        if !links.set_inline_text(text) {
            let span = self.text_buf.push(text);
            links.set_text_span(span);
        }
        self.alloc_node(links)
    }

    /// Allocate a detached comment node storing its bytes in its links or the chunked text buffer.
    pub fn create_comment(&mut self, text: &str) -> NodeId {
        if !self.can_alloc_node() {
            return NodeId::OVERFLOW;
        }
        let mut links = TreeLinks::new(NodeKind::Comment);
        if !links.set_inline_text(text) {
            let span = self.text_buf.push(text);
            links.set_text_span(span);
        }
        self.alloc_node(links)
    }

    pub(super) fn clear_selector_cache(&self) {
        if let Some(rare) = self.rare_doc.as_deref() {
            rare.selector_cache.borrow_mut().clear();
            rare.sand_selector_cache.borrow_mut().clear();
        }
    }

    pub(super) fn rare_doc_mut(&mut self) -> &mut RareDocumentData {
        self.rare_doc
            .get_or_insert_with(|| Box::new(RareDocumentData::default()))
    }

    /// Allocate a detached document type node with its identifiers.
    pub fn create_document_type(&mut self, name: &str, public_id: &str, system_id: &str) -> NodeId {
        if !self.can_alloc_node() {
            return NodeId::OVERFLOW;
        }
        let id = self.alloc_node(TreeLinks::new(NodeKind::DocumentType));
        if let Some(links) = self.links_mut(id) {
            links.set_payload_idx(id.index());
        }
        self.rare_doc_mut().doctypes.insert(
            id.index(),
            DocTypeData {
                name: name.to_owned(),
                public_id: public_id.to_owned(),
                system_id: system_id.to_owned(),
            },
        );
        id
    }

    /// Allocate a detached processing instruction node.
    pub fn create_processing_instruction(&mut self, target: &str, data: &str) -> NodeId {
        if !self.can_alloc_node() {
            return NodeId::OVERFLOW;
        }
        let id = self.alloc_node(TreeLinks::new(NodeKind::ProcessingInstruction));
        if let Some(links) = self.links_mut(id) {
            links.set_payload_idx(id.index());
        }
        self.rare_doc_mut().pis.insert(
            id.index(),
            PiData {
                target: target.to_owned(),
                data: data.to_owned(),
            },
        );
        id
    }

    /// Return the first document type node under the document root.
    pub fn doctype_node(&self) -> Option<NodeId> {
        let mut child = self.links(self.root).and_then(|links| links.first_child());
        while let Some(id) = child {
            if self
                .links(id)
                .is_some_and(|links| links.kind == NodeKind::DocumentType)
            {
                return Some(id);
            }
            child = self.links(id).and_then(|links| links.next_sibling);
        }
        None
    }

    /// Borrow document type metadata for `node`.
    pub fn doctype_info(&self, node: NodeId) -> Option<&DocTypeData> {
        let links = self.links(node)?;
        if links.kind != NodeKind::DocumentType || links.payload_idx() == NO_PAYLOAD {
            return None;
        }
        self.rare_doc.as_deref()?.doctypes.get(&links.payload_idx())
    }

    /// Borrow processing instruction metadata for `node`.
    pub fn pi_info(&self, node: NodeId) -> Option<&PiData> {
        let links = self.links(node)?;
        if links.kind != NodeKind::ProcessingInstruction || links.payload_idx() == NO_PAYLOAD {
            return None;
        }
        self.rare_doc.as_deref()?.pis.get(&links.payload_idx())
    }

    /// Return the exact namespace atom for an element, including custom XML namespaces.
    pub fn element_namespace(&self, node: NodeId) -> Option<Namespace> {
        let el = self.element(node)?;
        if el.ns() == NamespaceId::Custom {
            return el.custom_namespace().cloned();
        }
        Some(el.ns().to_markup5ever())
    }

    /// Set the exact custom XML namespace for an element created with `NamespaceId::Custom`.
    pub fn set_element_custom_namespace(&mut self, node: NodeId, namespace: Namespace) -> bool {
        let Some(el) = self.element_mut(node) else {
            return false;
        };
        el.ensure_rare().custom_ns = Some(namespace);
        true
    }

    /// Set the custom element name that a script creates a built-in element with.
    pub fn set_is_value(&mut self, node: NodeId, value: &str) -> bool {
        let Some(el) = self.element_mut(node) else {
            return false;
        };
        el.ensure_rare().is_value = Some(value.into());
        true
    }

    /// Allocate and attach a shadow root to `host`, returning its node id.
    pub fn attach_shadow(&mut self, host: NodeId, mode: ShadowRootMode) -> Option<NodeId> {
        let (host_kind, host_payload) = {
            let host_links = self.links(host)?;
            (host_links.kind, host_links.payload_idx())
        };
        if host_kind != NodeKind::Element || host_payload == NO_PAYLOAD {
            return None;
        }
        let host_el = self.elements.get(host_payload)?;
        if !is_valid_shadow_host(&self.attr_pool, host_el) || host_el.shadow_root().is_some() {
            return None;
        }
        if !self.can_alloc_node() {
            return None;
        }
        let shadow_idx = self.shadows.alloc(ShadowRootData::new(host, mode));
        self.slots_dirty = true;
        let mut links = TreeLinks::new(NodeKind::ShadowRoot);
        links.parent = Some(host);
        links.set_payload_idx(shadow_idx);
        let shadow_id = self.alloc_node(links);
        if let Some(el) = self.elements.get_mut(host_payload) {
            el.ensure_rare().shadow_root = Some(shadow_id);
        }
        self.mark_preserve_damage();
        self.mark_node_dirty(host, true, true);
        self.damage
            .insert(Damage::SLOTS | Damage::CONSTRUCT_BOX | Damage::STYLE);
        Some(shadow_id)
    }
}
