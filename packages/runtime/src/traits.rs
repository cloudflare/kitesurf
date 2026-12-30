// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Rust DOM trait hierarchy directly over Wave (`wave-dom`, `wave-layout`, `wave-paint`).
//! Replaces the 95k-LOC JS `dom-shim` with typed Rust traits backed directly by Wave's arenas.

use markup5ever::{LocalName, Namespace, ns};
use rustc_hash::FxHashMap;
use url::Url;
use wave_dom::element::{FormControlState, NamespaceId};
use wave_dom::{Damage, Document, NodeId, NodeKind, SelectorList, Viewport};
use wave_layout::geometry::{PhysicalPoint, PhysicalRect};
use wave_layout::query::{OffsetMetrics, ScrollMetrics};
use wave_layout::LayoutEngine;
use wave_paint::ksc0_sink::Ksc0Sink;
use wave_paint::DisplayListBuilder;
use wave_text::TextContext;

/// Maximum cached parsed CSS selectors per document.
const MAX_SELECTOR_CACHE: usize = 256;

/// Node count that enables per-layout cache trimming.
const HUGE_DOCUMENT_NODES: usize = 50_000;

/// Selector cache entries kept before trimming on huge documents.
const HUGE_DOCUMENT_SELECTOR_CACHE_LIMIT: usize = 64;

/// Damage flags that make layout stale. `Damage::PAINT` is intentionally left in `doc.damage()`
/// until the next paint, so it must not force a layout pass.
const LAYOUT_DAMAGE: Damage = Damage::STYLE
    .union(Damage::LAYOUT)
    .union(Damage::CONSTRUCT_BOX)
    .union(Damage::COUNTERS)
    .union(Damage::SLOTS);

#[inline]
fn has_layout_damage(damage: Damage) -> bool {
    let mut rest = damage;
    rest.remove(LAYOUT_DAMAGE);
    rest != damage
}

/// Unified Wave page state owned directly inside the single Wasm module.
pub struct WavePage {
    pub doc: Document,
    pub text: TextContext,
    pub layout: LayoutEngine,
    pub paint: DisplayListBuilder,
    /// DocumentFragment roots (Wave currently uses NodeKind::Document for detached roots;
    /// tracking fragment ids in a small set keeps Document vs DocumentFragment distinct).
    pub fragments: rustc_hash::FxHashSet<NodeId>,
    /// Parsed CSS selector cache (fixes Wave's per-call Stylo selector re-parse).
    selector_cache: FxHashMap<String, SelectorList>,
    pub selector_cache_hits: u64,
    pub selector_cache_misses: u64,
    /// Tracks whether layout is stale relative to DOM/style mutations.
    pub layout_dirty: bool,
    pub layout_runs: u64,
    pub paint_runs: u64,
    pub last_ksc0_bytes: usize,
    pub last_ksc0_ops: u32,
    pub dom_ops: u64,
    /// True once the current page has parsed or created any `<iframe>` element.
    pub has_any_iframe: bool,
    /// Iframe element ids parsed with the current document's initial HTML.
    pub(crate) initial_iframes: rustc_hash::FxHashSet<u32>,
    /// Last timeline time in seconds passed to Stylo `resolve_styles_at`.
    pub animation_time_s: f64,
    /// Last node set as the document hover target by CDP mouse moves.
    pub hover_node: Option<NodeId>,
    /// UTF-16 selection inside a surrogate pair, which byte offsets cannot hold.
    pub text_selection_raw: Option<(NodeId, usize, usize, usize, usize)>,
}

fn contains_iframe_tag(html: &str) -> bool {
    html.as_bytes()
        .windows(7)
        .any(|w| w.eq_ignore_ascii_case(b"<iframe"))
}

impl WavePage {
    pub fn new(width: f32, height: f32) -> Self {
        let url = Url::parse("about:blank").expect("valid about:blank");
        let viewport = Viewport {
            width,
            height,
            hidpi_scale: 1.0,
        };
        let doc = Document::with_base_url(url, viewport);
        Self {
            doc,
            text: TextContext::new(),
            layout: LayoutEngine::new(),
            paint: DisplayListBuilder::new(),
            fragments: rustc_hash::FxHashSet::default(),
            selector_cache: FxHashMap::default(),
            selector_cache_hits: 0,
            selector_cache_misses: 0,
            layout_dirty: true,
            layout_runs: 0,
            paint_runs: 0,
            last_ksc0_bytes: 0,
            last_ksc0_ops: 0,
            dom_ops: 0,
            has_any_iframe: false,
            initial_iframes: rustc_hash::FxHashSet::default(),
            animation_time_s: 0.0,
            hover_node: None,
            text_selection_raw: None,
        }
    }

    /// Installs a parsed document and resets per-document layout, cache and iframe state.
    pub fn install_parsed_document(&mut self, doc: Document, has_iframe_hint: bool) {
        self.doc = doc;
        self.fragments.clear();
        self.selector_cache.clear();
        self.layout = LayoutEngine::new();
        self.layout_dirty = true;
        self.animation_time_s = 0.0;
        self.has_any_iframe = has_iframe_hint;
        self.initial_iframes.clear();
        self.text_selection_raw = None;
        if has_iframe_hint {
            let root = self.doc.root();
            self.initial_iframes = self
                .get_elements_by_tag_name(root, "iframe")
                .into_iter()
                .map(|node| node.raw())
                .collect();
        }
    }

