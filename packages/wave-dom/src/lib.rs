// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![deny(unsafe_code)]

//! Wasm32-first DOM storage, HTML/XML parsing, Shadow flat-tree, and Stylo 0.25 bridge.

pub mod arena;
pub mod counters;
pub mod element;
pub mod flat_tree;
pub mod parse;
pub mod stylo_bridge;
pub mod text_buf;
pub mod ua_css;

use std::mem::size_of;
use std::num::NonZeroU32;

use arena::ChunkedArena;
use element::{AttrPool, ElementData, NamespaceId, ShadowRootData, ShadowRootMode};
use markup5ever::{LocalName, Prefix};
use rustc_hash::FxHashMap;
use servo_arc::Arc as ServoArc;
use style::context::QuirksMode;
use style::device::servo::FontMetricsProvider;
use style::device::Device;
use style::media_queries::MediaType;
use style::shared_lock::SharedRwLock;
use style::stylesheets::{AllowImportRules, Origin, Stylesheet, UrlExtraData};
use style::stylist::Stylist;
use style::values::specified::font::QueryFontMetricsFlags;
use text_buf::{StringInterner, TextBuffer, TextSpan};
use url::Url;

const _: () = assert!(size_of::<NodeId>() == 4);
const _: () = assert!(size_of::<Option<NodeId>>() == 4);
const _: () = assert!(size_of::<TreeLinks>() == 24);

/// Sentinel `payload_idx` for nodes without a typed side-arena payload.
pub const NO_PAYLOAD: u32 = u32::MAX;

/// Identifier of a node in a [`Document`].
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct NodeId(NonZeroU32);

impl NodeId {
    /// Build an id from a zero-based arena index.
    #[inline]
    pub fn from_index(index: u32) -> Option<Self> {
        index.checked_add(1).and_then(NonZeroU32::new).map(Self)
    }

    /// Return the zero-based arena index.
    #[inline]
    pub fn index(self) -> u32 {
        self.0.get() - 1
    }

    /// Return the raw non-zero identifier value.
    #[inline]
    pub fn raw(self) -> u32 {
        self.0.get()
    }
}

/// Kind of node stored in a [`Document`].
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
#[repr(u8)]
pub enum NodeKind {
    #[default]
    Document,
    Element,
    Text,
    Comment,
    ShadowRoot,
    DocumentType,
}

/// Intrusive tree links, kind tag, and typed payload index (24 B).
/// The first child's `prev_sibling_raw` stores the last child as a circular back-link.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct TreeLinks {
    pub parent: Option<NodeId>,
    pub first_child: Option<NodeId>,
    pub(crate) prev_sibling_raw: Option<NodeId>,
    pub next_sibling: Option<NodeId>,
    pub payload_idx: u32,
    pub kind: NodeKind,
    pub flags: u8,
    pub generation: u16,
}

impl Default for TreeLinks {
    fn default() -> Self {
        Self {
            parent: None,
            first_child: None,
            prev_sibling_raw: None,
            next_sibling: None,
            payload_idx: NO_PAYLOAD,
            kind: NodeKind::Document,
            flags: 0,
            generation: 0,
        }
    }
}

impl TreeLinks {
    /// Create unlinked links for a node of `kind`.
    pub fn new(kind: NodeKind) -> Self {
        Self {
            kind,
            ..Self::default()
        }
    }
}

/// Bit flags describing work invalidated by a DOM mutation.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct Damage(u8);

impl Damage {
    pub const NONE: Self = Self(0);
    pub const STYLE: Self = Self(1 << 0);
    pub const CONSTRUCT_BOX: Self = Self(1 << 1);
    pub const LAYOUT: Self = Self(1 << 2);
    pub const PAINT: Self = Self(1 << 3);
    pub const COUNTERS: Self = Self(1 << 4);
    pub const SLOTS: Self = Self(1 << 5);
    pub const ALL: Self = Self(
        Self::STYLE.0
            | Self::CONSTRUCT_BOX.0
            | Self::LAYOUT.0
            | Self::PAINT.0
            | Self::COUNTERS.0
            | Self::SLOTS.0,
    );

    /// Whether no damage flags are set.
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Whether every flag in `other` is set.
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// Add the flags in `other`.
    pub fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }

    /// Remove the flags in `other`.
    pub fn remove(&mut self, other: Self) {
        self.0 &= !other.0;
    }

    /// Return the union of two damage sets.
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Reset all flags to empty.
    pub fn clear(&mut self) {
        self.0 = 0;
    }
}

impl std::ops::BitOr for Damage {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self::Output {
        self.union(rhs)
    }
}

/// Stored `<!DOCTYPE>` metadata on a document.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DocType {
    pub name: String,
    pub public_id: String,
    pub system_id: String,
}

/// Viewport geometry driving Stylo media queries and layout.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Viewport {
    pub width: f32,
    pub height: f32,
    pub hidpi_scale: f32,
}

impl Default for Viewport {
    fn default() -> Self {
        Self {
            width: 800.0,
            height: 600.0,
            hidpi_scale: 1.0,
        }
    }
}

