// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Sand `DomView` and `MediaEnv` over a Wave document, with no per-node copies.

use sand::cascade::{AuthorSheet, DocumentIndex};
pub use sand::cascade::DocumentStyles;
pub use sand::computed::{StyleId, StylePool};
use sand::conditional::eval_media_query_list;
use sand::dom::{DefaultFontMetrics, DomView, ElementState, MediaEnv, NamespaceId, NodeId};
use sand::limits::StyleLimits;
use sand::SandConfig;
use stylo_dom::ElementState as StyloState;
use crate::element::{ElementData, EL_HAS_ID, EL_HAS_PART, EL_HAS_STYLE_ATTR};
use crate::{Document, NodeId as WaveNodeId, NodeKind};

const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

/// Read-only Sand view over a Wave document. A Sand node id is an arena slot index,
/// rebuilt into a Wave id from that slot's current generation, so no map is kept.
pub struct SandDom<'a> {
    doc: &'a Document,
}

impl<'a> SandDom<'a> {
    pub fn new(doc: &'a Document) -> Self {
        Self { doc }
    }

    fn wave(&self, node: NodeId) -> Option<WaveNodeId> {
        WaveNodeId::from_parts(node.0, self.doc.node_slot_generation(node.0)?)
    }

    fn id(&self, node: Option<WaveNodeId>) -> Option<NodeId> {
        node.map(|id| NodeId(id.index()))
    }

    fn element(&self, node: NodeId) -> Option<&'a ElementData> {
        self.doc.element(self.wave(node)?)
    }

    fn attached_shadow(&self, node: NodeId) -> Option<NodeId> {
        let wave = self.wave(node)?;
        self.id(self.doc.element(wave)?.shadow_root())
    }

    fn is_shadow_root(&self, node: NodeId) -> bool {
        self.wave(node)
            .and_then(|wave| self.doc.links(wave))
            .is_some_and(|links| links.kind == NodeKind::ShadowRoot)
    }

    /// No-namespace attribute lookup, ASCII case-insensitive like the Sand contract.
    fn element_attr<'b>(&'b self, el: &ElementData, name: &str) -> Option<&'b str> {
        let pool = self.doc.attr_pool();
        pool.attrs(el).iter().find_map(|attr| {
            let local: &str = pool.names.name(attr.name);
            (attr.name.ns() == crate::NamespaceId::None && local.eq_ignore_ascii_case(name))
                .then(|| self.doc.strings().get(attr.value))
        })
    }
}