    pub fn load_html(&mut self, html: &str, url_str: &str) {
        let url = Url::parse(url_str)
            .unwrap_or_else(|_| Url::parse("about:blank").expect("valid about:blank"));
        let viewport = self.doc.viewport();
        let doc = Document::parse_html(html, url, viewport);
        self.install_parsed_document(doc, contains_iframe_tag(html));
    }

    pub(crate) fn is_initial_iframe(&self, raw: u32) -> bool {
        self.initial_iframes.contains(&raw)
    }

    pub fn add_stylesheet(&mut self, css: &str) {
        self.doc.add_author_stylesheet(css);
        self.layout_dirty = true;
    }

    /// Resolves Stylo styles + Wave layout incrementally if dirty.
    pub fn ensure_layout(&mut self) {
        if !self.layout_dirty
            && !has_layout_damage(self.doc.damage())
            && !self.doc.has_unstyled_change()
        {
            return;
        }
        self.doc.resolve_styles_at(self.animation_time_s);
        self.layout
            .layout_document_incremental(&mut self.doc, &mut self.text);
        if self.doc.node_count() >= HUGE_DOCUMENT_NODES {
            self.text.shaper.release_spare();
            if self.selector_cache.len() > HUGE_DOCUMENT_SELECTOR_CACHE_LIMIT {
                self.selector_cache.clear();
            }
        }
        self.layout_dirty = false;
        self.layout_runs += 1;
    }

    /// Runs full Wave style + layout + KSC0 display-list paint.
    pub fn render_ksc0(&mut self) -> Vec<u8> {
        self.ensure_layout();
        let vp = self.doc.viewport();
        let clip = PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: vp.width,
            height: vp.height,
        };
        let mut sink = Ksc0Sink::new(vp.width.max(1.0) as u32, vp.height.max(1.0) as u32, false);
        self.paint.paint_document(
            &self.doc,
            self.layout.fragments(),
            self.layout.scroll(),
            clip,
            &mut sink,
        );
        self.last_ksc0_ops = sink.op_count();
        let bytes = sink.finish().to_vec();
        self.last_ksc0_bytes = bytes.len();
        self.paint_runs += 1;
        bytes
    }

    /// Cached selector parse + query, borrowing the cached list without cloning it.
    fn with_selector<R>(
        &mut self,
        selector: &str,
        query: impl FnOnce(&Document, &SelectorList) -> R,
    ) -> Result<R, String> {
        let key = selector.trim();
        if let Some(list) = self.selector_cache.get(key) {
            self.selector_cache_hits += 1;
            return Ok(query(&self.doc, list));
        }
        self.selector_cache_misses += 1;
        let parsed = self.doc.try_parse_selector_list(key)?;
        let result = query(&self.doc, &parsed);
        if self.selector_cache.len() >= MAX_SELECTOR_CACHE {
            self.selector_cache.clear();
        }
        self.selector_cache.insert(key.to_owned(), parsed);
        Ok(result)
    }

    #[inline]
    pub fn is_fragment(&self, node: NodeId) -> bool {
        self.fragments.contains(&node)
    }

    #[inline]
    pub fn mark_mutated(&mut self) {
        if has_layout_damage(self.doc.damage()) || self.doc.has_unstyled_change() {
            self.layout_dirty = true;
        }
    }
}

/// Core DOM Node trait implemented directly over Wave's `NodeArena`.
pub trait WaveNode {
    fn node_type(&self, node: NodeId) -> u16;
    fn parent_node(&self, node: NodeId) -> Option<NodeId>;
    fn parent_element(&self, node: NodeId) -> Option<NodeId>;
    fn first_child(&self, node: NodeId) -> Option<NodeId>;
    fn last_child(&self, node: NodeId) -> Option<NodeId>;
    fn next_sibling(&self, node: NodeId) -> Option<NodeId>;
    fn prev_sibling(&self, node: NodeId) -> Option<NodeId>;
    fn child_nodes(&self, node: NodeId) -> Vec<NodeId>;
    fn has_child_nodes(&self, node: NodeId) -> bool;
    fn is_connected(&self, node: NodeId) -> bool;
    fn contains(&self, ancestor: NodeId, other: NodeId) -> bool;
    fn get_root_node(&self, node: NodeId) -> NodeId;
    fn text_content(&self, node: NodeId) -> String;
    fn set_text_content(&mut self, node: NodeId, text: &str);
    fn append_child(&mut self, parent: NodeId, child: NodeId) -> bool;
    fn insert_before(&mut self, parent: NodeId, child: NodeId, reference: Option<NodeId>) -> bool;
    fn remove_child(&mut self, parent: NodeId, child: NodeId) -> bool;
    fn clone_node(&mut self, node: NodeId, deep: bool) -> NodeId;
}

/// CharacterData / Text / Comment trait over Wave's `TextBuffer` & inline 7-byte text.
pub trait WaveCharacterData {
    fn data(&self, node: NodeId) -> Option<&str>;
    fn set_data(&mut self, node: NodeId, text: &str) -> bool;
    fn append_data(&mut self, node: NodeId, extra: &str) -> bool;
}