/// SoA DOM tree, text/string arenas, Shadow DOM slot maps, and Stylo 0.25 stylist.
pub struct Document {
    pub(crate) nodes: ChunkedArena<TreeLinks>,
    pub(crate) elements: ChunkedArena<ElementData>,
    pub(crate) text_spans: ChunkedArena<TextSpan>,
    pub(crate) shadows: ChunkedArena<ShadowRootData>,
    pub(crate) attr_pool: AttrPool,
    pub(crate) text_buf: TextBuffer,
    pub(crate) strings: StringInterner,
    pub(crate) slot_assignments: FxHashMap<NodeId, Vec<NodeId>>,
    pub(crate) assigned_slot: FxHashMap<NodeId, NodeId>,
    pub(crate) doctype: Option<DocType>,
    pub(crate) quirks_mode: QuirksMode,
    pub(crate) is_xml: bool,
    pub(crate) base_url: Url,
    pub(crate) url_extra_data: UrlExtraData,
    pub(crate) shared_lock: SharedRwLock,
    pub(crate) stylist: Box<Stylist>,
    pub(crate) author_stylesheets: Vec<ServoArc<Stylesheet>>,
    pub(crate) viewport: Viewport,
    root: NodeId,
    damage: Damage,
    pub(crate) inline_styles_dirty: bool,
}

#[cfg(target_arch = "wasm32")]
const _: () = assert!(size_of::<Document>() <= 512);

impl Document {
    /// Create a new document with a single root node and default viewport.
    pub fn new() -> Self {
        let base_url = Url::parse("about:blank").expect("static URL must parse");
        Self::with_base_url(base_url, Viewport::default())
    }

    /// Create a new document with an explicit base URL and viewport.
    pub fn with_base_url(base_url: Url, viewport: Viewport) -> Self {
        let mut nodes = ChunkedArena::new();
        let root_index = nodes.alloc(TreeLinks::new(NodeKind::Document));
        let root = NodeId::from_index(root_index).expect("root node index must fit");
        let url_extra_data = UrlExtraData::from(base_url.clone());
        let device = make_stylo_device(viewport, QuirksMode::NoQuirks);
        let mut stylist = Box::new(Stylist::new(device, QuirksMode::NoQuirks));
        let (shared_lock, ua_sheet) = cached_ua_stylesheet();
        {
            let guard = shared_lock.read();
            stylist.append_stylesheet(
                style::stylesheets::DocumentStyleSheet(ua_sheet.clone()),
                &guard,
            );
        }
        Self {
            nodes,
            elements: ChunkedArena::new(),
            text_spans: ChunkedArena::new(),
            shadows: ChunkedArena::new(),
            attr_pool: AttrPool::new(),
            text_buf: TextBuffer::new(),
            strings: StringInterner::new(),
            slot_assignments: FxHashMap::default(),
            assigned_slot: FxHashMap::default(),
            doctype: None,
            quirks_mode: QuirksMode::NoQuirks,
            is_xml: false,
            base_url,
            url_extra_data,
            shared_lock: shared_lock.clone(),
            stylist,
            author_stylesheets: Vec::new(),
            viewport,
            root,
            damage: Damage::ALL,
            inline_styles_dirty: false,
        }
    }

    /// Parse and append a User-Agent stylesheet into Stylo.
    pub fn add_ua_stylesheet(&mut self, css: &str) {
        let sheet = Stylesheet::from_str(
            css,
            self.url_extra_data.clone(),
            Origin::UserAgent,
            ServoArc::new(
                self.shared_lock
                    .wrap(style::media_queries::MediaList::empty()),
            ),
            self.shared_lock.clone(),
            None,
            None,
            self.quirks_mode,
            AllowImportRules::No,
        );
        let arc = ServoArc::new(sheet);
        let guard = self.shared_lock.read();
        self.stylist
            .append_stylesheet(style::stylesheets::DocumentStyleSheet(arc), &guard);
    }

    /// Return the document root node identifier.
    #[inline]
    pub fn root(&self) -> NodeId {
        self.root
    }

    /// Number of currently live nodes in the arena.
    #[inline]
    pub fn live_node_count(&self) -> usize {
        self.nodes.live_count()
    }

    /// Return the document quirks mode.
    #[inline]
    pub fn quirks_mode(&self) -> QuirksMode {
        self.quirks_mode
    }

    /// Update the document quirks mode and propagate to Stylo.
    pub fn set_quirks_mode(&mut self, mode: QuirksMode) {
        if self.quirks_mode != mode {
            self.quirks_mode = mode;
            self.stylist.set_quirks_mode(mode);
            self.damage.insert(Damage::STYLE | Damage::LAYOUT);
        }
    }

    /// Whether the document was parsed in XML/XHTML mode.
    #[inline]
    pub fn is_xml(&self) -> bool {
        self.is_xml
    }

    /// Set XML/XHTML document flag.
    pub fn set_xml(&mut self, is_xml: bool) {
        self.is_xml = is_xml;
    }

    /// Return the document base URL.
    #[inline]
    pub fn base_url(&self) -> &Url {
        &self.base_url
    }

    /// Return the shared Stylo lock.
    #[inline]
    pub fn shared_lock(&self) -> &SharedRwLock {
        &self.shared_lock
    }

    /// Return the viewport geometry.
    #[inline]
    pub fn viewport(&self) -> Viewport {
        self.viewport
    }