fn fnv1a(mut hash: u64, bytes: &[u8]) -> u64 {
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

macro_rules! state_map {
    ($s:expr, $($a:ident => $b:ident),* $(,)?) => {{
        let mut out = ElementState::EMPTY;
        $(if $s.contains(StyloState::$a) { out = out.union(ElementState::$b); })*
        out
    }};
}

fn map_state(state: StyloState) -> ElementState {
    state_map!(state,
        HOVER => HOVER, ACTIVE => ACTIVE, FOCUS => FOCUS, FOCUS_WITHIN => FOCUS_WITHIN,
        FOCUSRING => FOCUS_VISIBLE, CHECKED => CHECKED, INDETERMINATE => INDETERMINATE,
        DISABLED => DISABLED, ENABLED => ENABLED, REQUIRED => REQUIRED, OPTIONAL_ => OPTIONAL,
        READONLY => READ_ONLY, READWRITE => READ_WRITE, VALID => VALID, INVALID => INVALID,
        USER_VALID => USER_VALID, USER_INVALID => USER_INVALID, INRANGE => IN_RANGE,
        OUTOFRANGE => OUT_OF_RANGE, UNVISITED => LINK, VISITED => VISITED, URLTARGET => TARGET,
        DEFAULT => DEFAULT, DEFINED => DEFINED, FULLSCREEN => FULLSCREEN, MODAL => MODAL,
        POPOVER_OPEN => POPOVER_OPEN, OPEN => OPEN, PLACEHOLDER_SHOWN => PLACEHOLDER_SHOWN,
        AUTOFILL => AUTOFILL,
    )
}

fn map_namespace(ns: crate::NamespaceId) -> NamespaceId {
    match ns {
        crate::NamespaceId::Html => NamespaceId::Html,
        crate::NamespaceId::Svg => NamespaceId::Svg,
        crate::NamespaceId::MathMl => NamespaceId::MathMl,
        _ => NamespaceId::Other,
    }
}

impl DomView for SandDom<'_> {
    fn node_count(&self) -> usize {
        self.doc.node_slot_count()
    }
    fn root(&self) -> NodeId {
        NodeId(self.doc.root().index())
    }
    fn parent(&self, node: NodeId) -> Option<NodeId> {
        self.id(self.doc.links(self.wave(node)?)?.parent)
    }
    fn first_child(&self, node: NodeId) -> Option<NodeId> {
        if let Some(shadow) = self.attached_shadow(node) {
            return Some(shadow);
        }
        self.id(self.doc.links(self.wave(node)?)?.first_child())
    }
    fn last_child(&self, node: NodeId) -> Option<NodeId> {
        let wave = self.wave(node)?;
        if let Some(last) = self.doc.last_child(wave) {
            return self.id(Some(last));
        }
        self.attached_shadow(node)
    }
    fn prev_sibling(&self, node: NodeId) -> Option<NodeId> {
        let wave = self.wave(node)?;
        if let Some(prev) = self.doc.prev_sibling(wave) {
            return self.id(Some(prev));
        }
        if self.is_shadow_root(node) {
            return None;
        }
        self.attached_shadow(self.parent(node)?)
    }
    fn next_sibling(&self, node: NodeId) -> Option<NodeId> {
        let wave = self.wave(node)?;
        if let Some(next) = self.doc.links(wave)?.next_sibling {
            return self.id(Some(next));
        }
        if !self.is_shadow_root(node) {
            return None;
        }
        let host = self.doc.links(wave)?.parent?;
        self.id(self.doc.links(host)?.first_child())
    }
    fn has_shadow_roots(&self) -> bool {
        self.doc.has_shadow_roots()
    }
    fn flat_parent(&self, node: NodeId) -> Option<NodeId> {
        if !self.doc.has_shadow_roots() {
            return self.parent(node);
        }
        self.id(crate::flat_tree::flat_parent(self.doc, self.wave(node)?))
    }
    fn shadow_host(&self, node: NodeId) -> Option<NodeId> {
        let host = self
            .element(node)
            .is_some_and(|el| el.shadow_root().is_some());
        host.then_some(node)
    }
    fn assigned_slot(&self, node: NodeId) -> Option<NodeId> {
        self.id(self.doc.assigned_slot(self.wave(node)?))
    }
    fn container_size(&self, node: NodeId) -> Option<(f32, f32)> {
        self.doc.container_size(self.wave(node)?)
    }
    fn is_element(&self, node: NodeId) -> bool {
        self.element(node).is_some()
    }
    fn is_text(&self, node: NodeId) -> bool {
        let links = self.wave(node).and_then(|id| self.doc.links(id));
        links.is_some_and(|links| links.kind == NodeKind::Text)
    }
    fn text(&self, node: NodeId) -> Option<&str> {
        let wave = self.wave(node)?;
        (self.doc.links(wave)?.kind == NodeKind::Text)
            .then(|| self.doc.text(wave))
            .flatten()
    }
    fn is_empty_for_pseudo(&self, node: NodeId) -> bool {
        let Some(wave) = self.wave(node) else {
            return true;
        };
        let mut child = self.doc.links(wave).and_then(|links| links.first_child());
        while let Some(id) = child {
            let Some(links) = self.doc.links(id) else {
                return true;
            };
            let text = links.kind == NodeKind::Text
                && self.doc.text(id).is_some_and(|text| !text.is_empty());
            if links.kind == NodeKind::Element || text {
                return false;
            }
            child = links.next_sibling;
        }
        true
    }
    fn tag_name(&self, node: NodeId) -> Option<&str> {
        let name: &str = self.doc.tag_name(self.element(node)?);
        Some(name)
    }
    fn namespace(&self, node: NodeId) -> NamespaceId {
        self.element(node)
            .map_or(NamespaceId::Html, |el| map_namespace(el.ns()))
    }
    fn id_str(&self, node: NodeId) -> Option<&str> {
        self.element(node)?
            .id_str(self.doc.attr_pool(), self.doc.strings())
    }
    fn has_class(&self, node: NodeId, class_name: &str, ascii_case_insensitive: bool) -> bool {
        let Some(el) = self.element(node) else {
            return false;
        };
        el.classes(self.doc.attr_pool()).iter().any(|class| {
            let name: &str = &class.0;
            name == class_name || (ascii_case_insensitive && name.eq_ignore_ascii_case(class_name))
        })
    }
    fn for_each_class(&self, node: NodeId, f: &mut dyn FnMut(&str)) {
        let Some(el) = self.element(node) else { return };
        for class in el.classes(self.doc.attr_pool()) {
            let name: &str = &class.0;
            f(name);
        }
    }
    fn attr_value(&self, node: NodeId, name: &str) -> Option<&str> {
        self.element(node)
            .and_then(|el| self.element_attr(el, name))
    }
    fn has_any_attr_matching(&self, node: NodeId, mut pred: impl FnMut(&str) -> bool) -> bool {
        let Some(el) = self.element(node) else {
            return false;
        };
        let pool = self.doc.attr_pool();
        pool.attrs(el)
            .iter()
            .any(|attr| pred(pool.names.name(attr.name)))
    }
    fn for_each_attr_name(&self, node: NodeId, mut visit: impl FnMut(&str)) -> bool {
        let Some(el) = self.element(node) else {
            return true;
        };
        let pool = self.doc.attr_pool();
        for attr in pool.attrs(el) {
            visit(pool.names.name(attr.name));
        }
        true
    }
    fn element_state(&self, node: NodeId) -> ElementState {
        self.element(node)
            .map_or(ElementState::EMPTY, |el| map_state(el.state()))
    }
    fn inline_style(&self, node: NodeId) -> Option<&str> {
        let el = self.element(node)?;
        (el.flags & EL_HAS_STYLE_ATTR != 0)
            .then(|| self.element_attr(el, "style"))
            .flatten()
    }
    fn is_html_document(&self) -> bool {
        !self.doc.is_xml()
    }
    fn is_quirks_mode(&self) -> bool {
        self.doc.is_quirks_mode()
    }
    fn resolve_url(&self, url: &str) -> Option<String> {
        self.doc.base_url().join(url).ok().map(String::from)
    }
    fn lang_value(&self, node: NodeId) -> Option<&str> {
        self.attr_value(node, "lang")
    }
    fn has_part(&self, node: NodeId, part: &str) -> bool {
        let Some(el) = self.element(node) else {
            return false;
        };
        el.flags & EL_HAS_PART != 0
            && self
                .element_attr(el, "part")
                .is_some_and(|value| value.split_ascii_whitespace().any(|name| name == part))
    }
    fn element_fingerprint(&self, node: NodeId) -> u64 {
        let Some(el) = self.element(node) else {
            return 0;
        };
        let pool = self.doc.attr_pool();
        let mut hash = fnv1a(FNV_OFFSET_BASIS, pool.tag_name(el).as_bytes());
        for class in el.classes(pool) {
            let name: &str = &class.0;
            hash = fnv1a(fnv1a(hash, name.as_bytes()), &[0xff]);
        }
        let state = map_state(el.state()).0 as u64;
        let has_id = u64::from(el.flags & EL_HAS_ID != 0);
        let has_inline = u64::from(el.flags & EL_HAS_STYLE_ATTR != 0);
        (hash << 34) | (has_id << 33) | (has_inline << 32) | state
    }
}