/// Element trait over Wave's `ElementData`, `AttrPool`, and `SelectorList` cache.
pub trait WaveElement {
    fn local_name(&self, node: NodeId) -> Option<&LocalName>;
    fn namespace(&self, node: NodeId) -> Option<NamespaceId>;
    fn get_attribute(&self, node: NodeId, local: &LocalName) -> Option<(u32, &str)>;
    fn set_attribute(&mut self, node: NodeId, local: LocalName, value: &str) -> bool;
    fn set_attribute_ns(
        &mut self,
        node: NodeId,
        ns: NamespaceId,
        local: LocalName,
        prefix: Option<markup5ever::Prefix>,
        value: &str,
    ) -> bool;
    fn remove_attribute(&mut self, node: NodeId, local: &LocalName) -> bool;
    fn has_attribute(&self, node: NodeId, local: &LocalName) -> bool;
    fn attribute_names(&self, node: NodeId) -> Vec<String>;
    fn query_selector(&mut self, scope: NodeId, selector: &str) -> Result<Option<NodeId>, String>;
    fn query_selector_all(&mut self, scope: NodeId, selector: &str) -> Result<Vec<NodeId>, String>;
    fn matches(&mut self, node: NodeId, selector: &str) -> Result<bool, String>;
    fn closest(&mut self, node: NodeId, selector: &str) -> Result<Option<NodeId>, String>;
    fn inner_html(&self, node: NodeId) -> String;
    fn outer_html(&self, node: NodeId) -> String;
    fn set_inner_html(&mut self, node: NodeId, html: &str) -> bool;
    fn element_children(&self, node: NodeId) -> Vec<NodeId>;
    fn first_element_child(&self, node: NodeId) -> Option<NodeId>;
    fn last_element_child(&self, node: NodeId) -> Option<NodeId>;
    fn next_element_sibling(&self, node: NodeId) -> Option<NodeId>;
    fn prev_element_sibling(&self, node: NodeId) -> Option<NodeId>;
    fn get_elements_by_tag_name(&self, scope: NodeId, tag: &str) -> Vec<NodeId>;
    fn get_elements_by_class_name(&self, scope: NodeId, names: &str) -> Vec<NodeId>;
    // Form state directly in Wave
    fn input_value(&self, node: NodeId) -> String;
    fn set_input_value(&mut self, node: NodeId, value: &str);
    fn input_checked(&self, node: NodeId) -> bool;
    fn set_input_checked(&mut self, node: NodeId, checked: bool);
    fn template_content(&self, node: NodeId) -> Option<NodeId>;
}

/// Document creation & lookup trait over Wave's `Document`.
pub trait WaveDocument {
    fn document_root(&self) -> NodeId;
    fn document_element(&self) -> Option<NodeId>;
    fn document_element_of(&self, root: NodeId) -> Option<NodeId>;
    fn head_element(&self) -> Option<NodeId>;
    fn head_element_of(&self, root: NodeId) -> Option<NodeId>;
    fn body_element(&self) -> Option<NodeId>;
    fn body_element_of(&self, root: NodeId) -> Option<NodeId>;
    fn title(&self) -> String;
    fn set_title(&mut self, title: &str);
    fn create_element(&mut self, local: LocalName) -> NodeId;
    fn create_element_ns(&mut self, ns_uri: Option<&str>, qualified: &str) -> NodeId;
    fn create_text_node(&mut self, text: &str) -> NodeId;
    fn create_comment(&mut self, text: &str) -> NodeId;
    fn create_document_fragment(&mut self) -> NodeId;
    fn get_element_by_id(&self, id: &str) -> Option<NodeId>;
    fn active_element(&self) -> Option<NodeId>;
    fn set_focus(&mut self, node: Option<NodeId>);
}

/// Real CSSOM View geometry trait directly backed by `wave-layout`.
pub trait WaveGeometry {
    fn bounding_client_rect(&mut self, node: NodeId) -> PhysicalRect;
    fn client_rects(&mut self, node: NodeId) -> Vec<PhysicalRect>;
    fn offset_metrics(&mut self, node: NodeId) -> Option<OffsetMetrics>;
    fn scroll_metrics(&mut self, node: NodeId) -> Option<ScrollMetrics>;
    fn element_from_point(&mut self, x: f32, y: f32) -> Option<NodeId>;
}

impl WaveNode for WavePage {
    #[inline]
    fn node_type(&self, node: NodeId) -> u16 {
        if self.is_fragment(node) {
            return 11;
        }
        match self.doc.links(node).map(|l| l.kind) {
            Some(NodeKind::Element) => 1,
            Some(NodeKind::Text) => 3,
            Some(NodeKind::ProcessingInstruction) => 7,
            Some(NodeKind::Comment) => 8,
            Some(NodeKind::Document) => 9,
            Some(NodeKind::DocumentType) => 10,
            Some(NodeKind::ShadowRoot) => 11,
            None => 0,
        }
    }

    #[inline]
    fn parent_node(&self, node: NodeId) -> Option<NodeId> {
        self.doc.links(node).and_then(|l| l.parent)
    }

    #[inline]
    fn parent_element(&self, node: NodeId) -> Option<NodeId> {
        let p = self.parent_node(node)?;
        self.doc.is_element(p).then_some(p)
    }

    #[inline]
    fn first_child(&self, node: NodeId) -> Option<NodeId> {
        self.doc.links(node).and_then(|l| l.first_child())
    }

    #[inline]
    fn last_child(&self, node: NodeId) -> Option<NodeId> {
        self.doc.last_child(node)
    }

    #[inline]
    fn next_sibling(&self, node: NodeId) -> Option<NodeId> {
        self.doc.links(node).and_then(|l| l.next_sibling)
    }

    #[inline]
    fn prev_sibling(&self, node: NodeId) -> Option<NodeId> {
        self.doc.prev_sibling(node)
    }