    /// Update the viewport and mark media/layout damage when dimensions change.
    pub fn set_viewport(&mut self, viewport: Viewport) {
        if self.viewport == viewport {
            return;
        }
        self.viewport = viewport;
        let device = make_stylo_device(viewport, self.quirks_mode);
        let guard = self.shared_lock.read();
        let guards = style::shared_lock::StylesheetGuards::same(&guard);
        let origins = self.stylist.set_device(device, &guards);
        self.stylist.force_stylesheet_origins_dirty(origins);
        self.damage
            .insert(Damage::STYLE | Damage::LAYOUT | Damage::PAINT);
    }

    /// Allocate a raw detached node with no side payload.
    pub fn create_node(&mut self, kind: NodeKind) -> NodeId {
        let index = self.nodes.alloc(TreeLinks::new(kind));
        NodeId::from_index(index).expect("node index must fit in NodeId")
    }

    /// Allocate a detached element node with an `ElementData` payload.
    pub fn create_element(
        &mut self,
        local_name: LocalName,
        ns: NamespaceId,
        prefix: Option<Prefix>,
    ) -> NodeId {
        let payload_idx = self
            .elements
            .alloc(ElementData::new(local_name, ns, prefix));
        let mut links = TreeLinks::new(NodeKind::Element);
        links.payload_idx = payload_idx;
        let index = self.nodes.alloc(links);
        NodeId::from_index(index).expect("element node index must fit")
    }

    /// Allocate a detached text node storing its bytes in the chunked text buffer.
    pub fn create_text(&mut self, text: &str) -> NodeId {
        let span = self.text_buf.push(text);
        let payload_idx = self.text_spans.alloc(span);
        let mut links = TreeLinks::new(NodeKind::Text);
        links.payload_idx = payload_idx;
        let index = self.nodes.alloc(links);
        NodeId::from_index(index).expect("text node index must fit")
    }

    /// Allocate a detached comment node storing its bytes in the chunked text buffer.
    pub fn create_comment(&mut self, text: &str) -> NodeId {
        let span = self.text_buf.push(text);
        let payload_idx = self.text_spans.alloc(span);
        let mut links = TreeLinks::new(NodeKind::Comment);
        links.payload_idx = payload_idx;
        let index = self.nodes.alloc(links);
        NodeId::from_index(index).expect("comment node index must fit")
    }

    /// Allocate and attach a shadow root to `host`, returning its node id.
    pub fn attach_shadow(&mut self, host: NodeId, mode: ShadowRootMode) -> Option<NodeId> {
        let host_payload = self.links(host)?.payload_idx;
        if self.links(host)?.kind != NodeKind::Element || host_payload == NO_PAYLOAD {
            return None;
        }
        if self.elements.get(host_payload)?.shadow_root().is_some() {
            return None;
        }
        let shadow_idx = self.shadows.alloc(ShadowRootData::new(host, mode));
        let mut links = TreeLinks::new(NodeKind::ShadowRoot);
        links.payload_idx = shadow_idx;
        let index = self.nodes.alloc(links);
        let shadow_id = NodeId::from_index(index).expect("shadow node index must fit");
        if let Some(el) = self.elements.get_mut(host_payload) {
            el.ensure_rare().shadow_root = Some(shadow_id);
        }
        self.damage
            .insert(Damage::SLOTS | Damage::CONSTRUCT_BOX | Damage::STYLE);
        Some(shadow_id)
    }

    /// Borrow a node's tree links.
    #[inline]
    pub fn links(&self, node: NodeId) -> Option<&TreeLinks> {
        self.nodes.get(node.index())
    }

    /// Return the last child of `parent`, using the first child's circular back-link.
    #[inline]
    pub fn last_child(&self, parent: NodeId) -> Option<NodeId> {
        self.links(parent)?
            .first_child
            .and_then(|fc| self.links(fc)?.prev_sibling_raw)
    }

    /// Return the previous sibling of `node`, or `None` when it is first or detached.
    #[inline]
    pub fn prev_sibling(&self, node: NodeId) -> Option<NodeId> {
        let links = self.links(node)?;
        let parent = links.parent?;
        if self.links(parent)?.first_child == Some(node) {
            None
        } else {
            links.prev_sibling_raw
        }
    }

    /// Borrow an element's data by `NodeId` in O(1) via shift+mask arena indexing.
    #[inline]
    pub fn element(&self, node: NodeId) -> Option<&ElementData> {
        let links = self.nodes.get(node.index())?;
        if links.kind != NodeKind::Element || links.payload_idx == NO_PAYLOAD {
            return None;
        }
        self.elements.get(links.payload_idx)
    }

    /// Mutably borrow an element's data by `NodeId`.
    #[inline]
    pub fn element_mut(&mut self, node: NodeId) -> Option<&mut ElementData> {
        let links = self.nodes.get(node.index())?;
        if links.kind != NodeKind::Element || links.payload_idx == NO_PAYLOAD {
            return None;
        }
        let idx = links.payload_idx;
        self.elements.get_mut(idx)
    }

    /// Borrow a shadow root's data by `NodeId`.
    #[inline]
    pub fn shadow_root_data(&self, node: NodeId) -> Option<&ShadowRootData> {
        let links = self.nodes.get(node.index())?;
        if links.kind != NodeKind::ShadowRoot || links.payload_idx == NO_PAYLOAD {
            return None;
        }
        self.shadows.get(links.payload_idx)
    }

    /// Whether the document currently has any live shadow roots.
    #[inline]
    pub fn has_shadow_roots(&self) -> bool {
        self.shadows.live_count() > 0
    }