/// One author stylesheet and the shadow root that owns it, or `None` for the document.
pub struct OwnedAuthorSheet {
    pub css: String,
    pub owner: Option<NodeId>,
}

impl OwnedAuthorSheet {
    pub fn as_sheet(&self) -> AuthorSheet<'_> {
        AuthorSheet {
            css: &self.css,
            owner: self.owner,
            resolve_url: None,
        }
    }
}

/// `html` parsed and styled by both engines, for tests that compare their results.
#[doc(hidden)]
pub fn styled_by_both(html: &str) -> (Document, DocumentStyles) {
    let mut doc = Document::from_html(html);
    doc.resolve_styles();
    let dom = SandDom::new(&doc);
    let config = SandConfig {
        ua_stylesheet: crate::ua_css::HTML_UA_CSS.to_owned(),
        ..SandConfig::default()
    };
    let owned = collect_author_sheets(&doc);
    let sheets: Vec<AuthorSheet<'_>> = owned.iter().map(OwnedAuthorSheet::as_sheet).collect();
    let index = DocumentIndex::build_with_owners(&dom, &dom, &config, &sheets);
    let styles = index.resolve(&DefaultFontMetrics);
    (doc, styles)
}

/// Author sheets in cascade order: document sheets, then each shadow root's.
pub fn collect_author_sheets(doc: &Document) -> Vec<OwnedAuthorSheet> {
    let media = SandDom::new(doc);
    let limits = StyleLimits::default();
    let mut out = Vec::new();
    collect_tree_sheets(doc, doc.root(), None, &media, &limits, &mut out);
    for (node, links) in doc.iter_nodes() {
        if links.kind == NodeKind::ShadowRoot {
            let owner = Some(NodeId(node.index()));
            collect_tree_sheets(doc, node, owner, &media, &limits, &mut out);
        }
    }
    out
}