    fn child_nodes(&self, node: NodeId) -> Vec<NodeId> {
        self.doc.children(node)
    }

    #[inline]
    fn has_child_nodes(&self, node: NodeId) -> bool {
        self.first_child(node).is_some()
    }

    #[inline]
    fn is_connected(&self, node: NodeId) -> bool {
        self.doc.is_in_document(node)
    }

    #[inline]
    fn contains(&self, ancestor: NodeId, other: NodeId) -> bool {
        self.doc.is_descendant_of(other, ancestor, true)
    }

    fn get_root_node(&self, node: NodeId) -> NodeId {
        let mut cur = node;
        while let Some(p) = self.parent_node(cur) {
            cur = p;
        }
        cur
    }

    fn text_content(&self, node: NodeId) -> String {
        match self.doc.links(node).map(|l| l.kind) {
            Some(NodeKind::Text | NodeKind::Comment) => {
                self.doc.text(node).unwrap_or("").to_owned()
            }
            Some(NodeKind::Document) if !self.is_fragment(node) => String::new(),
            _ => self.doc.text_content(node),
        }
    }

    fn set_text_content(&mut self, node: NodeId, text: &str) {
        self.dom_ops += 1;
        self.mark_mutated();
        let watch = crate::cdp::mutations::is_active();
        if let Some(kind) = self.doc.links(node).map(|l| l.kind) {
            if matches!(kind, NodeKind::Text | NodeKind::Comment) {
                if self.doc.set_text(node, text) && watch {
                    crate::cdp::mutations::record_char_data(node.raw(), text);
                }
                return;
            }
            if kind == NodeKind::Document && !self.is_fragment(node) {
                return;
            }
        }
        // Fast path: single existing text child -> update in place without detach/re-alloc.
        if let Some(first) = self.first_child(node)
            && self.next_sibling(first).is_none()
            && self.doc.is_text_node(first)
        {
            if text.is_empty() {
                if watch {
                    crate::cdp::mutations::record_child_removed(node.raw(), first.raw());
                }
                self.doc.detach_node(first);
            } else if self.doc.set_text(first, text) && watch {
                crate::cdp::mutations::record_char_data(first.raw(), text);
            }
            return;
        }
        if watch {
            for child in self.doc.children(node) {
                crate::cdp::mutations::record_child_removed(node.raw(), child.raw());
            }
        }
        let _ = self.doc.detach_all_children(node);
        if !text.is_empty() {
            let t = self.doc.create_text(text);
            if watch {
                crate::cdp::mutations::record_child_inserted(node.raw(), 0, t.raw());
            }
            self.doc.append_child(node, t);
        }
    }

    fn append_child(&mut self, parent: NodeId, child: NodeId) -> bool {
        self.insert_before(parent, child, None)
    }

    fn insert_before(&mut self, parent: NodeId, child: NodeId, reference: Option<NodeId>) -> bool {
        self.dom_ops += 1;
        if let Some(r) = reference
            && self.parent_node(r) != Some(parent)
        {
            return false;
        }
        self.mark_mutated();
        let watch = crate::cdp::mutations::is_active();
        // DocumentFragment splicing: move all children of the fragment into parent.
        if self.is_fragment(child) {
            let kids = self.doc.children(child);
            for k in kids {
                if watch {
                    crate::cdp::mutations::record_child_removed(child.raw(), k.raw());
                }
                self.doc.detach_node(k);
                let prev = if watch {
                    match reference {
                        Some(r) => self.prev_sibling(r),
                        None => self.last_child(parent),
                    }
                } else {
                    None
                };
                match reference {
                    Some(r) => {
                        self.doc.insert_before(r, k);
                    }
                    None => {
                        self.doc.append_child(parent, k);
                    }
                }
                if watch {
                    let prev_raw = prev.map_or(0, |n| n.raw());
                    crate::cdp::mutations::record_child_inserted(parent.raw(), prev_raw, k.raw());
                }
                if self.has_any_iframe {
                    let base = self.doc.base_url().clone();
                    crate::cdp::frames::on_iframe_inserted(self, k, &base);
                }
            }
            return true;
        }
        let prev = if watch {
            let mut p = match reference {
                Some(r) => self.prev_sibling(r),
                None => self.last_child(parent),
            };
            if p == Some(child) {
                p = self.prev_sibling(child);
            }
            p
        } else {
            None
        };
        if let Some(old) = self.parent_node(child) {
            self.doc.detach_node(child);
            if watch {
                crate::cdp::mutations::record_child_removed(old.raw(), child.raw());
            }
        }
        match reference {
            Some(r) => self.doc.insert_before(r, child),
            None => self.doc.append_child(parent, child),
        };
        if watch {
            let prev_raw = prev.map_or(0, |n| n.raw());
            crate::cdp::mutations::record_child_inserted(parent.raw(), prev_raw, child.raw());
        }
        if self.has_any_iframe {
            let base = self.doc.base_url().clone();
            crate::cdp::frames::on_iframe_inserted(self, child, &base);
        }
        true
    }

    fn remove_child(&mut self, parent: NodeId, child: NodeId) -> bool {
        self.dom_ops += 1;
        if self.parent_node(child) != Some(parent) {
            return false;
        }
        self.mark_mutated();
        self.doc.detach_node(child);
        if crate::cdp::mutations::is_active() {
            crate::cdp::mutations::record_child_removed(parent.raw(), child.raw());
        }
        if self.has_any_iframe {
            crate::cdp::frames::on_iframe_removed(self, child);
        }
        true
    }