    /// Borrow the text slice of a Text or Comment node.
    #[inline]
    pub fn text(&self, node: NodeId) -> Option<&str> {
        let links = self.nodes.get(node.index())?;
        if !matches!(links.kind, NodeKind::Text | NodeKind::Comment)
            || links.payload_idx == NO_PAYLOAD
        {
            return None;
        }
        let span = *self.text_spans.get(links.payload_idx)?;
        Some(self.text_buf.get(span))
    }

    /// Replace the text of a Text or Comment node.
    pub fn set_text(&mut self, node: NodeId, text: &str) -> bool {
        let Some(links) = self.nodes.get(node.index()) else {
            return false;
        };
        if !matches!(links.kind, NodeKind::Text | NodeKind::Comment)
            || links.payload_idx == NO_PAYLOAD
        {
            return false;
        }
        let idx = links.payload_idx;
        let Some(span) = self.text_spans.get_mut(idx) else {
            return false;
        };
        *span = self.text_buf.replace(*span, text);
        self.damage.insert(Damage::LAYOUT | Damage::PAINT);
        true
    }

    /// Append text to an existing text node in place when it sits at the chunk tail.
    pub fn append_text_in_place(&mut self, node: NodeId, extra: &str) -> bool {
        let Some(links) = self.nodes.get(node.index()) else {
            return false;
        };
        if links.kind != NodeKind::Text || links.payload_idx == NO_PAYLOAD {
            return false;
        }
        let idx = links.payload_idx;
        let Some(span) = self.text_spans.get_mut(idx) else {
            return false;
        };
        *span = self.text_buf.append_in_place(*span, extra);
        self.damage.insert(Damage::LAYOUT | Damage::PAINT);
        true
    }

    /// Set an attribute on an element, deduplicating its value in the document string pool.
    pub fn set_attr(
        &mut self,
        node: NodeId,
        local: LocalName,
        ns: NamespaceId,
        prefix: Option<Prefix>,
        value: &str,
    ) -> bool {
        let Some(links) = self.nodes.get(node.index()) else {
            return false;
        };
        if links.kind != NodeKind::Element || links.payload_idx == NO_PAYLOAD {
            return false;
        }
        let idx = links.payload_idx;
        let Some(el) = self.elements.get_mut(idx) else {
            return false;
        };
        if ns == NamespaceId::None && local == markup5ever::local_name!("style") {
            el.set_inline_style(None);
            self.inline_styles_dirty = true;
        }
        el.set_attr(
            &mut self.attr_pool,
            &mut self.strings,
            local,
            ns,
            prefix,
            value,
        );
        self.damage
            .insert(Damage::STYLE | Damage::LAYOUT | Damage::PAINT);
        true
    }

    /// Append a guaranteed-fresh attribute during HTML parsing without duplicate scanning.
    pub(crate) fn push_fresh_attr(
        &mut self,
        node: NodeId,
        local: LocalName,
        ns: NamespaceId,
        prefix: Option<Prefix>,
        value: &str,
    ) {
        let Some(links) = self.nodes.get(node.index()) else {
            return;
        };
        if links.kind != NodeKind::Element || links.payload_idx == NO_PAYLOAD {
            return;
        }
        let idx = links.payload_idx;
        let is_style = ns == NamespaceId::None && local == markup5ever::local_name!("style");
        if let Some(el) = self.elements.get_mut(idx) {
            el.push_fresh_attr(
                &mut self.attr_pool,
                &mut self.strings,
                local,
                ns,
                prefix,
                value,
            );
        }
        if is_style {
            self.inline_styles_dirty = true;
        }
    }

    /// Borrow the flat attribute and class pool for this document.
    #[inline]
    pub fn attr_pool(&self) -> &AttrPool {
        &self.attr_pool
    }

    /// Read an attribute value on an element (HTML / no-namespace fast path).
    #[inline]
    pub fn attr(&self, node: NodeId, local: &LocalName) -> Option<&str> {
        let el = self.element(node)?;
        el.attr(&self.attr_pool, &self.strings, local)
    }

    /// Read an attribute value with an explicit namespace.
    #[inline]
    pub fn attr_ns(&self, node: NodeId, ns: NamespaceId, local: &LocalName) -> Option<&str> {
        let el = self.element(node)?;
        el.attr_ns(&self.attr_pool, &self.strings, local, ns)
    }

    /// Borrow the document string interner.
    #[inline]
    pub fn strings(&self) -> &StringInterner {
        &self.strings
    }

