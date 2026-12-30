// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Sand `DomView` and `MediaEnv` over a Wave document, with no per-node copies.

use sand::cascade::{AuthorSheet, DocumentIndex};
pub use sand::cascade::DocumentStyles;
pub use sand::computed::{StyleId, StylePool};
use sand::conditional::eval_media_query_list;
use sand::dom::{DefaultFontMetrics, DomView, ElementState, MediaEnv, MediaType, NamespaceId, NodeId};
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
        self.doc.element_at_slot(node.0)
    }

    fn attached_shadow(&self, node: NodeId) -> Option<NodeId> {
        self.id(self.element(node)?.shadow_root())
    }

    fn is_shadow_root(&self, node: NodeId) -> bool {
        self.wave(node)
            .and_then(|wave| self.doc.links(wave))
            .is_some_and(|links| links.kind == NodeKind::ShadowRoot)
    }

    /// No-namespace attribute lookup: ASCII case-insensitive on HTML, exact elsewhere.
    fn element_attr<'b>(&'b self, el: &ElementData, name: &str) -> Option<&'b str> {
        let pool = self.doc.attr_pool();
        let is_html = !self.doc.is_xml() && el.ns().is_html();
        pool.attrs(el).iter().find_map(|attr| {
            let local: &str = pool.names.name(attr.name);
            // HTML attr() and selectors lower the requested name.
            let is_same = if is_html {
                local
                    .bytes()
                    .eq(name.bytes().map(|b| b.to_ascii_lowercase()))
            } else {
                local == name
            };
            (is_same && attr.name.ns() == crate::NamespaceId::None)
                .then(|| self.doc.strings().get(attr.value))
        })
    }

    /// Attribute lookup for selectors: names fold case in HTML documents.
    fn selector_attr<'b>(&'b self, el: &ElementData, name: &str) -> Option<&'b str> {
        let pool = self.doc.attr_pool();
        let fold = !self.doc.is_xml();
        pool.attrs(el).iter().find_map(|attr| {
            let local: &str = pool.names.name(attr.name);
            let is_same = local == name || (fold && local.eq_ignore_ascii_case(name));
            (is_same && attr.name.ns() == crate::NamespaceId::None)
                .then(|| self.doc.strings().get(attr.value))
        })
    }
}

/// A defined state of `dir`, as the attribute gives it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DirState {
    Ltr,
    Rtl,
    Auto,
}

impl SandDom<'_> {
    /// The defined `dir` state of `node`, if the attribute sets one.
    pub(crate) fn dir_state(&self, node: NodeId) -> Option<DirState> {
        let value = self.attr_value(node, "dir")?;
        if value.eq_ignore_ascii_case("ltr") {
            Some(DirState::Ltr)
        } else if value.eq_ignore_ascii_case("rtl") {
            Some(DirState::Rtl)
        } else if value.eq_ignore_ascii_case("auto") {
            Some(DirState::Auto)
        } else {
            None
        }
    }

    /// The direction the element sets for itself, if any.
    pub(crate) fn own_dir(&self, node: NodeId) -> Option<&'static str> {
        let rtl = sand::selectors::own_direction(self, node)?;
        Some(if rtl { "rtl" } else { "ltr" })
    }
}

/// The defined `dir` state of `node`, if the attribute sets one.
pub(crate) fn dir_state(doc: &Document, node: WaveNodeId) -> Option<DirState> {
    SandDom::new(doc).dir_state(NodeId(node.index()))
}

/// The direction the element sets for itself, if any.
pub(crate) fn own_dir(doc: &Document, node: WaveNodeId) -> Option<&'static str> {
    SandDom::new(doc).own_dir(NodeId(node.index()))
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
    fn selector_attr_value(&self, node: NodeId, name: &str) -> Option<&str> {
        self.element(node)
            .and_then(|el| self.selector_attr(el, name))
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
    fn inline_style_base(&self, node: NodeId) -> Option<&str> {
        let node = self.wave(node)?;
        self.doc.inline_style_base(node).map(|base| base.as_str())
    }
    fn resolve_inline_url(&self, node: NodeId, url: &str) -> Option<String> {
        let base = self
            .wave(node)
            .and_then(|node| self.doc.inline_style_base(node))
            .unwrap_or_else(|| self.doc.base_url());
        base.join(url).ok().map(String::from)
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
        let el = self.element(node)?;
        let accepts = matches!(
            el.ns(),
            crate::NamespaceId::Html | crate::NamespaceId::Svg | crate::NamespaceId::MathMl
        );
        let pool = self.doc.attr_pool();
        let mut plain = None;
        for attr in pool.attrs(el) {
            let local: &str = pool.names.name(attr.name);
            if local != "lang" {
                continue;
            }
            if attr.name.ns() == crate::NamespaceId::Xml {
                return Some(self.doc.strings().get(attr.value));
            }
            if attr.name.ns() == crate::NamespaceId::None && accepts {
                plain = Some(self.doc.strings().get(attr.value));
            }
        }
        plain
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
    pub owner: Option<WaveNodeId>,
    pub media: Option<String>,
}
impl OwnedAuthorSheet {
    pub fn as_sheet(&self) -> AuthorSheet<'_> {
        AuthorSheet {
            css: &self.css,
            owner: self.owner.map(|id| NodeId(id.index())),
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
            let owner = Some(node);
            collect_tree_sheets(doc, node, owner, &media, &limits, &mut out);
        }
    }
    out
}

fn collect_tree_sheets(
    doc: &Document,
    root: WaveNodeId,
    owner: Option<WaveNodeId>,
    media: &SandDom<'_>,
    limits: &StyleLimits,
    out: &mut Vec<OwnedAuthorSheet>,
) {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if is_style_element(doc, node) && style_media_matches(doc, node, media, limits) {
            let media_text = media
                .element(NodeId(node.index()))
                .and_then(|el| media.element_attr(el, "media"))
                .filter(|text| !text.trim().is_empty())
                .map(str::to_owned);
            out.push(OwnedAuthorSheet {
                css: crate::flat_tree::text_content(doc, node),
                owner,
                media: media_text,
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
    fn media_type(&self) -> MediaType {
        if self.doc.is_print_media() {
            MediaType::Print
        } else {
            MediaType::Screen
        }
    }
    fn prefers_dark_color_scheme(&self) -> bool {
        self.doc.is_dark_color_scheme()
    }
    fn prefers_reduced_motion(&self) -> bool {
        self.doc.media_features().reduced_motion
    }
    fn prefers_contrast(&self) -> sand::dom::PrefersContrast {
        self.doc.media_features().contrast
    }
    fn forced_colors_active(&self) -> bool {
        self.doc.media_features().forced_colors
    }
    fn color_gamut(&self) -> sand::dom::ColorGamut {
        self.doc.media_features().color_gamut
    }
}

#[cfg(test)]
mod tests;