    fn clone_node(&mut self, node: NodeId, deep: bool) -> NodeId {
        self.dom_ops += 1;
        if deep {
            return self.doc.deep_clone_node(node);
        }
        match self.doc.links(node).map(|l| l.kind) {
            Some(NodeKind::Element) => {
                let (local, ns_id, attrs) = {
                    let el = self.doc.element(node).expect("element");
                    let pool = self.doc.attr_pool();
                    let strings = self.doc.strings();
                    let attrs: Vec<(LocalName, NamespaceId, String)> = el
                        .attrs(pool)
                        .iter()
                        .map(|a| {
                            (
                                pool.names.name(a.name).clone(),
                                a.name.ns(),
                                strings.get(a.value).to_owned(),
                            )
                        })
                        .collect();
                    (self.doc.tag_name(el).clone(), el.ns(), attrs)
                };
                let cloned = self.doc.create_element(local, ns_id, None);
                for (local, ns_id, val) in attrs {
                    self.doc.set_attr(cloned, local, ns_id, None, &val);
                }
                cloned
            }
            Some(NodeKind::Text) => {
                let t = self.doc.text(node).unwrap_or("").to_owned();
                self.doc.create_text(&t)
            }
            Some(NodeKind::Comment) => {
                let t = self.doc.text(node).unwrap_or("").to_owned();
                self.doc.create_comment(&t)
            }
            _ if self.is_fragment(node) => self.create_document_fragment(),
            _ => self.doc.deep_clone_node(node),
        }
    }
}

impl WaveCharacterData for WavePage {
    #[inline]
    fn data(&self, node: NodeId) -> Option<&str> {
        self.doc.text(node)
    }

    #[inline]
    fn set_data(&mut self, node: NodeId, text: &str) -> bool {
        self.dom_ops += 1;
        self.mark_mutated();
        let ok = self.doc.set_text(node, text);
        if ok && crate::cdp::mutations::is_active() {
            crate::cdp::mutations::record_char_data(node.raw(), text);
        }
        ok
    }

    #[inline]
    fn append_data(&mut self, node: NodeId, extra: &str) -> bool {
        self.dom_ops += 1;
        self.mark_mutated();
        let ok = self.doc.append_text_in_place(node, extra);
        if ok
            && crate::cdp::mutations::is_active()
            && let Some(text) = self.doc.text(node)
        {
            crate::cdp::mutations::record_char_data(node.raw(), text);
        }
        ok
    }
}

impl WaveElement for WavePage {
    #[inline]
    fn local_name(&self, node: NodeId) -> Option<&LocalName> {
        self.doc.element(node).map(|e| self.doc.tag_name(e))
    }

    #[inline]
    fn namespace(&self, node: NodeId) -> Option<NamespaceId> {
        self.doc.element(node).map(|e| e.ns())
    }

    #[inline]
    fn get_attribute(&self, node: NodeId, local: &LocalName) -> Option<(u32, &str)> {
        let el = self.doc.element(node)?;
        let is_html = el.ns().is_html();
        let wanted = local.as_ref();
        let find = |wanted: &str| -> Option<(u32, &str)> {
            let pool = self.doc.attr_pool();
            let strings = self.doc.strings();
            let attrs = el.attrs(pool);
            for (rel, entry) in attrs.iter().enumerate() {
                let slot = el.attr_start + rel as u32;
                let local_str: &str = pool.names.name(entry.name).as_ref();
                let prefix_str = pool
                    .prefix(slot)
                    .map(|p| {
                        let s: &str = p.as_ref();
                        s
                    })
                    .filter(|s| !s.is_empty());
                let matches = if let Some(prefix_str) = prefix_str {
                    wanted.split_once(':').is_some_and(|(wp, wl)| {
                        if is_html {
                            prefix_str.eq_ignore_ascii_case(wp)
                                && local_str.eq_ignore_ascii_case(wl)
                        } else {
                            prefix_str == wp && local_str == wl
                        }
                    })
                } else if wanted.contains(':') {
                    false
                } else if is_html {
                    local_str.eq_ignore_ascii_case(wanted)
                } else {
                    local_str == wanted
                };
                if matches {
                    return Some((entry.value.index(), strings.get(entry.value)));
                }
            }
            None
        };
        if let Some(found) = find(wanted) {
            return Some(found);
        }
        // Fallback for attributes stored lowercase on non-HTML elements by an HTML parser.
        if !is_html && wanted.bytes().any(|b| b.is_ascii_uppercase()) {
            let lower = wanted.to_ascii_lowercase();
            return find(&lower);
        }
        None
    }

    #[inline]
    fn set_attribute(&mut self, node: NodeId, local: LocalName, value: &str) -> bool {
        self.dom_ops += 1;
        self.mark_mutated();
        let watch = crate::cdp::mutations::is_active();
        let name = watch.then(|| {
            let text: &str = local.as_ref();
            text.to_owned()
        });
        let ok = self
            .doc
            .set_attr(node, local, NamespaceId::None, None, value);
        if ok && let Some(name) = name {
            crate::cdp::mutations::record_attr_modified(node.raw(), &name, value);
        }
        ok
    }