    /// Parse and append an author CSS stylesheet into Stylo.
    pub fn add_author_stylesheet(&mut self, css: &str) {
        let sheet = Stylesheet::from_str(
            css,
            self.url_extra_data.clone(),
            Origin::Author,
            ServoArc::new(
                self.shared_lock
                    .wrap(style::media_queries::MediaList::empty()),
            ),
            self.shared_lock.clone(),
            None,
            None,
            self.quirks_mode,
            AllowImportRules::No,
        );
        let arc = ServoArc::new(sheet);
        let guard = self.shared_lock.read();
        self.stylist
            .append_stylesheet(style::stylesheets::DocumentStyleSheet(arc.clone()), &guard);
        self.author_stylesheets.push(arc);
        self.damage
            .insert(Damage::STYLE | Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
    }

    /// Append `child` as the last child of `parent`, detaching it from any prior parent.
    pub fn append_child(&mut self, parent: NodeId, child: NodeId) {
        if parent == child || self.nodes.get(parent.index()).is_none() {
            return;
        }
        if self.nodes.get(child.index()).is_none() {
            return;
        }
        self.detach_links(child);
        let first = self
            .nodes
            .get(parent.index())
            .and_then(|links| links.first_child);
        if let Some(first) = first {
            let last = self
                .links(first)
                .and_then(|links| links.prev_sibling_raw)
                .unwrap_or(first);
            if let Some(last_links) = self.links_mut(last) {
                last_links.next_sibling = Some(child);
            }
            if let Some(first_links) = self.links_mut(first) {
                first_links.prev_sibling_raw = Some(child);
            }
            if let Some(child_links) = self.links_mut(child) {
                child_links.parent = Some(parent);
                child_links.prev_sibling_raw = Some(last);
                child_links.next_sibling = None;
            }
        } else {
            if let Some(parent_links) = self.links_mut(parent) {
                parent_links.first_child = Some(child);
            }
            if let Some(child_links) = self.links_mut(child) {
                child_links.parent = Some(parent);
                child_links.prev_sibling_raw = Some(child);
                child_links.next_sibling = None;
            }
        }
        self.damage.insert(Damage::ALL);
    }

    /// Append a freshly created `child` at `parent`'s tail without detach or damage.
    pub(crate) fn append_fresh_child(&mut self, parent: NodeId, child: NodeId) {
        debug_assert!(self.links(child).is_some_and(|l| l.parent.is_none()));
        let Some(first) = self
            .nodes
            .get(parent.index())
            .map(|links| links.first_child)
        else {
            return;
        };
        if let Some(first) = first {
            let last = self
                .links(first)
                .and_then(|links| links.prev_sibling_raw)
                .unwrap_or(first);
            if let Some(last_links) = self.links_mut(last) {
                last_links.next_sibling = Some(child);
            }
            if let Some(first_links) = self.links_mut(first) {
                first_links.prev_sibling_raw = Some(child);
            }
            if let Some(child_links) = self.links_mut(child) {
                child_links.parent = Some(parent);
                child_links.prev_sibling_raw = Some(last);
                child_links.next_sibling = None;
            }
            return;
        }
        if let Some(parent_links) = self.links_mut(parent) {
            parent_links.first_child = Some(child);
        }
        if let Some(child_links) = self.links_mut(child) {
            child_links.parent = Some(parent);
            child_links.prev_sibling_raw = Some(child);
            child_links.next_sibling = None;
        }
    }

    /// Insert `child` immediately before `reference` under `reference`'s parent.
    pub fn insert_before(&mut self, reference: NodeId, child: NodeId) {
        if reference == child {
            return;
        }
        let Some(parent) = self.links(reference).and_then(|links| links.parent) else {
            return;
        };
        if self.nodes.get(child.index()).is_none() {
            return;
        }
        self.detach_links(child);
        let prev = self.prev_sibling(reference);
        let prev_raw = if let Some(prev_id) = prev {
            if let Some(prev_links) = self.links_mut(prev_id) {
                prev_links.next_sibling = Some(child);
            }
            Some(prev_id)
        } else {
            let last = self.last_child(parent);
            if let Some(parent_links) = self.links_mut(parent) {
                parent_links.first_child = Some(child);
            }
            last
        };
        if let Some(child_links) = self.links_mut(child) {
            child_links.parent = Some(parent);
            child_links.prev_sibling_raw = prev_raw;
            child_links.next_sibling = Some(reference);
        }
        if let Some(ref_links) = self.links_mut(reference) {
            ref_links.prev_sibling_raw = Some(child);
        }
        self.damage.insert(Damage::ALL);
    }

    /// Detach `node` from its parent without freeing it.
    pub fn detach_node(&mut self, node: NodeId) {
        if node == self.root {
            return;
        }
        self.detach_links(node);
        self.damage.insert(Damage::ALL);
    }

    /// Detach `node` and free its entire subtree from the arenas.
    pub fn remove_node(&mut self, node: NodeId) {
        if node == self.root || self.nodes.get(node.index()).is_none() {
            return;
        }
        self.detach_links(node);
        self.free_subtree(node);
        self.damage.insert(Damage::ALL);
    }

    /// Return the accumulated damage flags.
    #[inline]
    pub fn damage(&self) -> Damage {
        self.damage
    }

    /// Record additional damage flags.
    #[inline]
    pub fn mark_damage(&mut self, damage: Damage) {
        self.damage.insert(damage);
    }

    /// Return the accumulated damage flags and reset them to empty.
    #[inline]
    pub fn take_damage(&mut self) -> Damage {
        let taken = self.damage;
        self.damage.clear();
        taken
    }

    /// Release temporary scratch allocations retained between resolves.
    pub fn release_scratch(&mut self) {}

    /// Parse an HTML or XHTML document string with the default URL and viewport.
    pub fn from_html(html: &str) -> Self {
        let base_url = Url::parse("about:blank").expect("static URL must parse");
        Self::parse_html(html, base_url, Viewport::default())
    }

    /// Parse an HTML or XHTML document string into a new [`Document`].
    pub fn parse_html(html: &str, base_url: Url, viewport: Viewport) -> Self {
        parse::parse_html(html, base_url, viewport)
    }

    /// Run Stylo 0.25 cascade and style resolution on the document.
    pub fn resolve_styles(&mut self) {
        if self.has_shadow_roots() {
            flat_tree::assign_all_dirty_slots(self);
        }
        stylo_bridge::resolve_styles(self);
    }

    /// Return the computed styles for `node`, if resolved.
    #[inline]
    pub fn computed_style(
        &self,
        node: NodeId,
    ) -> Option<ServoArc<style::properties::ComputedValues>> {
        stylo_bridge::computed_style(self, node)
    }

    /// Inspect resolved computed styles for `node` without cloning its `Arc`.
    #[inline]
    pub fn with_computed_style<R>(
        &self,
        node: NodeId,
        f: impl FnOnce(&style::properties::ComputedValues) -> R,
    ) -> Option<R> {
        stylo_bridge::with_computed_style(self, node, f)
    }

    /// Find the first element matching a CSS selector list under `scope`.
    pub fn query_selector(&self, scope: NodeId, selector: &str) -> Result<Option<NodeId>, String> {
        stylo_bridge::query_selector(self, scope, selector)
    }

    /// Find all elements matching a CSS selector list under `scope`.
    pub fn query_selector_all(&self, scope: NodeId, selector: &str) -> Result<Vec<NodeId>, String> {
        stylo_bridge::query_selector_all(self, scope, selector)
    }

    /// Serialize `node` and its descendants as HTML.
    pub fn outer_html(&self, node: NodeId) -> String {
        flat_tree::serialize_outer_html(self, node)
    }

    /// Serialize `node`'s children as HTML.
    pub fn inner_html(&self, node: NodeId) -> String {
        flat_tree::serialize_inner_html(self, node)
    }

    /// Collect concatenated text content under `node`.
    pub fn text_content(&self, node: NodeId) -> String {
        flat_tree::text_content(self, node)
    }

    #[inline]
    fn links_mut(&mut self, node: NodeId) -> Option<&mut TreeLinks> {
        self.nodes.get_mut(node.index())
    }

    fn set_prev_sibling_raw(&mut self, node: NodeId, prev: Option<NodeId>) {
        if let Some(links) = self.links_mut(node) {
            links.prev_sibling_raw = prev;
        }
    }

    fn detach_links(&mut self, node: NodeId) {
        let Some(links) = self.nodes.get(node.index()).copied() else {
            return;
        };
        if let Some(parent) = links.parent {
            let is_first = self
                .nodes
                .get(parent.index())
                .is_some_and(|parent_links| parent_links.first_child == Some(node));
            if is_first {
                if let Some(parent_links) = self.links_mut(parent) {
                    parent_links.first_child = links.next_sibling;
                }
                if let Some(next) = links.next_sibling {
                    self.set_prev_sibling_raw(next, links.prev_sibling_raw);
                }
            } else if let Some(prev) = links.prev_sibling_raw {
                if let Some(prev_links) = self.links_mut(prev) {
                    prev_links.next_sibling = links.next_sibling;
                }
                if let Some(next) = links.next_sibling {
                    self.set_prev_sibling_raw(next, Some(prev));
                } else {
                    let first = self
                        .nodes
                        .get(parent.index())
                        .and_then(|parent_links| parent_links.first_child);
                    if let Some(first) = first {
                        self.set_prev_sibling_raw(first, Some(prev));
                    }
                }
            }
        }
        if let Some(node_links) = self.links_mut(node) {
            node_links.parent = None;
            node_links.prev_sibling_raw = None;
            node_links.next_sibling = None;
        }
    }

    fn free_subtree(&mut self, root: NodeId) {
        let mut stack = vec![root];
        while let Some(node) = stack.pop() {
            let Some(links) = self.nodes.free(node.index()) else {
                continue;
            };
            self.free_payload(links);
            let mut child = links.first_child;
            while let Some(child_id) = child {
                let next = self
                    .nodes
                    .get(child_id.index())
                    .and_then(|item| item.next_sibling);
                stack.push(child_id);
                child = next;
            }
        }
    }

    fn free_payload(&mut self, links: TreeLinks) {
        if links.payload_idx == NO_PAYLOAD {
            return;
        }
        match links.kind {
            NodeKind::Element => {
                if let Some(el) = self.elements.free(links.payload_idx) {
                    if let Some(shadow) = el.shadow_root() {
                        self.free_subtree(shadow);
                    }
                    if let Some(tpl) = el.template_contents() {
                        self.free_subtree(tpl);
                    }
                }
            }
            NodeKind::Text | NodeKind::Comment => {
                let _ = self.text_spans.free(links.payload_idx);
            }
            NodeKind::ShadowRoot => {
                let _ = self.shadows.free(links.payload_idx);
            }
            NodeKind::Document | NodeKind::DocumentType => {}
        }
    }
}

impl Default for Document {
    fn default() -> Self {
        Self::new()
    }
}

fn cached_ua_stylesheet() -> &'static (SharedRwLock, ServoArc<Stylesheet>) {
    static UA: std::sync::OnceLock<(SharedRwLock, ServoArc<Stylesheet>)> =
        std::sync::OnceLock::new();
    UA.get_or_init(|| {
        let lock = SharedRwLock::new();
        let url = Url::parse("about:ua").expect("static URL must parse");
        let sheet = Stylesheet::from_str(
            ua_css::HTML_UA_CSS,
            UrlExtraData::from(url),
            Origin::UserAgent,
            ServoArc::new(lock.wrap(style::media_queries::MediaList::empty())),
            lock.clone(),
            None,
            None,
            QuirksMode::NoQuirks,
            AllowImportRules::No,
        );
        (lock, ServoArc::new(sheet))
    })
}