fn collect_tree_sheets(
    doc: &Document,
    root: WaveNodeId,
    owner: Option<NodeId>,
    media: &SandDom<'_>,
    limits: &StyleLimits,
    out: &mut Vec<OwnedAuthorSheet>,
) {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if is_style_element(doc, node) && style_media_matches(doc, node, media, limits) {
            out.push(OwnedAuthorSheet {
                css: crate::flat_tree::text_content(doc, node),
                owner,
            });
        }
        let mut children = doc.children(node);
        children.reverse();
        stack.extend(children);
    }
}

fn is_style_element(doc: &Document, node: WaveNodeId) -> bool {
    let Some(el) = doc.element(node) else {
        return false;
    };
    let name: &str = doc.attr_pool().tag_name(el);
    el.ns().is_html() && name == "style"
}

fn style_media_matches(
    doc: &Document,
    node: WaveNodeId,
    media: &SandDom<'_>,
    limits: &StyleLimits,
) -> bool {
    let Some(el) = doc.element(node) else {
        return false;
    };
    match media.element_attr(el, "media") {
        Some(query) if !query.trim().is_empty() => eval_media_query_list(query, media, limits),
        _ => true,
    }
}

impl MediaEnv for SandDom<'_> {
    fn viewport_width(&self) -> f32 {
        self.doc.viewport().width
    }
    fn viewport_height(&self) -> f32 {
        self.doc.viewport().height
    }
    fn device_pixel_ratio(&self) -> f32 {
        self.doc.viewport().hidpi_scale
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ShadowRootMode;

    fn find(doc: &Document, selector: &str) -> WaveNodeId {
        doc.query_selector(doc.root(), selector)
            .expect("selector")
            .expect("element")
    }

    #[test]
    fn tree_order_text_comment_and_case_rules() {
        let mut doc = Document::from_html(
            "<div ID=\"Hero\" CLASS=\"Alpha beta\" data-X=\"1\">a<!--c--><p>b</p>\
             <svg viewBox=\"0 0 1 1\"><circle></circle></svg></div>",
        );
        let div = NodeId(find(&doc, "div").index());
        let svg = NodeId(find(&doc, "svg").index());
        let dom = SandDom::new(&doc);
        let text = dom.first_child(div).expect("text");
        let comment = dom.next_sibling(text).expect("comment");
        let p = dom.next_sibling(comment).expect("p");
        assert_eq!(dom.parent(text), Some(div));
        assert_eq!(dom.prev_sibling(p), Some(comment));
        assert_eq!(dom.next_sibling(p), Some(svg));
        assert_eq!(dom.text(text), Some("a"));
        assert_eq!(dom.text(comment), None);
        assert_eq!(dom.id_str(div), Some("Hero"));
        assert!(!dom.has_class(div, "alpha", false) && dom.has_class(div, "alpha", true));
        assert_eq!(dom.attr_value(div, "DATA-X"), Some("1"));
        assert_eq!(dom.namespace(svg), NamespaceId::Svg);
        assert_eq!(dom.attr_value(svg, "viewBox"), Some("0 0 1 1"));
        assert!(dom.is_quirks_mode() && dom.is_html_document());
        let strict = Document::from_html("<!DOCTYPE html>");
        assert!(!SandDom::new(&strict).is_quirks_mode());
        let hovered = find(&doc, "div");
        assert!(doc.set_element_state(hovered, StyloState::HOVER, true));
        let state = SandDom::new(&doc).element_state(div);
        assert!(state.contains(ElementState::HOVER) && !state.contains(ElementState::FOCUS));
    }

    #[test]
    fn shadow_host_flat_parent_and_assigned_slot() {
        let mut doc = Document::from_html("<div id=\"host\"><span slot=\"s\">hi</span></div>");
        let host = find(&doc, "#host");
        let slotted = find(&doc, "span");
        let shadow = doc
            .attach_shadow(host, ShadowRootMode::Open)
            .expect("shadow");
        assert!(doc.set_inner_html(shadow, "<slot name=\"s\"></slot>"));
        doc.flush_slot_assignments();
        let dom = SandDom::new(&doc);
        let h = NodeId(host.index());
        let sp = NodeId(slotted.index());
        let sh = NodeId(shadow.index());
        let slot = dom.first_child(sh).expect("slot");
        assert_eq!(dom.shadow_host(h), Some(h));
        assert_eq!(dom.flat_parent(sh), Some(h));
        assert_eq!(dom.flat_parent(sp), Some(slot));
        assert_eq!(dom.assigned_slot(sp), Some(slot));
    }
}