    #[inline]
    fn set_attribute_ns(
        &mut self,
        node: NodeId,
        ns: NamespaceId,
        local: LocalName,
        prefix: Option<markup5ever::Prefix>,
        value: &str,
    ) -> bool {
        self.dom_ops += 1;
        self.mark_mutated();
        let watch = crate::cdp::mutations::is_active();
        let name = watch.then(|| {
            let local_str: &str = local.as_ref();
            match &prefix {
                Some(p) if !p.is_empty() => {
                    let prefix_str: &str = p.as_ref();
                    format!("{prefix_str}:{local_str}")
                }
                _ => local_str.to_owned(),
            }
        });
        let ok = self.doc.set_attr(node, local, ns, prefix, value);
        if ok && let Some(name) = name {
            crate::cdp::mutations::record_attr_modified(node.raw(), &name, value);
        }
        ok
    }

    #[inline]
    fn remove_attribute(&mut self, node: NodeId, local: &LocalName) -> bool {
        self.dom_ops += 1;
        let target = {
            let Some(el) = self.doc.element(node) else {
                return false;
            };
            let is_html = el.ns().is_html();
            let wanted = local.as_ref();
            let pool = self.doc.attr_pool();
            let attrs = el.attrs(pool);
            let find = |wanted: &str| -> Option<(LocalName, NamespaceId)> {
                for (rel, entry) in attrs.iter().enumerate() {
                    let slot = el.attr_start + rel as u32;
                    let local_str: &str = pool.names.name(entry.name).as_ref();
                    let prefix_str = pool
                        .prefix(slot)
                        .map(|p| {
                            let s: &str = p.as_ref();
                            s
                        })
                        .filter(|s| !s.is_empty());
                    let matches = if let Some(prefix_str) = prefix_str {
                        wanted.split_once(':').is_some_and(|(wp, wl)| {
                            if is_html {
                                prefix_str.eq_ignore_ascii_case(wp)
                                    && local_str.eq_ignore_ascii_case(wl)
                            } else {
                                prefix_str == wp && local_str == wl
                            }
                        })
                    } else if wanted.contains(':') {
                        false
                    } else if is_html {
                        local_str.eq_ignore_ascii_case(wanted)
                    } else {
                        local_str == wanted
                    };
                    if matches {
                        return Some((pool.names.name(entry.name).clone(), entry.name.ns()));
                    }
                }
                None
            };
            let mut found = find(wanted);
            if found.is_none() && !is_html && wanted.bytes().any(|b| b.is_ascii_uppercase()) {
                found = find(&wanted.to_ascii_lowercase());
            }
            found
        };
        let Some((actual, ns)) = target else {
            return false;
        };
        self.mark_mutated();
        let ok = self.doc.remove_attr(node, &actual, ns);
        if ok && crate::cdp::mutations::is_active() {
            let name: &str = actual.as_ref();
            crate::cdp::mutations::record_attr_removed(node.raw(), name);
        }
        ok
    }

    #[inline]
    fn has_attribute(&self, node: NodeId, local: &LocalName) -> bool {
        self.get_attribute(node, local).is_some()
    }

    fn attribute_names(&self, node: NodeId) -> Vec<String> {
        let Some(el) = self.doc.element(node) else {
            return Vec::new();
        };
        let pool = self.doc.attr_pool();
        let attrs = el.attrs(pool);
        let mut out = Vec::with_capacity(attrs.len());
        for (rel, entry) in attrs.iter().enumerate() {
            let slot = el.attr_start + rel as u32;
            match pool.prefix(slot).filter(|p| !p.is_empty()) {
                Some(prefix) => {
                    let local = pool.names.name(entry.name);
                    let mut name = String::with_capacity(prefix.len() + 1 + local.len());
                    name.push_str(prefix);
                    name.push(':');
                    name.push_str(local);
                    out.push(name);
                }
                None => out.push(pool.names.name(entry.name).to_string()),
            }
        }
        out
    }