fn make_stylo_device(viewport: Viewport, quirks_mode: QuirksMode) -> Device {
    let media_data = style::device::servo::MediaData {
        media_type: MediaType::screen(),
        viewport_size: euclid::Size2D::new(viewport.width, viewport.height),
        device_size: euclid::Size2D::new(
            viewport.width * viewport.hidpi_scale,
            viewport.height * viewport.hidpi_scale,
        ),
        device_pixel_ratio: euclid::Scale::new(viewport.hidpi_scale),
        quirks_mode,
        prefers_color_scheme: style::queries::values::PrefersColorScheme::Light,
        prefers_contrast: style::queries::values::PrefersContrast::NoPreference,
        prefers_reduced_motion: style::queries::values::PrefersReducedMotion::NoPreference,
        prefers_reduced_transparency:
            style::queries::values::PrefersReducedTransparency::NoPreference,
        primary_pointer_capabilities: style::servo::media_features::PointerCapabilities::FINE
            | style::servo::media_features::PointerCapabilities::HOVER,
        all_pointer_capabilities: style::servo::media_features::PointerCapabilities::FINE
            | style::servo::media_features::PointerCapabilities::HOVER,
    };
    let initial = style::properties::ComputedValues::initial_values_with_font_override(
        style::properties::style_structs::Font::initial_values(),
    );
    Device::new(
        initial,
        Box::new(DefaultFontMetricsProvider),
        Box::from("Submit"),
        (0x9e37_79b9_7f4a_7c15, 0xbf58_476d_1ce4_e5b9),
        media_data,
    )
}

#[derive(Debug)]
struct DefaultFontMetricsProvider;

impl FontMetricsProvider for DefaultFontMetricsProvider {
    fn query_font_metrics(
        &self,
        _vertical: bool,
        _font: &style::properties::style_structs::Font,
        base_size: style::values::computed::CSSPixelLength,
        _flags: QueryFontMetricsFlags,
    ) -> style::font_metrics::FontMetrics {
        let px = base_size.px();
        style::font_metrics::FontMetrics {
            x_height: Some(style::values::computed::Length::new(px * 0.5)),
            zero_advance_measure: Some(style::values::computed::Length::new(px * 0.5)),
            cap_height: Some(style::values::computed::Length::new(px * 0.7)),
            ic_width: Some(style::values::computed::Length::new(px)),
            ascent: style::values::computed::Length::new(px * 0.8),
            script_percent_scale_down: None,
            script_script_percent_scale_down: None,
        }
    }

    fn base_size_for_generic(
        &self,
        generic: style::values::computed::font::GenericFontFamily,
    ) -> style::values::computed::Length {
        let px = match generic {
            style::values::computed::font::GenericFontFamily::Monospace => 13.0,
            _ => 16.0,
        };
        style::values::computed::Length::new(px)
    }
}

#[cfg(test)]
mod tests {
    use super::{Damage, Document, NodeId, NodeKind, TreeLinks};
    use crate::element::{NamespaceId, ShadowRootMode};
    use markup5ever::LocalName;
    use std::mem::size_of;

    #[test]
    fn size_budgets_hold() {
        assert_eq!(size_of::<NodeId>(), 4);
        assert_eq!(size_of::<Option<NodeId>>(), 4);
        assert_eq!(size_of::<TreeLinks>(), 24);
    }

    #[test]
    fn element_text_and_attr_round_trip() {
        let mut doc = Document::new();
        let div = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
        doc.set_attr(div, LocalName::from("id"), NamespaceId::None, None, "hero");
        doc.set_attr(
            div,
            LocalName::from("class"),
            NamespaceId::None,
            None,
            "a b",
        );
        let txt = doc.create_text("hello");
        doc.append_text_in_place(txt, " world");
        doc.append_child(doc.root(), div);
        doc.append_child(div, txt);

        assert_eq!(doc.attr(div, &LocalName::from("id")), Some("hero"));
        assert_eq!(
            doc.element(div)
                .and_then(|e| e.id_str(&doc.attr_pool, &doc.strings)),
            Some("hero")
        );
        assert_eq!(
            doc.element(div).map(|e| e.classes(doc.attr_pool()).len()),
            Some(2)
        );
        assert_eq!(doc.text(txt), Some("hello world"));

        let shadow = doc.attach_shadow(div, ShadowRootMode::Open);
        assert!(shadow.is_some());
        assert_eq!(doc.element(div).and_then(|e| e.shadow_root()), shadow);
    }

    fn forward_children(doc: &Document, parent: NodeId) -> Vec<NodeId> {
        let mut out = Vec::new();
        let mut cur = doc.links(parent).and_then(|links| links.first_child);
        while let Some(id) = cur {
            out.push(id);
            cur = doc.links(id).and_then(|links| links.next_sibling);
        }
        out
    }

    fn backward_children(doc: &Document, parent: NodeId) -> Vec<NodeId> {
        let mut out = Vec::new();
        let mut cur = doc.last_child(parent);
        while let Some(id) = cur {
            out.push(id);
            cur = doc.prev_sibling(id);
        }
        out.reverse();
        out
    }