    fn query_selector(&mut self, scope: NodeId, selector: &str) -> Result<Option<NodeId>, String> {
        self.dom_ops += 1;
        let trimmed = selector.trim();
        // Ultra-fast #id path at document root.
        if scope == self.doc.root()
            && let Some(id) = trimmed.strip_prefix('#')
            && !id.is_empty()
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Ok(self.doc.get_element_by_id(id));
        }
        self.with_selector(trimmed, |doc, list| doc.query_selector_in_raw(scope, list))
    }

    fn query_selector_all(&mut self, scope: NodeId, selector: &str) -> Result<Vec<NodeId>, String> {
        self.dom_ops += 1;
        self.with_selector(selector, |doc, list| {
            doc.query_selector_all_in_raw(scope, list)
        })
    }

    fn matches(&mut self, node: NodeId, selector: &str) -> Result<bool, String> {
        self.dom_ops += 1;
        self.with_selector(selector, |doc, list| doc.matches_selector_raw(node, list))
    }

    fn closest(&mut self, node: NodeId, selector: &str) -> Result<Option<NodeId>, String> {
        self.dom_ops += 1;
        self.with_selector(selector, |doc, list| doc.closest_raw(node, list))
    }

    fn inner_html(&self, node: NodeId) -> String {
        self.doc.inner_html(node)
    }

    fn outer_html(&self, node: NodeId) -> String {
        self.doc.outer_html(node)
    }

    fn set_inner_html(&mut self, node: NodeId, html: &str) -> bool {
        self.dom_ops += 1;
        self.mark_mutated();
        if !self.has_any_iframe && contains_iframe_tag(html) {
            self.has_any_iframe = true;
        }
        self.doc.set_inner_html(node, html)
    }

    fn element_children(&self, node: NodeId) -> Vec<NodeId> {
        let mut out = Vec::new();
        let mut cur = self.first_child(node);
        while let Some(c) = cur {
            if self.doc.is_element(c) {
                out.push(c);
            }
            cur = self.next_sibling(c);
        }
        out
    }

    fn first_element_child(&self, node: NodeId) -> Option<NodeId> {
        let mut cur = self.first_child(node);
        while let Some(c) = cur {
            if self.doc.is_element(c) {
                return Some(c);
            }
            cur = self.next_sibling(c);
        }
        None
    }

    fn last_element_child(&self, node: NodeId) -> Option<NodeId> {
        let mut cur = self.last_child(node);
        while let Some(c) = cur {
            if self.doc.is_element(c) {
                return Some(c);
            }
            cur = self.prev_sibling(c);
        }
        None
    }

    fn next_element_sibling(&self, node: NodeId) -> Option<NodeId> {
        let mut cur = self.next_sibling(node);
        while let Some(c) = cur {
            if self.doc.is_element(c) {
                return Some(c);
            }
            cur = self.next_sibling(c);
        }
        None
    }

    fn prev_element_sibling(&self, node: NodeId) -> Option<NodeId> {
        let mut cur = self.prev_sibling(node);
        while let Some(c) = cur {
            if self.doc.is_element(c) {
                return Some(c);
            }
            cur = self.prev_sibling(c);
        }
        None
    }

    fn get_elements_by_tag_name(&self, scope: NodeId, tag: &str) -> Vec<NodeId> {
        let wildcard = tag == "*";
        let lower = LocalName::from(tag.to_ascii_lowercase());
        let mut out = Vec::new();
        let mut stack = Vec::new();
        let mut cur = self.last_child(scope);
        while let Some(c) = cur {
            stack.push(c);
            cur = self.prev_sibling(c);
        }
        while let Some(n) = stack.pop() {
            if let Some(el) = self.doc.element(n)
                && (wildcard || self.doc.tag_name(el) == &lower)
            {
                out.push(n);
            }
            let mut ch = self.last_child(n);
            while let Some(c) = ch {
                stack.push(c);
                ch = self.prev_sibling(c);
            }
        }
        out
    }

    fn get_elements_by_class_name(&self, scope: NodeId, names: &str) -> Vec<NodeId> {
        let wanted: Vec<&str> = names.split_ascii_whitespace().collect();
        if wanted.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut stack = Vec::new();
        let mut cur = self.last_child(scope);
        while let Some(c) = cur {
            stack.push(c);
            cur = self.prev_sibling(c);
        }
        while let Some(n) = stack.pop() {
            if let Some(class_attr) = self.doc.attr(n, &markup5ever::local_name!("class"))
                && wanted
                    .iter()
                    .all(|w| class_attr.split_ascii_whitespace().any(|tok| tok == *w))
            {
                out.push(n);
            }
            let mut ch = self.last_child(n);
            while let Some(c) = ch {
                stack.push(c);
                ch = self.prev_sibling(c);
            }
        }
        out
    }

    fn input_value(&self, node: NodeId) -> String {
        if let Some(
            FormControlState::TextInput { value, .. } | FormControlState::TextArea { value, .. },
        ) = self.doc.form_control_state(node)
        {
            return value.clone();
        }
        if let Some(v) = self.doc.attr(node, &markup5ever::local_name!("value")) {
            return v.to_owned();
        }
        if is_checkable(&self.doc, node) {
            "on".to_owned()
        } else {
            String::new()
        }
    }

    fn set_input_value(&mut self, node: NodeId, value: &str) {
        self.dom_ops += 1;
        self.mark_mutated();
        if is_checkable(&self.doc, node) {
            self.doc.set_attr(
                node,
                markup5ever::local_name!("value"),
                NamespaceId::None,
                None,
                value,
            );
        } else {
            self.doc.set_text_input_value(node, value);
        }
        self.doc.refresh_form_validity();
    }

    fn input_checked(&self, node: NodeId) -> bool {
        if let Some(
            FormControlState::Checkbox { checked, .. } | FormControlState::Radio { checked },
        ) = self.doc.form_control_state(node)
        {
            return *checked;
        }
        self.doc
            .attr(node, &markup5ever::local_name!("checked"))
            .is_some()
    }

    fn set_input_checked(&mut self, node: NodeId, checked: bool) {
        self.dom_ops += 1;
        self.mark_mutated();
        self.doc.set_checkbox_checked(node, checked);
        self.doc.refresh_form_validity();
    }

    fn template_content(&self, node: NodeId) -> Option<NodeId> {
        self.doc.template_contents(node)
    }
}

impl WaveDocument for WavePage {
    #[inline]
    fn document_root(&self) -> NodeId {
        self.doc.root()
    }

    fn document_element(&self) -> Option<NodeId> {
        self.document_element_of(self.doc.root())
    }

    fn document_element_of(&self, root: NodeId) -> Option<NodeId> {
        self.first_element_child(root)
    }

    fn head_element(&self) -> Option<NodeId> {
        self.head_element_of(self.doc.root())
    }

    fn head_element_of(&self, root: NodeId) -> Option<NodeId> {
        let html = self.document_element_of(root)?;
        let mut cur = self.first_element_child(html);
        while let Some(el) = cur {
            if self.local_name(el) == Some(&markup5ever::local_name!("head")) {
                return Some(el);
            }
            cur = self.next_element_sibling(el);
        }
        None
    }