    fn assert_children(doc: &Document, parent: NodeId, expected: &[NodeId]) {
        assert_eq!(forward_children(doc, parent), expected);
        assert_eq!(backward_children(doc, parent), expected);
        assert_eq!(doc.last_child(parent), expected.last().copied());
        if let Some(&first) = expected.first() {
            assert_eq!(
                doc.links(first).and_then(|links| links.prev_sibling_raw),
                expected.last().copied()
            );
        } else {
            assert_eq!(doc.links(parent).and_then(|links| links.first_child), None);
        }
        for (index, &child) in expected.iter().enumerate() {
            assert_eq!(
                doc.links(child).and_then(|links| links.parent),
                Some(parent)
            );
            assert_eq!(
                doc.prev_sibling(child),
                index.checked_sub(1).map(|prev| expected[prev])
            );
        }
    }

    #[test]
    fn tree_append_insert_before_and_remove_keep_links_consistent() {
        let mut doc = Document::new();
        let root = doc.root();
        let first = doc.create_node(NodeKind::Element);
        let second = doc.create_node(NodeKind::Element);
        let middle = doc.create_node(NodeKind::Text);
        doc.append_child(root, first);
        doc.append_child(root, second);
        doc.insert_before(second, middle);

        assert_eq!(doc.links(first).and_then(|l| l.next_sibling), Some(middle));
        assert_eq!(doc.links(middle).and_then(|l| l.next_sibling), Some(second));
        assert_eq!(doc.prev_sibling(second), Some(middle));

        doc.remove_node(middle);
        assert_eq!(doc.links(first).and_then(|l| l.next_sibling), Some(second));
        assert!(doc.links(middle).is_none());
    }

    #[test]
    fn circular_child_links_track_append_insert_and_detach() {
        let mut doc = Document::new();
        let root = doc.root();
        assert_children(&doc, root, &[]);
        let a = doc.create_node(NodeKind::Element);
        let b = doc.create_node(NodeKind::Element);
        let c = doc.create_node(NodeKind::Element);
        let d = doc.create_node(NodeKind::Element);
        let e = doc.create_node(NodeKind::Element);

        doc.append_child(root, a);
        assert_children(&doc, root, &[a]);
        assert_eq!(
            doc.links(a).and_then(|links| links.prev_sibling_raw),
            Some(a)
        );
        assert_eq!(doc.prev_sibling(a), None);

        doc.append_child(root, b);
        assert_children(&doc, root, &[a, b]);
        doc.append_child(root, c);
        assert_children(&doc, root, &[a, b, c]);

        doc.insert_before(a, d);
        assert_children(&doc, root, &[d, a, b, c]);
        doc.insert_before(b, e);
        assert_children(&doc, root, &[d, a, e, b, c]);

        doc.append_child(root, d);
        assert_children(&doc, root, &[a, e, b, c, d]);
        doc.insert_before(a, d);
        assert_children(&doc, root, &[d, a, e, b, c]);

        doc.detach_node(d);
        assert_children(&doc, root, &[a, e, b, c]);
        assert_eq!(doc.last_child(d), None);
        assert_eq!(doc.prev_sibling(d), None);
        assert_eq!(doc.links(d).and_then(|links| links.prev_sibling_raw), None);

        doc.remove_node(e);
        assert_children(&doc, root, &[a, b, c]);
        assert!(doc.links(e).is_none());

        doc.detach_node(c);
        assert_children(&doc, root, &[a, b]);
        doc.detach_node(a);
        assert_children(&doc, root, &[b]);
        doc.detach_node(b);
        assert_children(&doc, root, &[]);
    }

    #[test]
    fn circular_child_links_track_remove_node_positions() {
        let mut doc = Document::new();
        let root = doc.root();
        let nodes: Vec<NodeId> = (0..4).map(|_| doc.create_node(NodeKind::Element)).collect();
        for &node in &nodes {
            doc.append_child(root, node);
        }
        assert_children(&doc, root, &nodes);

        doc.remove_node(nodes[0]);
        assert_children(&doc, root, &nodes[1..]);
        doc.remove_node(nodes[2]);
        assert_children(&doc, root, &[nodes[1], nodes[3]]);
        doc.remove_node(nodes[3]);
        assert_children(&doc, root, &[nodes[1]]);
        doc.remove_node(nodes[1]);
        assert_children(&doc, root, &[]);
    }

    #[test]
    fn append_fresh_child_keeps_circular_links_without_damage() {
        let mut doc = Document::new();
        let root = doc.root();
        let nodes: Vec<NodeId> = (0..3).map(|_| doc.create_node(NodeKind::Element)).collect();
        doc.take_damage();
        for &node in &nodes {
            doc.append_fresh_child(root, node);
        }
        assert_children(&doc, root, &nodes);
        assert!(doc.damage().is_empty());
    }

    #[test]
    fn damage_union_and_take() {
        let mut doc = Document::new();
        assert_eq!(doc.take_damage(), Damage::ALL);
        assert!(doc.damage().is_empty());
        doc.mark_damage(Damage::STYLE.union(Damage::PAINT));
        assert!(doc.damage().contains(Damage::STYLE));
        assert!(doc.damage().contains(Damage::PAINT));
        assert!(!doc.damage().contains(Damage::LAYOUT));
    }
}