    fn body_element(&self) -> Option<NodeId> {
        self.body_element_of(self.doc.root())
    }

    fn body_element_of(&self, root: NodeId) -> Option<NodeId> {
        let html = self.document_element_of(root)?;
        let mut cur = self.first_element_child(html);
        while let Some(el) = cur {
            if let Some(name) = self.local_name(el)
                && (*name == markup5ever::local_name!("body")
                    || *name == markup5ever::local_name!("frameset"))
            {
                return Some(el);
            }
            cur = self.next_element_sibling(el);
        }
        None
    }

    fn title(&self) -> String {
        let Some(head) = self.head_element() else {
            return String::new();
        };
        let mut cur = self.first_element_child(head);
        while let Some(el) = cur {
            if self.local_name(el) == Some(&markup5ever::local_name!("title")) {
                return self.text_content(el);
            }
            cur = self.next_element_sibling(el);
        }
        String::new()
    }

    fn set_title(&mut self, title: &str) {
        if let Some(head) = self.head_element() {
            let mut cur = self.first_element_child(head);
            while let Some(el) = cur {
                if self.local_name(el) == Some(&markup5ever::local_name!("title")) {
                    self.set_text_content(el, title);
                    return;
                }
                cur = self.next_element_sibling(el);
            }
            let t_el = self.create_element(markup5ever::local_name!("title"));
            self.set_text_content(t_el, title);
            self.append_child(head, t_el);
        }
    }

    #[inline]
    fn create_element(&mut self, local: LocalName) -> NodeId {
        self.dom_ops += 1;
        if !self.has_any_iframe && str::eq_ignore_ascii_case(&local, "iframe") {
            self.has_any_iframe = true;
        }
        self.doc.create_element(local, NamespaceId::Html, None)
    }

    fn create_element_ns(&mut self, ns_uri: Option<&str>, qualified: &str) -> NodeId {
        self.dom_ops += 1;
        let ns = match ns_uri {
            Some("http://www.w3.org/1999/xhtml") => ns!(html),
            Some("http://www.w3.org/2000/svg") => ns!(svg),
            Some("http://www.w3.org/1998/Math/MathML") => ns!(mathml),
            Some("") | None => ns!(),
            Some(other) => Namespace::from(other),
        };
        let ns_id = NamespaceId::from_markup5ever(&ns);
        let local = if ns_id.is_html() {
            LocalName::from(qualified.to_ascii_lowercase())
        } else {
            LocalName::from(qualified)
        };
        if !self.has_any_iframe && ns_id.is_html() && str::eq_ignore_ascii_case(&local, "iframe") {
            self.has_any_iframe = true;
        }
        self.doc.create_element(local, ns_id, None)
    }

    #[inline]
    fn create_text_node(&mut self, text: &str) -> NodeId {
        self.dom_ops += 1;
        self.doc.create_text(text)
    }

    #[inline]
    fn create_comment(&mut self, text: &str) -> NodeId {
        self.dom_ops += 1;
        self.doc.create_comment(text)
    }

    fn create_document_fragment(&mut self) -> NodeId {
        self.dom_ops += 1;
        let id = self.doc.create_node(NodeKind::Document);
        self.fragments.insert(id);
        id
    }

    #[inline]
    fn get_element_by_id(&self, id: &str) -> Option<NodeId> {
        self.doc.get_element_by_id(id)
    }

    #[inline]
    fn active_element(&self) -> Option<NodeId> {
        self.doc
            .get_focussed_node_id()
            .or_else(|| self.body_element())
    }

    #[inline]
    fn set_focus(&mut self, node: Option<NodeId>) {
        match node {
            Some(n) => {
                self.doc.set_focus_to(n);
            }
            None => {
                self.doc.clear_focus();
            }
        }
    }
}

impl WaveGeometry for WavePage {
    fn bounding_client_rect(&mut self, node: NodeId) -> PhysicalRect {
        self.ensure_layout();
        self.layout
            .bounding_client_rect(node)
            .unwrap_or(PhysicalRect {
                x: 0.0,
                y: 0.0,
                width: 0.0,
                height: 0.0,
            })
    }

    fn client_rects(&mut self, node: NodeId) -> Vec<PhysicalRect> {
        self.ensure_layout();
        self.layout.client_rects(node)
    }

    fn offset_metrics(&mut self, node: NodeId) -> Option<OffsetMetrics> {
        self.ensure_layout();
        self.layout.offset_metrics(node)
    }

    fn scroll_metrics(&mut self, node: NodeId) -> Option<ScrollMetrics> {
        self.ensure_layout();
        self.layout.scroll_metrics(node)
    }

    fn element_from_point(&mut self, x: f32, y: f32) -> Option<NodeId> {
        self.ensure_layout();
        let hit = self.layout.hit_test(PhysicalPoint { x, y })?;
        let mut cur = hit.node_id;
        while let Some(node) = cur {
            if self.doc.is_element(node) {
                return Some(node);
            }
            cur = match self.parent_node(node) {
                Some(parent) => Some(parent),
                None => self.doc.shadow_root_data(node).map(|data| data.host),
            };
        }
        None
    }
}

#[inline]
fn is_checkable(doc: &Document, node: NodeId) -> bool {
    doc.attr(node, &markup5ever::local_name!("type"))
        .is_some_and(|t| t.eq_ignore_ascii_case("checkbox") || t.eq_ignore_ascii_case("radio"))
}
