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

use std::borrow::Cow;
use std::mem::size_of;
use std::num::NonZeroU32;

use arena::ChunkedArena;
use cssparser::Parser as CssParser;
use element::{
    AttrPool, AttrSpec, ElementData, NamespaceId, ShadowRootData, ShadowRootMode,
    EL_CONTENTEDITABLE, EL_HAS_STYLESHEET, EL_IS_LINK,
};
use markup5ever::{local_name, LocalName, Namespace, Prefix};
pub use parse::{ParseMode, ParseOptions};
use rustc_hash::{FxHashMap, FxHashSet};
use servo_arc::Arc as ServoArc;
use style::context::QuirksMode;
use style::device::servo::FontMetricsProvider;
use style::device::Device;
use style::media_queries::{MediaList, MediaType};
use style::parser::ParserContext;
use style::shared_lock::{Locked, SharedRwLock};
use style::stylesheets::{
    AllowImportRules, CssRule, DocumentStyleSheet, FontFaceRule, Namespaces, Origin, Stylesheet,
    UrlExtraData,
};
use style::stylist::{CascadeDataDifference, Stylist};
use style::substitution::AttrTaint;
use style::values::specified::font::QueryFontMetricsFlags;
use style_traits::ParsingMode;
use stylo_dom::ElementState;
use text_buf::{StringInterner, TextBuffer, TextSpan};
use url::Url;

const _: () = assert!(size_of::<NodeId>() == 4);
const _: () = assert!(size_of::<Option<NodeId>>() == 4);
const _: () = assert!(size_of::<TreeLinks>() == 24);

/// Sentinel `payload_idx` for nodes without a typed side-arena payload.
pub const NO_PAYLOAD: u32 = u32::MAX;

/// Per-node incremental style and layout dirty bits stored on [`TreeLinks::flags`].
pub const NODE_STYLE_DIRTY: u8 = 1 << 0;
pub const NODE_STYLE_DESCENDANT_DIRTY: u8 = 1 << 1;
pub const NODE_LAYOUT_DIRTY: u8 = 1 << 2;
pub const NODE_LAYOUT_DESCENDANT_DIRTY: u8 = 1 << 3;
pub const NODE_STYLE_SUBTREE_DIRTY: u8 = 1 << 4;

const NODE_INDEX_BITS: u32 = 24;
const NODE_INDEX_MASK: u32 = (1 << NODE_INDEX_BITS) - 1;

/// Identifier of a node in a [`Document`].
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct NodeId(NonZeroU32);

impl NodeId {
    /// Build an id from a zero-based arena index and generation.
    #[inline]
    pub fn from_parts(index: u32, generation: u8) -> Option<Self> {
        if index > NODE_INDEX_MASK {
            return None;
        }
        let generation = generation.max(1);
        let raw = (u32::from(generation) << NODE_INDEX_BITS) | index;
        NonZeroU32::new(raw).map(Self)
    }

    /// Build an id from a zero-based arena index with generation 1.
    #[inline]
    pub fn from_index(index: u32) -> Option<Self> {
        Self::from_parts(index, 1)
    }

    /// Build an id from its raw non-zero identifier value.
    #[inline]
    pub fn from_raw(raw: u32) -> Option<Self> {
        NonZeroU32::new(raw).map(Self)
    }

    /// Return the zero-based arena index.
    #[inline]
    pub fn index(self) -> u32 {
        self.0.get() & NODE_INDEX_MASK
    }

    /// Return the node generation.
    #[inline]
    pub fn generation(self) -> u8 {
        (self.0.get() >> NODE_INDEX_BITS) as u8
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
    ProcessingInstruction,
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
    pub generation: u8,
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
            generation: 1,
        }
    }
}

impl TreeLinks {
    /// Incremental style dirty bit for this node.
    pub const NODE_STYLE_DIRTY: u8 = NODE_STYLE_DIRTY;
    /// Incremental style dirty bit for a descendant of this node.
    pub const NODE_STYLE_DESCENDANT_DIRTY: u8 = NODE_STYLE_DESCENDANT_DIRTY;
    /// Incremental layout dirty bit for this node.
    pub const NODE_LAYOUT_DIRTY: u8 = NODE_LAYOUT_DIRTY;
    /// Incremental layout dirty bit for a descendant of this node.
    pub const NODE_LAYOUT_DESCENDANT_DIRTY: u8 = NODE_LAYOUT_DESCENDANT_DIRTY;
    /// Lazy whole-subtree style dirty bit expanded during collection.
    pub const NODE_STYLE_SUBTREE_DIRTY: u8 = NODE_STYLE_SUBTREE_DIRTY;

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

/// Stored `<!DOCTYPE>` metadata for a document type node.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DocTypeData {
    pub name: String,
    pub public_id: String,
    pub system_id: String,
}

/// Legacy alias for [`DocTypeData`].
pub type DocType = DocTypeData;

/// Stored processing instruction target and data.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PiData {
    pub target: String,
    pub data: String,
}

/// Rare per-document payloads allocated only when a document has them.
#[derive(Default)]
pub(crate) struct RareDocumentData {
    pub doctypes: FxHashMap<u32, DocTypeData>,
    pub pis: FxHashMap<u32, PiData>,
    pub dynamic_state: FxHashMap<NodeId, ElementState>,
    pub template_owners: FxHashMap<NodeId, NodeId>,
    pub contenteditable_attr_count: u32,
    pub base_elements: u32,
    pub first_base_href: Option<NodeId>,
    pub style_elements: u32,
    pub connected_style_elements: u32,
    pub disabled_container_attr_count: u32,
    pub dirty_controls: FxHashSet<NodeId>,
    pub selectedcontent_elements: u32,
    pub has_has_selector: bool,
    pub has_sibling_selector: bool,
    pub clonable_shadow_roots: FxHashSet<NodeId>,
    pub shadow_sheet_features: Vec<(NodeId, Option<NodeId>, bool, bool)>,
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

/// An author stylesheet entry with its owning DOM node and media list.
pub(crate) struct AuthorSheetEntry {
    pub sheet: ServoArc<Stylesheet>,
    pub owner: Option<NodeId>,
    pub media: Option<String>,
    pub disabled: bool,
    pub has_has_selector: bool,
    pub has_sibling_selector: bool,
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
    pub(crate) rare_doc: Option<Box<RareDocumentData>>,
    pub(crate) quirks_mode: QuirksMode,
    pub(crate) is_xml: bool,
    pub(crate) base_url: Url,
    pub(crate) document_url: Option<Box<Url>>,
    pub(crate) url_extra_data: UrlExtraData,
    pub(crate) shared_lock: SharedRwLock,
    pub(crate) stylist: Box<Stylist>,
    pub(crate) author_stylesheets: Vec<AuthorSheetEntry>,
    pub(crate) viewport: Viewport,
    root: NodeId,
    damage: Damage,
    pub(crate) inline_styles_dirty: bool,
    pub(crate) full_restyle_needed: bool,
    style_epoch: u32,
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
        init_style_prefs();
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
            rare_doc: None,
            quirks_mode: QuirksMode::NoQuirks,
            is_xml: false,
            base_url,
            document_url: None,
            url_extra_data,
            shared_lock: shared_lock.clone(),
            stylist,
            author_stylesheets: Vec::new(),
            viewport,
            root,
            damage: Damage::ALL,
            inline_styles_dirty: false,
            full_restyle_needed: true,
            style_epoch: 0,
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
        self.full_restyle_needed = true;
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
            self.full_restyle_needed = true;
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

    /// Return the document's original URL (before any `<base href>`).
    #[inline]
    pub fn document_url(&self) -> &Url {
        self.document_url.as_deref().unwrap_or(&self.base_url)
    }

    /// Update the document base URL and Stylo URL extra data.
    pub fn set_base_url(&mut self, url: Url) {
        if self.document_url.is_none() {
            self.document_url = Some(Box::new(self.base_url.clone()));
        }
        self.url_extra_data = UrlExtraData::from(url.clone());
        self.base_url = url;
        self.full_restyle_needed = true;
        self.damage
            .insert(Damage::STYLE | Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
    }

    /// Recompute the document base URL from the first connected non-inert `<base href>`.
    pub fn refresh_base_url(&mut self) {
        let original = self
            .document_url
            .as_deref()
            .cloned()
            .unwrap_or_else(|| self.base_url.clone());
        let found = self.find_first_base_href_entry();
        let resolved = found
            .as_ref()
            .and_then(|(_, href)| original.join(href).ok());
        let first_id = found.as_ref().map(|(id, _)| *id);
        if let Some(rare) = self.rare_doc.as_mut() {
            rare.first_base_href = first_id;
        } else if first_id.is_some() {
            self.rare_doc_mut().first_base_href = first_id;
        }
        let target = resolved.unwrap_or_else(|| original.clone());
        if target == self.base_url {
            return;
        }
        if self.document_url.is_none() {
            self.document_url = Some(Box::new(original));
        }
        self.url_extra_data = UrlExtraData::from(target.clone());
        self.base_url = target;
        self.full_restyle_needed = true;
        self.damage
            .insert(Damage::STYLE | Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
    }

    fn find_first_base_href_entry(&self) -> Option<(NodeId, String)> {
        let mut stack = vec![(self.root, false)];
        while let Some((id, inert)) = stack.pop() {
            let Some(links) = self.links(id) else {
                continue;
            };
            let child_inert = match links.kind {
                NodeKind::Element => {
                    let Some(el) = self.element(id) else {
                        continue;
                    };
                    if !inert && el.ns.is_html() && &*el.local_name == "base" {
                        if let Some(href) = self.attr(id, &local_name!("href")) {
                            return Some((id, href.to_owned()));
                        }
                    }
                    if el.ns.is_html() && &*el.local_name == "template" {
                        continue;
                    }
                    if el.ns.is_svg() {
                        let local: &str = &el.local_name;
                        !local.eq_ignore_ascii_case("foreignObject")
                    } else {
                        inert
                    }
                }
                NodeKind::Document => inert,
                NodeKind::ShadowRoot => true,
                _ => continue,
            };
            let mut child = self.last_child(id);
            while let Some(child_id) = child {
                stack.push((child_id, child_inert));
                child = self.prev_sibling(child_id);
            }
        }
        None
    }

    fn has_base_elements(&self) -> bool {
        self.rare_doc
            .as_ref()
            .is_some_and(|rare| rare.base_elements > 0)
    }

    fn base_context_is_inert(&self, node: NodeId) -> bool {
        let mut current = Some(node);
        let mut escaped_svg = false;
        while let Some(id) = current {
            let Some(links) = self.links(id) else {
                return true;
            };
            if links.kind == NodeKind::ShadowRoot {
                return true;
            }
            if links.kind == NodeKind::Document {
                return id != self.root;
            }
            if let Some(el) = self.element(id).filter(|el| el.ns.is_svg()) {
                let local: &str = &el.local_name;
                let foreign = local.eq_ignore_ascii_case("foreignObject");
                if !foreign && !escaped_svg {
                    return true;
                }
                escaped_svg |= foreign;
            }
            current = links.parent;
        }
        true
    }

    fn has_base_href_self(&self, node: NodeId) -> bool {
        self.element(node).is_some_and(|el| {
            el.ns.is_html()
                && &*el.local_name == "base"
                && el.has_attr(&self.attr_pool, &local_name!("href"))
        })
    }

    fn subtree_has_base_href(&self, root: NodeId) -> bool {
        if !self.has_base_elements() {
            return false;
        }
        if !self.has_base_href_self(root)
            && self.links(root).is_some_and(|l| l.first_child.is_none())
        {
            return false;
        }
        let mut found = self.has_base_href_self(root);
        let mut scan = vec![root];
        while let Some(id) = scan.pop() {
            if found {
                break;
            }
            let mut child = self.last_child(id);
            while let Some(child_id) = child {
                child = self.prev_sibling(child_id);
                if self.has_base_href_self(child_id) {
                    found = true;
                    break;
                }
                if self.is_html_tag(child_id, "template") {
                    continue;
                }
                scan.push(child_id);
            }
        }
        if !found {
            return false;
        }
        let mut stack = vec![(root, self.base_context_is_inert(root))];
        while let Some((id, inert)) = stack.pop() {
            let Some(links) = self.links(id) else {
                continue;
            };
            let child_inert = match links.kind {
                NodeKind::Element => {
                    let Some(el) = self.element(id) else {
                        continue;
                    };
                    if !inert
                        && el.ns.is_html()
                        && &*el.local_name == "base"
                        && el.has_attr(&self.attr_pool, &local_name!("href"))
                    {
                        return true;
                    }
                    if el.ns.is_html() && &*el.local_name == "template" {
                        continue;
                    }
                    if el.ns.is_svg() {
                        let local: &str = &el.local_name;
                        !local.eq_ignore_ascii_case("foreignObject")
                    } else {
                        inert
                    }
                }
                NodeKind::Document => inert,
                NodeKind::ShadowRoot => true,
                _ => continue,
            };
            let mut child = self.last_child(id);
            while let Some(child_id) = child {
                child = self.prev_sibling(child_id);
                stack.push((child_id, child_inert));
            }
        }
        false
    }

    fn is_ancestor_or_self(&self, ancestor: NodeId, node: NodeId) -> bool {
        let mut current = Some(node);
        while let Some(id) = current {
            if id == ancestor {
                return true;
            }
            current = self.next_ancestor_for_dirty(id);
        }
        false
    }

    fn appended_after_tracked(&self, tracked: NodeId, child: NodeId) -> bool {
        let Some(parent) = self.links(child).and_then(|links| links.parent) else {
            return false;
        };
        if let Some(tracked_parent) = self.links(tracked).and_then(|links| links.parent) {
            if parent == tracked_parent {
                return true;
            }
        }
        if self.is_ancestor_or_self(tracked, parent) || self.is_ancestor_or_self(parent, tracked) {
            return true;
        }
        self.node_precedes(tracked, child)
    }

    fn maybe_refresh_base_after_insert(&mut self, child: NodeId, appended_tail: bool) {
        if !self.has_base_elements() || !self.subtree_has_base_href(child) {
            return;
        }
        let tracked = self.rare_doc.as_ref().and_then(|rare| rare.first_base_href);
        let Some(tracked) = tracked else {
            self.refresh_base_url();
            return;
        };
        let tracked_ok = self.links(tracked).is_some()
            && self.attr(tracked, &local_name!("href")).is_some()
            && self.is_node_connected(tracked);
        if !tracked_ok {
            self.refresh_base_url();
            return;
        }
        if child == tracked || self.is_ancestor_or_self(child, tracked) {
            self.refresh_base_url();
            return;
        }
        if appended_tail && self.appended_after_tracked(tracked, child) {
            return;
        }
        if self.node_precedes(child, tracked) {
            self.refresh_base_url();
        }
    }

    fn maybe_refresh_base_after_removal(&mut self, node: NodeId) {
        if !self.has_base_elements() {
            return;
        }
        let tracked = self.rare_doc.as_ref().and_then(|rare| rare.first_base_href);
        if let Some(tracked) = tracked {
            if self.is_ancestor_or_self(node, tracked) {
                self.refresh_base_url();
            }
        }
    }

    fn maybe_refresh_base_after_href_change(&mut self, node: NodeId) {
        if !self.has_base_elements() {
            return;
        }
        let tracked = self.rare_doc.as_ref().and_then(|rare| rare.first_base_href);
        match tracked {
            None => {
                let connected = self.is_node_connected(node);
                if connected
                    && !self.base_context_is_inert(node)
                    && self.attr(node, &local_name!("href")).is_some()
                {
                    self.refresh_base_url();
                }
            }
            Some(tracked) if tracked == node => self.refresh_base_url(),
            Some(tracked) => {
                let connected = self.is_node_connected(node);
                if connected
                    && !self.base_context_is_inert(node)
                    && self.attr(node, &local_name!("href")).is_some()
                    && self.node_precedes(node, tracked)
                {
                    self.refresh_base_url();
                }
            }
        }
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
        drop(guard);
        for index in 0..self.shadows.len() as u32 {
            if let Some(data) = self.shadows.get_mut(index) {
                data.author_styles_dirty = true;
                data.author_stylesheets.force_dirty();
            }
        }
        self.full_restyle_needed = true;
        self.damage
            .insert(Damage::STYLE | Damage::LAYOUT | Damage::PAINT);
        self.bump_style_epoch();
    }

    /// Monotonic counter bumped whenever stylesheet registrations change.
    #[inline]
    pub fn style_epoch(&self) -> u32 {
        self.style_epoch
    }

    fn bump_style_epoch(&mut self) {
        self.style_epoch = self.style_epoch.wrapping_add(1);
        self.damage.insert(Damage::STYLE | Damage::LAYOUT);
        self.mark_layout_dirty(self.root);
    }

    fn alloc_node(&mut self, links: TreeLinks) -> NodeId {
        let index = self.nodes.alloc(links);
        let generation = self
            .nodes
            .generation(index)
            .expect("allocated node slot exists");
        if let Some(stored) = self.nodes.get_mut(index) {
            stored.generation = generation;
        }
        NodeId::from_parts(index, generation).expect("node index must fit in NodeId")
    }

    /// Allocate a raw detached node with no side payload.
    pub fn create_node(&mut self, kind: NodeKind) -> NodeId {
        self.alloc_node(TreeLinks::new(kind))
    }

    /// Allocate a detached element node with an `ElementData` payload.
    pub fn create_element(
        &mut self,
        local_name: LocalName,
        ns: NamespaceId,
        prefix: Option<Prefix>,
    ) -> NodeId {
        let is_base = ns.is_html() && &*local_name == "base";
        let is_style = ns.is_html() && &*local_name == "style";
        let is_selectedcontent = ns.is_html() && &*local_name == "selectedcontent";
        let payload_idx = self
            .elements
            .alloc(ElementData::new(local_name, ns, prefix));
        let mut links = TreeLinks::new(NodeKind::Element);
        links.payload_idx = payload_idx;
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
        self.refresh_element_state(id);
        id
    }

    /// Allocate a detached text node storing its bytes in the chunked text buffer.
    pub fn create_text(&mut self, text: &str) -> NodeId {
        let span = self.text_buf.push(text);
        let payload_idx = self.text_spans.alloc(span);
        let mut links = TreeLinks::new(NodeKind::Text);
        links.payload_idx = payload_idx;
        self.alloc_node(links)
    }

    /// Allocate a detached comment node storing its bytes in the chunked text buffer.
    pub fn create_comment(&mut self, text: &str) -> NodeId {
        let span = self.text_buf.push(text);
        let payload_idx = self.text_spans.alloc(span);
        let mut links = TreeLinks::new(NodeKind::Comment);
        links.payload_idx = payload_idx;
        self.alloc_node(links)
    }

    fn rare_doc_mut(&mut self) -> &mut RareDocumentData {
        self.rare_doc
            .get_or_insert_with(|| Box::new(RareDocumentData::default()))
    }

    /// Allocate a detached document type node with its identifiers.
    pub fn create_document_type(&mut self, name: &str, public_id: &str, system_id: &str) -> NodeId {
        let id = self.alloc_node(TreeLinks::new(NodeKind::DocumentType));
        if let Some(links) = self.links_mut(id) {
            links.payload_idx = id.index();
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
        let id = self.alloc_node(TreeLinks::new(NodeKind::ProcessingInstruction));
        if let Some(links) = self.links_mut(id) {
            links.payload_idx = id.index();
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
        let mut child = self.links(self.root).and_then(|links| links.first_child);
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
        if links.kind != NodeKind::DocumentType || links.payload_idx == NO_PAYLOAD {
            return None;
        }
        self.rare_doc.as_deref()?.doctypes.get(&links.payload_idx)
    }

    /// Borrow processing instruction metadata for `node`.
    pub fn pi_info(&self, node: NodeId) -> Option<&PiData> {
        let links = self.links(node)?;
        if links.kind != NodeKind::ProcessingInstruction || links.payload_idx == NO_PAYLOAD {
            return None;
        }
        self.rare_doc.as_deref()?.pis.get(&links.payload_idx)
    }

    /// Return the exact namespace atom for an element, including custom XML namespaces.
    pub fn element_namespace(&self, node: NodeId) -> Option<Namespace> {
        let el = self.element(node)?;
        if el.ns == NamespaceId::Custom {
            return el.custom_namespace().cloned();
        }
        Some(el.ns.to_markup5ever())
    }

    /// Set the exact custom XML namespace for an element created with `NamespaceId::Custom`.
    pub fn set_element_custom_namespace(&mut self, node: NodeId, namespace: Namespace) -> bool {
        let Some(el) = self.element_mut(node) else {
            return false;
        };
        el.ensure_rare().custom_ns = Some(namespace);
        true
    }

    /// Allocate and attach a shadow root to `host`, returning its node id.
    pub fn attach_shadow(&mut self, host: NodeId, mode: ShadowRootMode) -> Option<NodeId> {
        let host_links = *self.links(host)?;
        let host_payload = host_links.payload_idx;
        if host_links.kind != NodeKind::Element || host_payload == NO_PAYLOAD {
            return None;
        }
        let host_el = self.elements.get(host_payload)?;
        if !is_valid_shadow_host(host_el) || host_el.shadow_root().is_some() {
            return None;
        }
        let shadow_idx = self.shadows.alloc(ShadowRootData::new(host, mode));
        let mut links = TreeLinks::new(NodeKind::ShadowRoot);
        links.payload_idx = shadow_idx;
        let shadow_id = self.alloc_node(links);
        if let Some(el) = self.elements.get_mut(host_payload) {
            el.ensure_rare().shadow_root = Some(shadow_id);
        }
        self.full_restyle_needed = true;
        self.mark_node_dirty(host, true, true);
        self.damage
            .insert(Damage::SLOTS | Damage::CONSTRUCT_BOX | Damage::STYLE);
        Some(shadow_id)
    }

    /// Return the live node id at arena `index`, including its generation.
    pub(crate) fn node_id_at(&self, index: u32) -> Option<NodeId> {
        let generation = self.nodes.generation(index)?;
        NodeId::from_parts(index, generation)
    }

    fn set_node_flags(&mut self, node: NodeId, bits: u8) {
        if bits == 0 {
            return;
        }
        if let Some(links) = self.links_mut(node) {
            links.flags |= bits;
        }
    }

    fn next_ancestor_for_dirty(&self, node: NodeId) -> Option<NodeId> {
        let links = self.links(node)?;
        if let Some(parent) = links.parent {
            return Some(parent);
        }
        if links.kind == NodeKind::ShadowRoot {
            return self.shadow_root_data(node).map(|data| data.host);
        }
        None
    }

    fn propagate_descendant_flags(&mut self, from: NodeId, needed: u8) {
        if needed == 0 {
            return;
        }
        let mut current = self.next_ancestor_for_dirty(from);
        while let Some(id) = current {
            let already = match self.links_mut(id) {
                Some(links) => {
                    let had = links.flags & needed == needed;
                    links.flags |= needed;
                    had
                }
                None => break,
            };
            if already {
                break;
            }
            current = self.next_ancestor_for_dirty(id);
        }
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

    /// Whether `node` itself is marked layout dirty.
    #[inline]
    pub fn is_layout_dirty(&self, node: NodeId) -> bool {
        self.links(node)
            .is_some_and(|links| links.flags & NODE_LAYOUT_DIRTY != 0)
    }

    /// Whether `node` has a layout-dirty descendant.
    #[inline]
    pub fn has_dirty_layout_descendants(&self, node: NodeId) -> bool {
        self.links(node)
            .is_some_and(|links| links.flags & NODE_LAYOUT_DESCENDANT_DIRTY != 0)
    }

    /// Mark `node` layout dirty and flag its ancestors.
    pub fn mark_layout_dirty(&mut self, node: NodeId) {
        self.mark_node_dirty(node, false, true);
    }

    fn mark_style_subtree_dirty(&mut self, root: NodeId) {
        if self.links(root).is_none() {
            return;
        }
        if let Some(links) = self.links_mut(root) {
            links.flags |= NODE_STYLE_DIRTY | NODE_STYLE_SUBTREE_DIRTY;
        }
        self.propagate_descendant_flags(root, NODE_STYLE_DESCENDANT_DIRTY);
    }

    fn mark_slot_style_path_dirty(&mut self, slot: NodeId) {
        if self.links(slot).is_none() {
            return;
        }
        if let Some(links) = self.links_mut(slot) {
            links.flags |= NODE_STYLE_DIRTY | NODE_STYLE_DESCENDANT_DIRTY;
        }
        self.propagate_descendant_flags(slot, NODE_STYLE_DESCENDANT_DIRTY);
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

    fn is_auto_dir_scope(&self, node: NodeId) -> bool {
        let Some(el) = self.element(node) else {
            return false;
        };
        if !el.ns.is_html() {
            return false;
        }
        if &*el.local_name == "bdi" {
            return true;
        }
        self.attr(node, &local_name!("dir"))
            .is_some_and(|value| value.trim().eq_ignore_ascii_case("auto"))
    }

    pub(crate) fn mark_style_change_at(&mut self, node: NodeId) {
        if self.links(node).is_none() {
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
        self.mark_style_subtree_dirty(node);
        let sibling_selector = self.has_sibling_selector();
        if sibling_selector {
            self.mark_sibling_subtrees_dirty(node);
        }
        let mut ancestor = self.next_ancestor_for_dirty(node);
        while let Some(id) = ancestor {
            self.mark_node_dirty(id, true, false);
            if sibling_selector {
                if self.is_auto_dir_scope(id) {
                    self.mark_style_subtree_dirty(id);
                }
                self.mark_sibling_subtrees_dirty(id);
            }
            ancestor = self.next_ancestor_for_dirty(id);
        }
    }

    fn mark_child_list_change(&mut self, parent: NodeId) {
        self.mark_style_change_at(parent);
    }

    fn push_dirty_children(&self, id: NodeId, bits: u8, stack: &mut Vec<NodeId>) {
        let mut child = self.links(id).and_then(|links| links.first_child);
        while let Some(child_id) = child {
            child = self.links(child_id).and_then(|links| links.next_sibling);
            if self
                .links(child_id)
                .is_some_and(|links| links.flags & bits != 0)
            {
                stack.push(child_id);
            }
        }
        let shadow = self.element(id).and_then(|el| el.shadow_root());
        if let Some(shadow) = shadow {
            if self
                .links(shadow)
                .is_some_and(|links| links.flags & bits != 0)
            {
                stack.push(shadow);
            }
        }
        if let Some(assigned) = self.slot_assignments.get(&id) {
            for &assigned_id in assigned {
                let dirty = self.links(assigned_id).is_some_and(|links| {
                    links.kind == NodeKind::Element && links.flags & bits != 0
                });
                if dirty {
                    stack.push(assigned_id);
                }
            }
        }
    }

    fn has_traversal_children(&self, id: NodeId) -> bool {
        if self.links(id).and_then(|links| links.first_child).is_some() {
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
        let mut child = self.links(id).and_then(|links| links.first_child);
        while let Some(child_id) = child {
            child = self.links(child_id).and_then(|links| links.next_sibling);
            let kind = self.links(child_id).map(|links| links.kind);
            match kind {
                Some(NodeKind::Element) => {
                    if let Some(links) = self.links_mut(child_id) {
                        links.flags |= NODE_STYLE_DIRTY | NODE_STYLE_SUBTREE_DIRTY;
                    }
                    stack.push(child_id);
                }
                Some(NodeKind::ShadowRoot) | Some(NodeKind::Document) => {
                    if let Some(links) = self.links_mut(child_id) {
                        links.flags |= NODE_STYLE_SUBTREE_DIRTY;
                    }
                    stack.push(child_id);
                }
                _ => {}
            }
        }
        let shadow = self.element(id).and_then(|el| el.shadow_root());
        if let Some(shadow) = shadow {
            if let Some(links) = self.links_mut(shadow) {
                links.flags |= NODE_STYLE_SUBTREE_DIRTY;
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
                        links.flags |= NODE_STYLE_DIRTY | NODE_STYLE_SUBTREE_DIRTY;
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
            .is_some_and(|links| links.flags & bits != 0)
        {
            return;
        }
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            let Some(links) = self.links(id).copied() else {
                continue;
            };
            if links.flags & bits == 0 {
                continue;
            }
            let has_dirty_descendants = links.flags & descendant_bit != 0;
            if let Some(links) = self.links_mut(id) {
                links.flags &= !bits;
            }
            if has_dirty_descendants {
                self.push_dirty_children(id, bits, &mut stack);
            }
        }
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

    pub(crate) fn collect_style_dirty_elements(&mut self) -> Vec<NodeId> {
        let root = self.root;
        let bits = NODE_STYLE_DIRTY | NODE_STYLE_DESCENDANT_DIRTY | NODE_STYLE_SUBTREE_DIRTY;
        if !self
            .links(root)
            .is_some_and(|links| links.flags & bits != 0)
        {
            return Vec::new();
        }
        let mut dirty = Vec::new();
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            let Some(links) = self.links(id).copied() else {
                continue;
            };
            if links.flags & bits == 0 {
                continue;
            }
            if links.flags & NODE_STYLE_SUBTREE_DIRTY != 0 {
                let has_children = self.has_traversal_children(id);
                if let Some(mut_links) = self.links_mut(id) {
                    mut_links.flags &= !NODE_STYLE_SUBTREE_DIRTY;
                    if mut_links.kind == NodeKind::Element {
                        mut_links.flags |= NODE_STYLE_DIRTY;
                    }
                    if has_children {
                        mut_links.flags |= NODE_STYLE_DESCENDANT_DIRTY;
                    }
                }
                if links.kind == NodeKind::Element {
                    dirty.push(id);
                }
                self.mark_children_subtree_dirty(id, &mut stack);
                continue;
            }
            if links.kind == NodeKind::Element && links.flags & NODE_STYLE_DIRTY != 0 {
                dirty.push(id);
            }
            if links.flags & NODE_STYLE_DESCENDANT_DIRTY != 0 {
                self.push_dirty_children(id, bits, &mut stack);
            }
        }
        dirty
    }

    /// Borrow a node's tree links.
    #[inline]
    pub fn links(&self, node: NodeId) -> Option<&TreeLinks> {
        let links = self.nodes.get(node.index())?;
        (links.generation == node.generation()).then_some(links)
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
        let links = self.links(node)?;
        if links.kind != NodeKind::Element || links.payload_idx == NO_PAYLOAD {
            return None;
        }
        self.elements.get(links.payload_idx)
    }

    /// Mutably borrow an element's data by `NodeId`.
    #[inline]
    pub fn element_mut(&mut self, node: NodeId) -> Option<&mut ElementData> {
        let idx = self.element_payload_idx(node)?;
        self.elements.get_mut(idx)
    }

    fn element_payload_idx(&self, node: NodeId) -> Option<u32> {
        let links = self.links(node)?;
        if links.kind != NodeKind::Element || links.payload_idx == NO_PAYLOAD {
            return None;
        }
        Some(links.payload_idx)
    }

    /// Mark whether `shadow` is a clonable shadow root.
    pub(crate) fn set_shadow_root_clonable(&mut self, shadow: NodeId, clonable: bool) {
        let rare = self.rare_doc_mut();
        if clonable {
            rare.clonable_shadow_roots.insert(shadow);
        } else {
            rare.clonable_shadow_roots.remove(&shadow);
        }
    }

    /// Whether `shadow` is a clonable shadow root.
    pub(crate) fn shadow_root_is_clonable(&self, shadow: NodeId) -> bool {
        self.rare_doc
            .as_ref()
            .is_some_and(|rare| rare.clonable_shadow_roots.contains(&shadow))
    }

    /// Borrow a shadow root's data by `NodeId`.
    #[inline]
    pub fn shadow_root_data(&self, node: NodeId) -> Option<&ShadowRootData> {
        let links = self.links(node)?;
        if links.kind != NodeKind::ShadowRoot || links.payload_idx == NO_PAYLOAD {
            return None;
        }
        self.shadows.get(links.payload_idx)
    }

    fn shadow_payload_idx(&self, node: NodeId) -> Option<u32> {
        let links = self.links(node)?;
        if links.kind != NodeKind::ShadowRoot || links.payload_idx == NO_PAYLOAD {
            return None;
        }
        Some(links.payload_idx)
    }

    /// Whether the document currently has any live shadow roots.
    #[inline]
    pub fn has_shadow_roots(&self) -> bool {
        self.shadows.live_count() > 0
    }

    pub(crate) fn has_selectedcontent_elements(&self) -> bool {
        self.rare_doc
            .as_ref()
            .is_some_and(|rare| rare.selectedcontent_elements > 0)
    }

    fn recompute_selector_features(&mut self) {
        let mut has_has = self
            .author_stylesheets
            .iter()
            .any(|entry| entry.has_has_selector);
        let mut has_sibling = self
            .author_stylesheets
            .iter()
            .any(|entry| entry.has_sibling_selector);
        if let Some(rare) = self.rare_doc.as_mut() {
            for &(_, _, sheet_has, sheet_sibling) in &rare.shadow_sheet_features {
                has_has |= sheet_has;
                has_sibling |= sheet_sibling;
            }
            rare.has_has_selector = has_has;
            rare.has_sibling_selector = has_sibling;
        } else if has_has || has_sibling {
            let rare = self.rare_doc_mut();
            rare.has_has_selector = has_has;
            rare.has_sibling_selector = has_sibling;
        }
    }

    #[inline]
    fn has_has_selector(&self) -> bool {
        self.rare_doc
            .as_ref()
            .is_some_and(|rare| rare.has_has_selector)
    }

    #[inline]
    fn has_sibling_selector(&self) -> bool {
        self.rare_doc
            .as_ref()
            .is_some_and(|rare| rare.has_sibling_selector)
    }

    /// Borrow the text slice of a Text or Comment node.
    #[inline]
    pub fn text(&self, node: NodeId) -> Option<&str> {
        let links = self.links(node)?;
        if !matches!(links.kind, NodeKind::Text | NodeKind::Comment)
            || links.payload_idx == NO_PAYLOAD
        {
            return None;
        }
        let span = *self.text_spans.get(links.payload_idx)?;
        Some(self.text_buf.get(span))
    }

    fn text_payload_idx(&self, node: NodeId, allow_comment: bool) -> Option<u32> {
        let links = self.links(node)?;
        let kind_ok = if allow_comment {
            matches!(links.kind, NodeKind::Text | NodeKind::Comment)
        } else {
            links.kind == NodeKind::Text
        };
        (kind_ok && links.payload_idx != NO_PAYLOAD).then_some(links.payload_idx)
    }

    /// Replace the text of a Text or Comment node.
    pub fn set_text(&mut self, node: NodeId, text: &str) -> bool {
        let Some(idx) = self.text_payload_idx(node, true) else {
            return false;
        };
        let Some(old_span) = self.text_spans.get(idx).copied() else {
            return false;
        };
        let parent = self.links(node).and_then(|links| links.parent);
        let old_empty = self.text_buf.get(old_span).trim().is_empty();
        let new_empty = text.trim().is_empty();
        let Some(span) = self.text_spans.get_mut(idx) else {
            return false;
        };
        *span = self.text_buf.replace(*span, text);
        self.mark_node_dirty(node, true, true);
        self.damage
            .insert(Damage::STYLE | Damage::COUNTERS | Damage::LAYOUT | Damage::PAINT);
        if let Some(parent) = parent {
            if old_empty != new_empty {
                self.damage.insert(Damage::CONSTRUCT_BOX);
            }
            self.refresh_element_state(parent);
            self.mark_style_change_at(parent);
            if is_style_element(self, parent) {
                self.update_style_element(parent);
            }
        }
        true
    }

    /// Append text to an existing text node in place when it sits at the chunk tail.
    pub fn append_text_in_place(&mut self, node: NodeId, extra: &str) -> bool {
        let Some(idx) = self.text_payload_idx(node, false) else {
            return false;
        };
        let Some(old_span) = self.text_spans.get(idx).copied() else {
            return false;
        };
        let parent = self.links(node).and_then(|links| links.parent);
        let old_empty = self.text_buf.get(old_span).trim().is_empty();
        let new_span = self.text_buf.append_in_place(old_span, extra);
        let new_empty = self.text_buf.get(new_span).trim().is_empty();
        if let Some(span) = self.text_spans.get_mut(idx) {
            *span = new_span;
        }
        self.mark_node_dirty(node, true, true);
        self.damage
            .insert(Damage::STYLE | Damage::COUNTERS | Damage::LAYOUT | Damage::PAINT);
        if let Some(parent) = parent {
            if old_empty != new_empty {
                self.damage.insert(Damage::CONSTRUCT_BOX);
            }
            self.refresh_element_state(parent);
            self.mark_style_change_at(parent);
            if is_style_element(self, parent) {
                self.update_style_element(parent);
            }
        }
        true
    }

    pub(crate) fn append_fresh_text_in_place(&mut self, node: NodeId, extra: &str) -> bool {
        let Some(idx) = self.text_payload_idx(node, false) else {
            return false;
        };
        let Some(span) = self.text_spans.get(idx).copied() else {
            return false;
        };
        let new_span = self.text_buf.append_in_place(span, extra);
        if let Some(slot) = self.text_spans.get_mut(idx) {
            *slot = new_span;
        }
        if let Some(parent) = self.links(node).and_then(|links| links.parent) {
            self.mark_control_dirty_for_parent(parent);
        }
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
        self.set_attr_inner(node, local, ns, prefix, None, value)
    }

    pub(crate) fn set_attr_with_custom_ns(
        &mut self,
        node: NodeId,
        local: LocalName,
        ns: NamespaceId,
        prefix: Option<Prefix>,
        custom_ns: Option<&Namespace>,
        value: &str,
    ) -> bool {
        self.set_attr_inner(node, local, ns, prefix, custom_ns, value)
    }

    fn set_attr_inner(
        &mut self,
        node: NodeId,
        local: LocalName,
        ns: NamespaceId,
        prefix: Option<Prefix>,
        custom_ns: Option<&Namespace>,
        value: &str,
    ) -> bool {
        let Some(idx) = self.element_payload_idx(node) else {
            return false;
        };
        let is_contenteditable = ns == NamespaceId::None && local == local_name!("contenteditable");
        let is_html = self.is_html_element(node);
        let was_contenteditable = is_contenteditable
            && is_html
            && self
                .element(node)
                .is_some_and(|el| el.has_attr(&self.attr_pool, &local));
        let is_disabled_container = ns == NamespaceId::None
            && local == local_name!("disabled")
            && (self.is_html_tag(node, "fieldset") || self.is_html_tag(node, "optgroup"));
        let was_disabled_container = is_disabled_container
            && self
                .element(node)
                .is_some_and(|el| el.has_attr(&self.attr_pool, &local));
        let is_base_href = ns == NamespaceId::None
            && local == local_name!("href")
            && self.is_html_tag(node, "base");
        let is_option_selected = ns == NamespaceId::None
            && local == local_name!("selected")
            && self.is_html_tag(node, "option");
        let had_selected = is_option_selected
            && self
                .element(node)
                .is_some_and(|el| el.has_attr(&self.attr_pool, &local));
        let affects_slots = is_slot_attr(&local, ns);
        let updates_style_sheet = ns == NamespaceId::None
            && (local == local_name!("media") || local == local_name!("type"));
        {
            let Some(el) = self.elements.get_mut(idx) else {
                return false;
            };
            if ns == NamespaceId::None && local == markup5ever::local_name!("style") {
                el.set_inline_style(None);
                self.inline_styles_dirty = true;
            }
            el.set_attr_with_spec(
                &mut self.attr_pool,
                &mut self.strings,
                AttrSpec {
                    local: local.clone(),
                    ns,
                    prefix,
                    custom_ns,
                },
                value,
            );
        }
        if is_contenteditable && is_html && !was_contenteditable {
            let rare = self.rare_doc_mut();
            rare.contenteditable_attr_count = rare.contenteditable_attr_count.saturating_add(1);
        }
        if is_disabled_container && !was_disabled_container {
            let rare = self.rare_doc_mut();
            rare.disabled_container_attr_count =
                rare.disabled_container_attr_count.saturating_add(1);
        }
        self.refresh_element_state(node);
        self.mark_node_dirty(node, true, true);
        self.mark_style_change_at(node);
        if is_option_selected {
            if !had_selected {
                self.select_on_option_selected_added(node);
            }
        } else {
            self.handle_attr_descendant_state_refresh(node, &local, ns);
        }
        if affects_slots {
            self.mark_shadow_roots_dirty_for(node);
        }
        if is_base_href {
            self.maybe_refresh_base_after_href_change(node);
        }
        self.damage.insert(
            Damage::STYLE
                | Damage::CONSTRUCT_BOX
                | Damage::LAYOUT
                | Damage::PAINT
                | if affects_slots {
                    Damage::SLOTS
                } else {
                    Damage::NONE
                },
        );
        if updates_style_sheet && is_style_element(self, node) {
            self.update_style_element(node);
        }
        true
    }

    /// Remove an attribute from an element and sync derived element state.
    pub fn remove_attr(&mut self, node: NodeId, local: &LocalName, ns: NamespaceId) -> bool {
        let Some(idx) = self.element_payload_idx(node) else {
            return false;
        };
        let is_style = ns == NamespaceId::None && local == &markup5ever::local_name!("style");
        let is_contenteditable =
            ns == NamespaceId::None && local == &local_name!("contenteditable");
        let is_html = self.is_html_element(node);
        let is_disabled_container = ns == NamespaceId::None
            && local == &local_name!("disabled")
            && (self.is_html_tag(node, "fieldset") || self.is_html_tag(node, "optgroup"));
        let is_base_href = ns == NamespaceId::None
            && local == &local_name!("href")
            && self.is_html_tag(node, "base");
        let is_option_selected = ns == NamespaceId::None
            && local == &local_name!("selected")
            && self.is_html_tag(node, "option");
        let affects_slots = is_slot_attr(local, ns);
        let removed = {
            let Some(el) = self.elements.get_mut(idx) else {
                return false;
            };
            if is_style {
                el.set_inline_style(None);
            }
            el.remove_attr(&mut self.attr_pool, local, ns)
        };
        if !removed {
            return false;
        }
        if is_style {
            self.inline_styles_dirty = true;
        }
        if is_contenteditable && is_html {
            let rare = self.rare_doc_mut();
            rare.contenteditable_attr_count = rare.contenteditable_attr_count.saturating_sub(1);
        }
        if is_disabled_container {
            let rare = self.rare_doc_mut();
            rare.disabled_container_attr_count =
                rare.disabled_container_attr_count.saturating_sub(1);
        }
        self.refresh_element_state(node);
        self.mark_node_dirty(node, true, true);
        self.mark_style_change_at(node);
        if is_option_selected {
            self.select_on_option_selected_removed(node);
        } else {
            self.handle_attr_descendant_state_refresh(node, local, ns);
        }
        if affects_slots {
            self.mark_shadow_roots_dirty_for(node);
        }
        if is_base_href {
            self.maybe_refresh_base_after_href_change(node);
        }
        self.damage.insert(Damage::ALL);
        if ns == NamespaceId::None
            && (local == &local_name!("media") || local == &local_name!("type"))
            && is_style_element(self, node)
        {
            self.update_style_element(node);
        }
        true
    }

    /// Set or clear dynamic element state bits used by pseudo-class matching.
    pub fn set_element_state(&mut self, node: NodeId, state: ElementState, enabled: bool) -> bool {
        if self.element(node).is_none() {
            return false;
        }
        let remove_entry = {
            let rare = self.rare_doc_mut();
            let entry = rare
                .dynamic_state
                .entry(node)
                .or_insert_with(ElementState::empty);
            if enabled {
                entry.insert(state);
            } else {
                entry.remove(state);
            }
            entry.is_empty()
        };
        if remove_entry {
            if let Some(rare) = self.rare_doc.as_mut() {
                rare.dynamic_state.remove(&node);
            }
        }
        let Some(el) = self.element_mut(node) else {
            return false;
        };
        if enabled {
            el.state.insert(state);
        } else {
            el.state.remove(state);
        }
        self.mark_node_dirty(node, true, true);
        self.mark_style_change_at(node);
        self.damage
            .insert(Damage::STYLE | Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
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
    ) -> u32 {
        let Some(idx) = self.element_payload_idx(node) else {
            return 0;
        };
        let is_style = ns == NamespaceId::None && local == markup5ever::local_name!("style");
        let is_contenteditable = ns == NamespaceId::None && local == local_name!("contenteditable");
        let is_html = self.is_html_element(node);
        let is_disabled_container = ns == NamespaceId::None
            && local == local_name!("disabled")
            && (self.is_html_tag(node, "fieldset") || self.is_html_tag(node, "optgroup"));
        let is_base_href = ns == NamespaceId::None
            && local == local_name!("href")
            && self.is_html_tag(node, "base");
        let affects_slots = is_slot_attr(&local, ns);
        let slot = {
            let Some(el) = self.elements.get_mut(idx) else {
                return 0;
            };
            el.push_fresh_attr(
                &mut self.attr_pool,
                &mut self.strings,
                local.clone(),
                ns,
                prefix,
                value,
            )
        };
        if is_contenteditable && is_html {
            let rare = self.rare_doc_mut();
            rare.contenteditable_attr_count = rare.contenteditable_attr_count.saturating_add(1);
        }
        if is_disabled_container {
            let rare = self.rare_doc_mut();
            rare.disabled_container_attr_count =
                rare.disabled_container_attr_count.saturating_add(1);
        }
        if is_style {
            self.inline_styles_dirty = true;
        }
        if is_contenteditable && is_html {
            self.handle_contenteditable_attr_change(node);
        }
        let detached = self.links(node).is_some_and(|links| links.parent.is_none());
        if !detached {
            self.refresh_element_state(node);
            self.handle_attr_descendant_state_refresh(node, &local, ns);
            if is_base_href {
                self.maybe_refresh_base_after_href_change(node);
            }
        }
        if affects_slots {
            self.mark_shadow_roots_dirty_for(node);
        }
        slot
    }

    fn is_html_element(&self, node: NodeId) -> bool {
        self.element(node).is_some_and(|el| el.ns.is_html())
    }

    pub(crate) fn is_html_tag(&self, node: NodeId, tag: &str) -> bool {
        self.element(node)
            .is_some_and(|el| el.ns.is_html() && &*el.local_name == tag)
    }

    fn handle_attr_descendant_state_refresh(
        &mut self,
        node: NodeId,
        local: &LocalName,
        ns: NamespaceId,
    ) {
        if ns != NamespaceId::None {
            return;
        }
        let Some(el) = self.element(node) else {
            return;
        };
        if !el.ns.is_html() {
            return;
        }
        let name: &str = &el.local_name;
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

    fn own_contenteditable_state(&self, node: NodeId) -> Option<bool> {
        let el = self.element(node)?;
        if !el.ns.is_html() {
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

    fn push_contenteditable_children(&self, node: NodeId, stack: &mut Vec<NodeId>) {
        let mut child = self.links(node).and_then(|links| links.first_child);
        while let Some(id) = child {
            child = self.links(id).and_then(|links| links.next_sibling);
            stack.push(id);
        }
    }

    fn propagate_contenteditable(&mut self, node: NodeId, parent_effective: bool) {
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
        self.push_contenteditable_children(node, &mut stack);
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
            self.push_contenteditable_children(id, &mut stack);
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

    fn handle_contenteditable_attr_change(&mut self, node: NodeId) {
        let parent_effective = self
            .links(node)
            .and_then(|links| links.parent)
            .is_some_and(|parent| self.effective_parent_contenteditable(parent));
        self.propagate_contenteditable(node, parent_effective);
    }

    fn is_disabled_form_container(&self, node: NodeId) -> bool {
        (self.is_html_tag(node, "fieldset") || self.is_html_tag(node, "optgroup"))
            && self.attr(node, &local_name!("disabled")).is_some()
    }

    fn node_in_disabled_form_context(&self, node: NodeId) -> bool {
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

    fn refresh_inserted_inherited_states(&mut self, parent: NodeId, child: NodeId) {
        if self.element(child).is_some() {
            let parent_effective = self.effective_parent_contenteditable(parent);
            let child_editable = self
                .element(child)
                .is_some_and(|el| el.flags & EL_CONTENTEDITABLE != 0);
            let no_attrs = self
                .rare_doc
                .as_ref()
                .is_none_or(|rare| rare.contenteditable_attr_count == 0);
            if !(no_attrs && !parent_effective && !child_editable) {
                self.propagate_contenteditable(child, parent_effective);
            }
        }
        let disabled_context =
            self.is_disabled_form_container(child) || self.node_in_disabled_form_context(parent);
        if disabled_context {
            self.refresh_descendant_states(child, false);
        }
    }

    fn refresh_descendant_states(&mut self, root: NodeId, include_non_controls: bool) {
        let mut stack = Vec::new();
        let mut child = self.links(root).and_then(|links| links.first_child);
        while let Some(id) = child {
            child = self.links(id).and_then(|links| links.next_sibling);
            stack.push(id);
        }
        while let Some(id) = stack.pop() {
            let is_element = self.element(id).is_some();
            if is_element {
                let should_refresh =
                    include_non_controls || self.element(id).is_some_and(is_form_control_element);
                if should_refresh {
                    self.refresh_element_state(id);
                }
                let mut child = self.links(id).and_then(|links| links.first_child);
                while let Some(child_id) = child {
                    child = self.links(child_id).and_then(|links| links.next_sibling);
                    stack.push(child_id);
                }
            }
        }
    }

    fn is_node_connected(&self, node: NodeId) -> bool {
        let mut current = Some(node);
        while let Some(id) = current {
            if id == self.root {
                return true;
            }
            current = self.next_ancestor_for_dirty(id);
        }
        false
    }

    fn subtree_style_count(&self, root: NodeId) -> u32 {
        let live = self.rare_doc.as_ref().map_or(0, |rare| rare.style_elements);
        if live == 0 {
            return 0;
        }
        let mut count = 0;
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            if let Some(el) = self.element(id) {
                if el.ns.is_html() && &*el.local_name == "style" {
                    count += 1;
                }
                if let Some(shadow) = el.shadow_root() {
                    let mut shadow_child = self.links(shadow).and_then(|links| links.first_child);
                    while let Some(child_id) = shadow_child {
                        shadow_child = self.links(child_id).and_then(|links| links.next_sibling);
                        stack.push(child_id);
                    }
                }
            }
            let mut child = self.links(id).and_then(|links| links.first_child);
            while let Some(child_id) = child {
                child = self.links(child_id).and_then(|links| links.next_sibling);
                stack.push(child_id);
            }
        }
        count
    }

    fn adjust_connected_styles_on_insert(
        &mut self,
        old_parent: Option<NodeId>,
        new_parent: NodeId,
        child: NodeId,
    ) {
        let live = self.rare_doc.as_ref().map_or(0, |rare| rare.style_elements);
        if live == 0 {
            return;
        }
        let count = self.subtree_style_count(child);
        if count == 0 {
            return;
        }
        let was_connected = old_parent.is_some_and(|parent| self.is_node_connected(parent));
        let now_connected = self.is_node_connected(new_parent);
        if was_connected == now_connected {
            return;
        }
        let rare = self.rare_doc_mut();
        if now_connected {
            rare.connected_style_elements = rare.connected_style_elements.saturating_add(count);
        } else {
            rare.connected_style_elements = rare.connected_style_elements.saturating_sub(count);
        }
    }

    fn subtract_connected_styles(&mut self, node: NodeId) {
        let live = self.rare_doc.as_ref().map_or(0, |rare| rare.style_elements);
        if live == 0 || !self.is_node_connected(node) {
            return;
        }
        let count = self.subtree_style_count(node);
        if count == 0 {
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

    fn mark_control_dirty_for_parent(&mut self, parent: NodeId) {
        let owner = if self.is_html_tag(parent, "select") || self.is_html_tag(parent, "textarea") {
            Some(parent)
        } else if self.is_html_tag(parent, "optgroup") {
            self.links(parent)
                .and_then(|links| links.parent)
                .filter(|id| self.is_html_tag(*id, "select"))
        } else {
            None
        };
        if let Some(owner) = owner {
            self.rare_doc_mut().dirty_controls.insert(owner);
        }
    }

    pub(crate) fn finish_control_parse(&mut self, node: NodeId) {
        let is_control = self.is_html_tag(node, "select") || self.is_html_tag(node, "textarea");
        if !is_control {
            return;
        }
        if let Some(rare) = self.rare_doc.as_mut() {
            rare.dirty_controls.remove(&node);
        }
        self.refresh_control_owner(node);
    }

    pub(crate) fn flush_dirty_controls(&mut self) {
        let dirty: Vec<NodeId> = match self.rare_doc.as_mut() {
            Some(rare) if !rare.dirty_controls.is_empty() => rare.dirty_controls.drain().collect(),
            _ => return,
        };
        for id in dirty {
            if self.links(id).is_some() {
                self.refresh_control_owner(id);
            }
        }
    }

    fn refresh_control_owner(&mut self, node: NodeId) {
        if self.is_html_tag(node, "select") {
            self.refresh_select_and_options(node);
        } else if self.is_html_tag(node, "textarea") {
            self.refresh_element_state(node);
        } else if self.is_html_tag(node, "optgroup") {
            if let Some(select) = select_ancestor(self, node) {
                self.refresh_select_and_options(select);
            } else {
                self.refresh_descendant_states(node, true);
            }
        }
    }

    pub(crate) fn collect_select_options(&self, select: NodeId) -> Vec<(NodeId, bool, bool, bool)> {
        let mut options = Vec::new();
        let mut stack = Vec::new();
        let mut child = self.last_child(select);
        while let Some(child_id) = child {
            stack.push(child_id);
            child = self.prev_sibling(child_id);
        }
        while let Some(id) = stack.pop() {
            let Some(el) = self.element(id) else {
                continue;
            };
            let is_html = el.ns.is_html();
            if is_html && &*el.local_name == "option" {
                let disabled = self.attr(id, &local_name!("disabled")).is_some()
                    || control_disabled_by_ancestor(self, id);
                let explicit = self.attr(id, &local_name!("selected")).is_some();
                let checked = el.state.contains(ElementState::CHECKED);
                options.push((id, disabled, explicit, checked));
                continue;
            }
            if is_html && &*el.local_name == "selectedcontent" {
                continue;
            }
            if is_html && &*el.local_name == "select" && id != select {
                continue;
            }
            let mut nested = self.last_child(id);
            while let Some(child_id) = nested {
                stack.push(child_id);
                nested = self.prev_sibling(child_id);
            }
        }
        options
    }

    fn refresh_select_and_options(&mut self, select: NodeId) {
        let options = self.collect_select_options(select);
        let multiple = self.attr(select, &local_name!("multiple")).is_some();
        let current_selected = self.select_selected_option(select);
        let current_exists = current_selected
            .is_some_and(|selected| options.iter().any(|&(id, _, _, _)| id == selected));
        let mut first_enabled = None;
        let mut checked_enabled = None;
        let mut last_explicit = None;
        let mut any_explicit = false;
        for &(id, disabled, explicit, checked) in &options {
            if explicit {
                any_explicit = true;
                last_explicit = Some(id);
            }
            if disabled {
                continue;
            }
            first_enabled.get_or_insert(id);
            if checked && checked_enabled.is_none() {
                checked_enabled = Some(id);
            }
        }
        let (selected, has_selection) = if multiple {
            (None, any_explicit)
        } else if current_exists {
            (current_selected, true)
        } else if last_explicit.is_some() {
            (last_explicit, true)
        } else if let Some(id) = checked_enabled {
            (Some(id), true)
        } else {
            (first_enabled, first_enabled.is_some())
        };
        self.set_select_selection(select, selected, has_selection);
        for &(id, _, _, _) in &options {
            self.refresh_state_and_mark(id);
        }
    }

    fn select_selected_option(&self, select: NodeId) -> Option<NodeId> {
        self.element(select)
            .and_then(|el| el.rare.as_deref())
            .and_then(|rare| rare.selected_option)
    }

    fn select_owner_ancestor(&self, node: NodeId) -> Option<NodeId> {
        let mut current = Some(node);
        while let Some(id) = current {
            if self.is_html_tag(id, "select") {
                return Some(id);
            }
            current = self.next_ancestor_for_dirty(id);
        }
        None
    }

    fn has_selectedcontent_ancestor(&self, node: NodeId) -> bool {
        let mut current = Some(node);
        while let Some(id) = current {
            if self.is_html_tag(id, "selectedcontent") {
                return true;
            }
            if self.is_html_tag(id, "select") {
                return false;
            }
            current = self.next_ancestor_for_dirty(id);
        }
        false
    }

    fn is_selectedcontent_insertion(&self, child: NodeId) -> bool {
        if self.is_html_tag(child, "selectedcontent") {
            return true;
        }
        self.links(child)
            .is_some_and(|links| links.first_child.is_some())
            && crate::parse::subtree_contains_selectedcontent(self, child)
    }

    fn maybe_sync_inserted_selectedcontent(&mut self, parent: NodeId, child: NodeId) {
        if !self.has_selectedcontent_elements() || !self.is_selectedcontent_insertion(child) {
            return;
        }
        if self.has_selectedcontent_ancestor(parent) {
            return;
        }
        let Some(select) = self.select_owner_ancestor(parent) else {
            return;
        };
        self.refresh_select_and_options(select);
        let selected = self.select_selected_option(select);
        crate::parse::sync_selectedcontent(self, select, selected);
    }

    fn set_select_selection(
        &mut self,
        select: NodeId,
        selected: Option<NodeId>,
        has_selection: bool,
    ) {
        let old = self.select_selected_option(select);
        if let Some(el) = self.element_mut(select) {
            let rare = el.ensure_rare();
            rare.selected_option = selected;
            rare.select_has_selection = has_selection;
        }
        let multiple = self.attr(select, &local_name!("multiple")).is_some();
        if old != selected || (multiple && self.has_selectedcontent_elements()) {
            if let Some(old) = old.filter(|&id| Some(id) != selected) {
                if self.element(old).is_some() {
                    self.refresh_state_and_mark(old);
                }
            }
            if let Some(new) = selected.filter(|&id| Some(id) != old) {
                if self.element(new).is_some() {
                    self.refresh_state_and_mark(new);
                }
            }
            crate::parse::sync_selectedcontent(self, select, selected);
        }
        self.refresh_state_and_mark(select);
    }

    fn select_on_option_selected_added(&mut self, option: NodeId) {
        let Some(select) = select_ancestor(self, option) else {
            self.refresh_state_and_mark(option);
            return;
        };
        let multiple = self.attr(select, &local_name!("multiple")).is_some();
        if multiple {
            if let Some(el) = self.element_mut(select) {
                el.ensure_rare().select_has_selection = true;
            }
            self.refresh_state_and_mark(option);
            self.refresh_state_and_mark(select);
            return;
        }
        self.set_select_selection(select, Some(option), true);
        self.refresh_state_and_mark(option);
        self.refresh_state_and_mark(select);
    }

    fn select_on_option_selected_removed(&mut self, option: NodeId) {
        let Some(select) = select_ancestor(self, option) else {
            self.refresh_state_and_mark(option);
            return;
        };
        let multiple = self.attr(select, &local_name!("multiple")).is_some();
        if multiple {
            self.refresh_select_and_options(select);
            self.refresh_state_and_mark(option);
            return;
        }
        let current = self.select_selected_option(select);
        if current == Some(option) {
            let fallback = self
                .collect_select_options(select)
                .into_iter()
                .find_map(|(id, disabled, _, _)| (!disabled).then_some(id));
            self.set_select_selection(select, fallback, fallback.is_some());
        }
        self.refresh_state_and_mark(option);
        self.refresh_state_and_mark(select);
    }

    fn update_select_for_inserted_option(&mut self, select: NodeId, option: NodeId) {
        let multiple = self.attr(select, &local_name!("multiple")).is_some();
        let explicit = self.attr(option, &local_name!("selected")).is_some();
        if multiple {
            if explicit {
                let already_selected = self.element(select).is_some_and(|el| {
                    el.rare
                        .as_deref()
                        .is_some_and(|rare| rare.select_has_selection)
                });
                if !already_selected {
                    if let Some(el) = self.element_mut(select) {
                        el.ensure_rare().select_has_selection = true;
                    }
                    self.refresh_state_and_mark(select);
                }
            }
            return;
        }
        let old = self.select_selected_option(select);
        let new_selected = if explicit {
            Some(option)
        } else if old.is_none() {
            let disabled = self.attr(option, &local_name!("disabled")).is_some()
                || control_disabled_by_ancestor(self, option);
            if disabled {
                old
            } else {
                Some(option)
            }
        } else {
            old
        };
        if new_selected != old {
            self.set_select_selection(select, new_selected, new_selected.is_some());
        }
    }

    fn subtree_contains_option(&self, root: NodeId) -> bool {
        if self.is_html_tag(root, "option") {
            return true;
        }
        if self.element(root).is_none() {
            return false;
        }
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            let mut child = self.links(id).and_then(|links| links.first_child);
            while let Some(child_id) = child {
                child = self.links(child_id).and_then(|links| links.next_sibling);
                if self.is_html_tag(child_id, "option") {
                    return true;
                }
                if self.is_html_tag(child_id, "selectedcontent")
                    || self.is_html_tag(child_id, "select")
                {
                    continue;
                }
                if self.element(child_id).is_some() {
                    stack.push(child_id);
                }
            }
        }
        false
    }

    fn refresh_select_after_child_insert(&mut self, select: NodeId, child: NodeId) {
        if self.has_selectedcontent_elements() && self.is_selectedcontent_insertion(child) {
            self.refresh_select_and_options(select);
            let selected = self.select_selected_option(select);
            crate::parse::sync_selectedcontent(self, select, selected);
        }
        if self.is_html_tag(child, "option") {
            self.update_select_for_inserted_option(select, child);
        } else if self.subtree_contains_option(child) {
            self.refresh_select_and_options(select);
        } else {
            self.refresh_state_and_mark(select);
        }
    }

    fn refresh_select_after_child_remove(&mut self, select: NodeId, child: NodeId) {
        let multiple = self.attr(select, &local_name!("multiple")).is_some();
        if self.is_html_tag(child, "option") {
            let explicit = self.attr(child, &local_name!("selected")).is_some();
            let current = self.select_selected_option(select);
            if (multiple && explicit) || (!multiple && current == Some(child)) {
                self.refresh_select_and_options(select);
            }
            self.refresh_state_and_mark(child);
            self.refresh_state_and_mark(select);
        } else if self.subtree_contains_option(child) {
            self.refresh_select_and_options(select);
        } else {
            self.refresh_state_and_mark(select);
        }
    }

    fn update_control_after_child_insert(&mut self, parent: NodeId, child: NodeId) {
        if self.is_html_tag(parent, "select") {
            self.refresh_select_after_child_insert(parent, child);
        } else if self.is_html_tag(parent, "optgroup") {
            if let Some(select) = select_ancestor(self, parent) {
                self.refresh_select_after_child_insert(select, child);
            } else {
                self.refresh_descendant_states(parent, true);
                self.maybe_sync_inserted_selectedcontent(parent, child);
            }
        } else if self.is_html_tag(parent, "textarea") {
            self.refresh_state_and_mark(parent);
        } else {
            self.maybe_sync_inserted_selectedcontent(parent, child);
        }
    }

    fn update_control_after_child_remove(&mut self, parent: NodeId, child: NodeId) {
        if self.is_html_tag(parent, "select") {
            self.refresh_select_after_child_remove(parent, child);
        } else if self.is_html_tag(parent, "optgroup") {
            if let Some(select) = select_ancestor(self, parent) {
                self.refresh_select_after_child_remove(select, child);
            } else {
                self.refresh_descendant_states(parent, true);
            }
        } else if self.is_html_tag(parent, "textarea") {
            self.refresh_state_and_mark(parent);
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

    fn parse_media_list(&self, media: Option<&str>) -> ServoArc<Locked<MediaList>> {
        let list = match media {
            Some(css) if !css.trim().is_empty() => {
                let mut parser = CssParser::new(css);
                let mut context = ParserContext::new(
                    Origin::Author,
                    &self.url_extra_data,
                    None,
                    ParsingMode::DEFAULT,
                    self.quirks_mode,
                    Cow::Owned(Namespaces::default()),
                    None,
                    None,
                    AttrTaint::default(),
                );
                MediaList::parse(&mut context, &mut parser)
            }
            _ => MediaList::empty(),
        };
        ServoArc::new(self.shared_lock.wrap(list))
    }

    fn build_stylesheet(&self, css: &str, media: Option<&str>) -> ServoArc<Stylesheet> {
        let sheet = Stylesheet::from_str(
            css,
            self.url_extra_data.clone(),
            Origin::Author,
            self.parse_media_list(media),
            self.shared_lock.clone(),
            None,
            None,
            self.quirks_mode,
            AllowImportRules::No,
        );
        ServoArc::new(sheet)
    }

    /// Parse and append an author CSS stylesheet into Stylo.
    pub fn add_author_stylesheet(&mut self, css: &str) {
        let (has_has, has_sibling) = stylesheet_selector_features(css);
        let arc = self.build_stylesheet(css, None);
        let guard = self.shared_lock.read();
        self.stylist
            .append_stylesheet(DocumentStyleSheet(arc.clone()), &guard);
        drop(guard);
        self.author_stylesheets.push(AuthorSheetEntry {
            sheet: arc,
            owner: None,
            media: None,
            disabled: false,
            has_has_selector: has_has,
            has_sibling_selector: has_sibling,
        });
        self.recompute_selector_features();
        self.full_restyle_needed = true;
        self.damage
            .insert(Damage::STYLE | Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
        self.bump_style_epoch();
    }

    /// Iterate over the document's author stylesheets in cascade order.
    pub fn author_stylesheets(&self) -> impl Iterator<Item = &ServoArc<Stylesheet>> {
        self.author_stylesheets.iter().map(|entry| &entry.sheet)
    }

    /// Return the media attribute text stored for author stylesheet `index`.
    pub fn author_stylesheet_media(&self, index: usize) -> Option<&str> {
        self.author_stylesheets
            .get(index)
            .and_then(|entry| entry.media.as_deref())
    }

    /// Collect every `@font-face` rule from the document's author stylesheets.
    pub fn collect_font_face_rules(&self) -> Vec<ServoArc<Locked<FontFaceRule>>> {
        let guard = self.shared_lock.read();
        let mut rules = Vec::new();
        for entry in &self.author_stylesheets {
            if entry.disabled {
                continue;
            }
            let contents = entry.sheet.contents.read_with(&guard);
            for rule in contents.rules(&guard) {
                if let CssRule::FontFace(rule) = rule {
                    rules.push(rule.clone());
                }
            }
        }
        rules
    }

    /// Add a stylesheet scoped to `shadow_root`.
    pub fn add_shadow_stylesheet(&mut self, shadow_root: NodeId, css: &str) {
        let Some(payload) = self.shadow_payload_idx(shadow_root) else {
            return;
        };
        let (has_has, has_sibling) = stylesheet_selector_features(css);
        let sheet = DocumentStyleSheet(self.build_stylesheet(css, None));
        let guard = self.shared_lock.read();
        if let Some(data) = self.shadows.get_mut(payload) {
            data.author_stylesheets
                .append_stylesheet(sheet.clone(), &guard);
            data.sheet_owners.push((None, sheet));
            data.author_styles_dirty = true;
        }
        drop(guard);
        self.rare_doc_mut()
            .shadow_sheet_features
            .push((shadow_root, None, has_has, has_sibling));
        self.recompute_selector_features();
        self.full_restyle_needed = true;
        self.damage
            .insert(Damage::STYLE | Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
        self.bump_style_epoch();
    }

    /// Add an owner-tagged stylesheet (for a `<link>` element).
    pub fn add_linked_stylesheet(&mut self, node: NodeId, css: &str, media: Option<&str>) {
        self.remove_stylesheet_for_node(node);
        let (has_has, has_sibling) = stylesheet_selector_features(css);
        let arc = self.build_stylesheet(css, media);
        let len = self.author_stylesheets.len();
        let insert_at =
            self.sheet_insert_index(node, len, |index| self.author_stylesheets[index].owner);
        let before = self
            .author_stylesheets
            .get(insert_at)
            .map(|entry| DocumentStyleSheet(entry.sheet.clone()));
        self.author_stylesheets.insert(
            insert_at,
            AuthorSheetEntry {
                sheet: arc.clone(),
                owner: Some(node),
                media: media.map(str::to_owned),
                disabled: false,
                has_has_selector: has_has,
                has_sibling_selector: has_sibling,
            },
        );
        self.recompute_selector_features();
        let guard = self.shared_lock.read();
        match before {
            Some(before) => {
                self.stylist
                    .insert_stylesheet_before(DocumentStyleSheet(arc), before, &guard)
            }
            None => self
                .stylist
                .append_stylesheet(DocumentStyleSheet(arc), &guard),
        }
        drop(guard);
        self.set_element_has_stylesheet(node, true);
        self.full_restyle_needed = true;
        self.damage
            .insert(Damage::STYLE | Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
        self.bump_style_epoch();
    }

    /// Remove every stylesheet owned by `node` from the document or its shadow root.
    pub fn remove_stylesheet_for_node(&mut self, node: NodeId) -> bool {
        let has_sheet = self
            .element(node)
            .is_some_and(|el| el.flags & EL_HAS_STYLESHEET != 0);
        if !has_sheet {
            return false;
        }
        let mut removed = false;
        let guard = self.shared_lock.read();
        let mut index = 0;
        while index < self.author_stylesheets.len() {
            if self.author_stylesheets[index].owner == Some(node) {
                let entry = self.author_stylesheets.remove(index);
                self.stylist
                    .remove_stylesheet(DocumentStyleSheet(entry.sheet), &guard);
                removed = true;
            } else {
                index += 1;
            }
        }
        drop(guard);
        for shadow_index in 0..self.shadows.len() as u32 {
            let Some(data) = self.shadows.get_mut(shadow_index) else {
                continue;
            };
            let guard = self.shared_lock.read();
            let custom_media = style::stylesheets::CustomMediaMap::default();
            let mut pos = 0;
            while pos < data.sheet_owners.len() {
                if data.sheet_owners[pos].0 == Some(node) {
                    let (_, sheet) = data.sheet_owners.remove(pos);
                    data.author_stylesheets
                        .remove_stylesheet(None, &custom_media, sheet, &guard);
                    data.author_styles_dirty = true;
                    removed = true;
                } else {
                    pos += 1;
                }
            }
        }
        if removed {
            if let Some(rare) = self.rare_doc.as_mut() {
                rare.shadow_sheet_features
                    .retain(|&(_, owner, _, _)| owner != Some(node));
            }
            self.recompute_selector_features();
            self.set_element_has_stylesheet(node, false);
            self.full_restyle_needed = true;
            self.damage
                .insert(Damage::STYLE | Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
            self.bump_style_epoch();
        }
        removed
    }

    fn remove_shadow_sheet_for_node(&mut self, shadow: NodeId, node: NodeId) -> bool {
        let Some(payload) = self.shadow_payload_idx(shadow) else {
            return false;
        };
        let guard = self.shared_lock.read();
        let custom_media = style::stylesheets::CustomMediaMap::default();
        let Some(data) = self.shadows.get_mut(payload) else {
            return false;
        };
        let mut removed = false;
        let mut pos = 0;
        while pos < data.sheet_owners.len() {
            if data.sheet_owners[pos].0 == Some(node) {
                let (_, sheet) = data.sheet_owners.remove(pos);
                data.author_stylesheets
                    .remove_stylesheet(None, &custom_media, sheet, &guard);
                data.author_styles_dirty = true;
                removed = true;
            } else {
                pos += 1;
            }
        }
        drop(guard);
        if removed {
            if let Some(rare) = self.rare_doc.as_mut() {
                rare.shadow_sheet_features
                    .retain(|&(owner_shadow, owner, _, _)| {
                        owner_shadow != shadow || owner != Some(node)
                    });
            }
            self.recompute_selector_features();
            self.set_element_has_stylesheet(node, false);
            self.full_restyle_needed = true;
        }
        removed
    }

    fn set_element_has_stylesheet(&mut self, node: NodeId, has: bool) {
        if let Some(el) = self.element_mut(node) {
            if has {
                el.flags |= EL_HAS_STYLESHEET;
            } else {
                el.flags &= !EL_HAS_STYLESHEET;
            }
        }
    }

    fn sheet_insert_index(
        &self,
        node: NodeId,
        len: usize,
        owner_at: impl Fn(usize) -> Option<NodeId>,
    ) -> usize {
        if len == 0 {
            return 0;
        }
        if let Some(last) = owner_at(len - 1) {
            if self.node_is_after_in_tree(node, last) {
                return len;
            }
        }
        for index in 0..len {
            if let Some(other) = owner_at(index) {
                if self.node_precedes(node, other) {
                    return index;
                }
            }
        }
        len
    }

    fn node_is_after_in_tree(&self, node: NodeId, other: NodeId) -> bool {
        if node == other {
            return false;
        }
        let node_parent = self.links(node).and_then(|links| links.parent);
        let other_parent = self.links(other).and_then(|links| links.parent);
        if node_parent.is_some() && node_parent == other_parent {
            let mut current = self.prev_sibling(node);
            while let Some(id) = current {
                if id == other {
                    return true;
                }
                current = self.prev_sibling(id);
            }
            return false;
        }
        self.node_precedes(other, node)
    }

    fn collect_element_text(&self, node: NodeId) -> String {
        let mut css = String::new();
        let mut child = self.links(node).and_then(|links| links.first_child);
        while let Some(id) = child {
            if self
                .links(id)
                .is_some_and(|links| links.kind == NodeKind::Text)
            {
                css.push_str(self.text(id).unwrap_or(""));
            }
            child = self.links(id).and_then(|links| links.next_sibling);
        }
        css
    }

    fn is_connected_to_root(&self, node: NodeId) -> bool {
        let mut current = Some(node);
        while let Some(id) = current {
            if id == self.root {
                return true;
            }
            current = self.links(id).and_then(|links| links.parent);
        }
        false
    }

    fn ancestor_path(&self, node: NodeId) -> Vec<NodeId> {
        let mut path = Vec::new();
        let mut current = Some(node);
        while let Some(id) = current {
            path.push(id);
            current = self.links(id).and_then(|links| links.parent);
        }
        path.reverse();
        path
    }

    fn node_precedes(&self, first: NodeId, second: NodeId) -> bool {
        if first == second {
            return false;
        }
        let path_a = self.ancestor_path(first);
        let path_b = self.ancestor_path(second);
        let common = path_a
            .iter()
            .zip(path_b.iter())
            .take_while(|(a, b)| a == b)
            .count();
        if common == 0 {
            return false;
        }
        if common == path_a.len() || common == path_b.len() {
            return path_a.len() < path_b.len();
        }
        let parent = path_a[common - 1];
        let child_a = path_a[common];
        let child_b = path_b[common];
        let mut child = self.links(parent).and_then(|links| links.first_child);
        while let Some(id) = child {
            if id == child_a {
                return true;
            }
            if id == child_b {
                return false;
            }
            child = self.links(id).and_then(|links| links.next_sibling);
        }
        false
    }

    /// Re-parse and re-order a `<style>` element's stylesheet in tree order.
    pub fn update_style_element(&mut self, node: NodeId) {
        let Some(el) = self.element(node) else {
            return;
        };
        if !(el.ns.is_html() && &*el.local_name == "style") {
            return;
        }
        let type_ok = match self.attr(node, &local_name!("type")) {
            Some(value) if !value.trim().is_empty() => {
                value.trim().eq_ignore_ascii_case("text/css")
            }
            _ => true,
        };
        let media = self.attr(node, &local_name!("media")).map(str::to_owned);
        let css = self.collect_element_text(node);
        let containing_shadow = self.containing_shadow_root_for(node);
        if let Some(shadow) = containing_shadow {
            let removed = self.remove_shadow_sheet_for_node(shadow, node);
            let added =
                type_ok && self.insert_shadow_sheet_for_style(shadow, node, &css, media.as_deref());
            if added {
                self.set_element_has_stylesheet(node, true);
            }
            if removed || added {
                self.full_restyle_needed = true;
                self.damage
                    .insert(Damage::STYLE | Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
                self.bump_style_epoch();
            }
            return;
        }
        self.remove_stylesheet_for_node(node);
        if !type_ok || !self.is_connected_to_root(node) {
            return;
        }
        let (has_has, has_sibling) = stylesheet_selector_features(&css);
        let arc = self.build_stylesheet(&css, media.as_deref());
        let doc_sheet = DocumentStyleSheet(arc.clone());
        let len = self.author_stylesheets.len();
        let insert_at =
            self.sheet_insert_index(node, len, |index| self.author_stylesheets[index].owner);
        let before = self
            .author_stylesheets
            .get(insert_at)
            .map(|entry| DocumentStyleSheet(entry.sheet.clone()));
        self.author_stylesheets.insert(
            insert_at,
            AuthorSheetEntry {
                sheet: arc,
                owner: Some(node),
                media,
                disabled: false,
                has_has_selector: has_has,
                has_sibling_selector: has_sibling,
            },
        );
        self.recompute_selector_features();
        let guard = self.shared_lock.read();
        match before {
            Some(before) => self
                .stylist
                .insert_stylesheet_before(doc_sheet, before, &guard),
            None => self.stylist.append_stylesheet(doc_sheet, &guard),
        }
        drop(guard);
        self.set_element_has_stylesheet(node, true);
        self.full_restyle_needed = true;
        self.damage
            .insert(Damage::STYLE | Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
        self.bump_style_epoch();
    }

    fn insert_shadow_sheet_for_style(
        &mut self,
        shadow: NodeId,
        node: NodeId,
        css: &str,
        media: Option<&str>,
    ) -> bool {
        let Some(payload) = self.shadow_payload_idx(shadow) else {
            return false;
        };
        let (has_has, has_sibling) = stylesheet_selector_features(css);
        let sheet = DocumentStyleSheet(self.build_stylesheet(css, media));
        let len = self
            .shadows
            .get(payload)
            .map_or(0, |data| data.sheet_owners.len());
        let insert_at = self.sheet_insert_index(node, len, |index| {
            self.shadows
                .get(payload)
                .and_then(|data| data.sheet_owners.get(index))
                .and_then(|(owner, _)| *owner)
        });
        let before = self
            .shadows
            .get(payload)
            .and_then(|data| data.sheet_owners.get(insert_at))
            .map(|(_, sheet)| sheet.clone());
        let guard = self.shared_lock.read();
        let Some(data) = self.shadows.get_mut(payload) else {
            return false;
        };
        match before {
            Some(before) => {
                data.author_stylesheets
                    .insert_stylesheet_before(sheet.clone(), before, &guard)
            }
            None => data
                .author_stylesheets
                .append_stylesheet(sheet.clone(), &guard),
        }
        data.sheet_owners.insert(insert_at, (Some(node), sheet));
        data.author_styles_dirty = true;
        drop(guard);
        self.rare_doc_mut()
            .shadow_sheet_features
            .push((shadow, Some(node), has_has, has_sibling));
        self.recompute_selector_features();
        true
    }

    fn remove_all_stylesheets_in_subtree(&mut self, root: NodeId) {
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            if self
                .element(id)
                .is_some_and(|el| el.flags & EL_HAS_STYLESHEET != 0)
            {
                self.remove_stylesheet_for_node(id);
            }
            let mut child = self.links(id).and_then(|links| links.first_child);
            while let Some(child_id) = child {
                child = self.links(child_id).and_then(|links| links.next_sibling);
                stack.push(child_id);
            }
        }
    }

    fn update_style_elements_in_subtree(&mut self, root: NodeId) {
        if !is_style_element(self, root)
            && self
                .links(root)
                .and_then(|links| links.first_child)
                .is_none()
        {
            return;
        }
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            if is_style_element(self, id) {
                self.update_style_element(id);
            }
            let mut child = self.links(id).and_then(|links| links.first_child);
            while let Some(child_id) = child {
                child = self.links(child_id).and_then(|links| links.next_sibling);
                stack.push(child_id);
            }
        }
    }

    fn containing_shadow_root_for(&self, node: NodeId) -> Option<NodeId> {
        let mut current = self.links(node).and_then(|links| links.parent);
        while let Some(id) = current {
            let links = self.links(id)?;
            if links.kind == NodeKind::ShadowRoot {
                return Some(id);
            }
            current = links.parent;
        }
        None
    }

    fn can_link_child(&self, parent: NodeId, child: NodeId) -> bool {
        if parent == child || child == self.root {
            return false;
        }
        if self.links(parent).is_none() || self.links(child).is_none() {
            return false;
        }
        let Some(child_links) = self.links(child) else {
            return false;
        };
        if matches!(child_links.kind, NodeKind::Document | NodeKind::ShadowRoot) {
            return false;
        }
        let mut current = Some(parent);
        while let Some(id) = current {
            if id == child {
                return false;
            }
            let Some(links) = self.links(id) else {
                break;
            };
            current = if let Some(parent_id) = links.parent {
                Some(parent_id)
            } else if links.kind == NodeKind::ShadowRoot {
                self.shadow_root_data(id).map(|data| data.host)
            } else {
                None
            };
        }
        true
    }

    /// Append `child` as the last child of `parent`, detaching it from any prior parent.
    pub fn append_child(&mut self, parent: NodeId, child: NodeId) -> bool {
        if !self.can_link_child(parent, child) {
            return false;
        }
        let old_parent = self.links(child).and_then(|links| links.parent);
        self.detach_links(child);
        self.purge_slot_maps_for_subtree(child);
        if old_parent.is_some() {
            self.remove_all_stylesheets_in_subtree(child);
        }
        self.link_child_at_tail(parent, child);
        self.adjust_connected_styles_on_insert(old_parent, parent, child);
        self.mark_shadow_roots_dirty_for(parent);
        if let Some(old) = old_parent {
            self.mark_shadow_roots_dirty_for(old);
        }
        self.mark_shadow_roots_dirty_for(child);
        self.refresh_inserted_inherited_states(parent, child);
        let skip_option_refresh = old_parent.is_none()
            && self.is_html_tag(parent, "select")
            && self.is_html_tag(child, "option")
            && !self.node_in_disabled_form_context(parent);
        if !skip_option_refresh && self.element(child).is_some() {
            self.refresh_element_state(child);
        }
        self.mark_node_dirty(parent, true, true);
        self.mark_node_dirty(child, true, true);
        self.mark_child_list_change(parent);
        if let Some(old) = old_parent {
            self.mark_node_dirty(old, true, true);
            self.mark_child_list_change(old);
        }
        self.after_child_list_change(parent, old_parent, child);
        self.update_control_after_child_insert(parent, child);
        if let Some(old) = old_parent {
            self.update_control_after_child_remove(old, child);
        }
        self.maybe_refresh_base_after_insert(child, true);
        self.damage.insert(Damage::ALL);
        true
    }

    fn link_child_at_tail(&mut self, parent: NodeId, child: NodeId) {
        let first = self.links(parent).and_then(|links| links.first_child);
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

    fn after_child_list_change(
        &mut self,
        parent: NodeId,
        old_parent: Option<NodeId>,
        child: NodeId,
    ) {
        if is_style_element(self, parent) {
            self.update_style_element(parent);
        }
        if let Some(old) = old_parent {
            if is_style_element(self, old) {
                self.update_style_element(old);
            }
        }
        self.update_style_elements_in_subtree(child);
    }

    /// Append a freshly created `child` at `parent`'s tail without detach or damage.
    pub(crate) fn append_fresh_child(&mut self, parent: NodeId, child: NodeId) {
        debug_assert!(self.links(child).is_some_and(|l| l.parent.is_none()));
        if self.links(parent).is_none() {
            return;
        }
        self.link_child_at_tail(parent, child);
        self.adjust_connected_styles_on_insert(None, parent, child);
        self.refresh_inserted_inherited_states(parent, child);
        if self.element(child).is_some() {
            self.refresh_element_state(child);
        }
        self.mark_control_dirty_for_parent(parent);
        self.maybe_sync_inserted_selectedcontent(parent, child);
        self.maybe_refresh_base_after_insert(child, true);
    }

    /// Insert `child` immediately before `reference` under `reference`'s parent.
    pub fn insert_before(&mut self, reference: NodeId, child: NodeId) -> bool {
        if reference == child {
            return false;
        }
        let Some(parent) = self.links(reference).and_then(|links| links.parent) else {
            return false;
        };
        if !self.can_link_child(parent, child) {
            return false;
        }
        let old_parent = self.links(child).and_then(|links| links.parent);
        self.detach_links(child);
        self.purge_slot_maps_for_subtree(child);
        if old_parent.is_some() {
            self.remove_all_stylesheets_in_subtree(child);
        }
        self.link_before(reference, child);
        self.adjust_connected_styles_on_insert(old_parent, parent, child);
        self.mark_shadow_roots_dirty_for(parent);
        if let Some(old) = old_parent {
            self.mark_shadow_roots_dirty_for(old);
        }
        self.mark_shadow_roots_dirty_for(child);
        self.refresh_inserted_inherited_states(parent, child);
        let skip_option_refresh = old_parent.is_none()
            && self.is_html_tag(parent, "select")
            && self.is_html_tag(child, "option")
            && !self.node_in_disabled_form_context(parent);
        if !skip_option_refresh && self.element(child).is_some() {
            self.refresh_element_state(child);
        }
        self.mark_node_dirty(parent, true, true);
        self.mark_node_dirty(child, true, true);
        self.mark_child_list_change(parent);
        if let Some(old) = old_parent {
            self.mark_node_dirty(old, true, true);
            self.mark_child_list_change(old);
        }
        self.after_child_list_change(parent, old_parent, child);
        self.update_control_after_child_insert(parent, child);
        if let Some(old) = old_parent {
            self.update_control_after_child_remove(old, child);
        }
        self.maybe_refresh_base_after_insert(child, false);
        self.damage.insert(Damage::ALL);
        true
    }

    fn link_before(&mut self, reference: NodeId, child: NodeId) {
        let Some(parent) = self.links(reference).and_then(|links| links.parent) else {
            return;
        };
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
    }

    pub(crate) fn insert_fresh_before(&mut self, reference: NodeId, child: NodeId) {
        debug_assert!(self.links(child).is_some_and(|l| l.parent.is_none()));
        if reference == child
            || self
                .links(reference)
                .and_then(|links| links.parent)
                .is_none()
        {
            return;
        }
        self.link_before(reference, child);
        let parent = self.links(reference).and_then(|links| links.parent);
        if let Some(parent) = parent {
            self.adjust_connected_styles_on_insert(None, parent, child);
            self.refresh_inserted_inherited_states(parent, child);
        }
        if self.element(child).is_some() {
            self.refresh_element_state(child);
        }
        if let Some(parent) = parent {
            self.mark_control_dirty_for_parent(parent);
            self.maybe_sync_inserted_selectedcontent(parent, child);
        }
        self.maybe_refresh_base_after_insert(child, false);
    }

    /// Detach `node` from its parent without freeing it.
    pub fn detach_node(&mut self, node: NodeId) {
        if node == self.root || self.links(node).is_none() {
            return;
        }
        let old_parent = self.links(node).and_then(|links| links.parent);
        self.subtract_connected_styles(node);
        self.detach_links(node);
        self.purge_slot_maps_for_subtree(node);
        self.remove_all_stylesheets_in_subtree(node);
        self.propagate_contenteditable(node, false);
        self.mark_shadow_roots_dirty_for(node);
        if let Some(parent) = old_parent {
            self.mark_shadow_roots_dirty_for(parent);
        }
        self.mark_node_dirty(node, true, true);
        self.mark_style_change_at(node);
        if let Some(parent) = old_parent {
            self.mark_node_dirty(parent, true, true);
            self.mark_child_list_change(parent);
        }
        self.after_child_list_change(old_parent.unwrap_or(node), old_parent, node);
        if let Some(parent) = old_parent {
            self.update_control_after_child_remove(parent, node);
        }
        self.maybe_refresh_base_after_removal(node);
        self.damage.insert(Damage::ALL);
    }

    /// Detach `node` and free its entire subtree from the arenas.
    pub fn remove_node(&mut self, node: NodeId) {
        if node == self.root || self.links(node).is_none() {
            return;
        }
        let old_parent = self.links(node).and_then(|links| links.parent);
        self.subtract_connected_styles(node);
        self.detach_links(node);
        self.purge_slot_maps_for_subtree(node);
        self.mark_shadow_roots_dirty_for(node);
        if let Some(parent) = old_parent {
            self.mark_shadow_roots_dirty_for(parent);
        }
        self.mark_node_dirty(node, true, true);
        if let Some(parent) = old_parent {
            self.mark_node_dirty(parent, true, true);
            self.mark_child_list_change(parent);
        }
        if let Some(parent) = old_parent {
            self.update_control_after_child_remove(parent, node);
        }
        self.maybe_refresh_base_after_removal(node);
        self.free_subtree(node);
        if let Some(parent) = old_parent {
            if is_style_element(self, parent) {
                self.update_style_element(parent);
            }
        }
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
    pub fn release_scratch(&mut self) {
        let live = self.live_node_count().max(1);
        let text_bytes = self
            .text_buf
            .total_bytes()
            .saturating_add(self.strings.total_bytes());
        let pool_slots = self
            .attr_pool
            .attrs
            .len()
            .saturating_add(self.attr_pool.classes.len());
        if text_bytes > live.saturating_mul(512) || pool_slots > live.saturating_mul(16) {
            self.compact_pools();
        }
    }

    /// Rebuild text, attribute, class, and string pools from live nodes only.
    pub fn compact_pools(&mut self) {
        self.compact_text_buffer();
        self.compact_attr_and_string_pools();
    }

    fn compact_text_buffer(&mut self) {
        let old_text = std::mem::take(&mut self.text_buf);
        let mut new_text = TextBuffer::new();
        let count = u32::try_from(self.nodes.len()).unwrap_or(u32::MAX);
        for index in 0..count {
            let Some(node) = self.node_id_at(index) else {
                continue;
            };
            let Some(links) = self.links(node).copied() else {
                continue;
            };
            if !matches!(links.kind, NodeKind::Text | NodeKind::Comment)
                || links.payload_idx == NO_PAYLOAD
            {
                continue;
            }
            let Some(span) = self.text_spans.get(links.payload_idx).copied() else {
                continue;
            };
            let new_span = new_text.push(old_text.get(span));
            if let Some(slot) = self.text_spans.get_mut(links.payload_idx) {
                *slot = new_span;
            }
        }
        self.text_buf = new_text;
    }

    fn compact_attr_and_string_pools(&mut self) {
        let mut new_pool = AttrPool::new();
        let mut new_strings = StringInterner::new();
        let old_pool = &self.attr_pool;
        let old_strings = &self.strings;
        let elements = &mut self.elements;
        let count = u32::try_from(elements.len()).unwrap_or(u32::MAX);
        for index in 0..count {
            let Some(el) = elements.get_mut(index) else {
                continue;
            };
            let attr_len = el.attr_len as usize;
            if attr_len == 0 {
                el.attr_start = 0;
            } else {
                let old_start = el.attr_start as usize;
                let new_start =
                    u32::try_from(new_pool.attrs.len()).expect("attribute pool exceeded u32");
                for rel in 0..attr_len {
                    let old_slot = (old_start + rel) as u32;
                    let old_entry = &old_pool.attrs[old_start + rel];
                    let value = old_strings.get(old_entry.value);
                    let interned = new_strings.intern_attr_value(value);
                    let new_slot = new_pool.attrs.len() as u32;
                    new_pool.attrs.push(element::AttrEntry {
                        local: old_entry.local.clone(),
                        value: interned,
                        ns: old_entry.ns,
                    });
                    if let Some(prefix) = old_pool.prefixes.get(&old_slot) {
                        new_pool.prefixes.insert(new_slot, prefix.clone());
                    }
                    if let Some(namespace) = old_pool.custom_attr_ns(old_slot) {
                        new_pool.set_custom_attr_ns(new_slot, namespace.clone());
                    }
                }
                el.attr_start = new_start;
            }
            let class_len = el.class_len as usize;
            if class_len == 0 {
                el.class_start = 0;
            } else {
                let old_start = el.class_start as usize;
                let new_start =
                    u32::try_from(new_pool.classes.len()).expect("class pool exceeded u32");
                new_pool.classes.extend(
                    old_pool.classes[old_start..old_start + class_len]
                        .iter()
                        .cloned(),
                );
                el.class_start = new_start;
            }
        }
        self.attr_pool = new_pool;
        self.strings = new_strings;
    }

    /// Parse an HTML document string with the default URL and viewport.
    pub fn from_html(html: &str) -> Self {
        let base_url = Url::parse("about:blank").expect("static URL must parse");
        Self::parse_html(html, base_url, Viewport::default())
    }

    /// Parse an HTML document string using the HTML5 parser.
    pub fn parse_html(html: &str, base_url: Url, viewport: Viewport) -> Self {
        parse::parse_html(html, base_url, viewport)
    }

    /// Parse a document using explicit mode and scripting options.
    pub fn parse_with_options(
        input: &str,
        base_url: Url,
        viewport: Viewport,
        opts: ParseOptions,
    ) -> Self {
        parse::parse_with_options(input, base_url, viewport, opts)
    }

    /// Parse an HTML fragment in the context of `context_local`/`context_ns`.
    pub fn parse_fragment(
        &mut self,
        html: &str,
        context_local: LocalName,
        context_ns: NamespaceId,
        scripting_enabled: bool,
    ) -> NodeId {
        parse::parse_fragment(self, html, context_local, context_ns, scripting_enabled)
    }

    /// Run Stylo 0.25 cascade and style resolution on the document.
    pub fn resolve_styles(&mut self) {
        self.flush_dirty_controls();
        if self.has_shadow_roots() {
            if self.has_dirty_shadow_roots() {
                self.full_restyle_needed = true;
            }
            self.rebuild_dirty_shadow_styles();
            flat_tree::assign_all_dirty_slots(self);
        }
        stylo_bridge::resolve_styles(self);
    }

    fn has_dirty_shadow_roots(&self) -> bool {
        let count = self.shadows.len() as u32;
        for index in 0..count {
            if self
                .shadows
                .get(index)
                .is_some_and(|data| data.slot_assignment_dirty || data.author_styles_dirty)
            {
                return true;
            }
        }
        false
    }

    fn rebuild_dirty_shadow_styles(&mut self) {
        if self.shadows.live_count() == 0 {
            return;
        }
        let device = make_stylo_device(self.viewport, self.quirks_mode);
        let quirks = self.quirks_mode;
        let guard = self.shared_lock.read();
        let custom_media = style::stylesheets::CustomMediaMap::default();
        let count = self.shadows.len() as u32;
        for index in 0..count {
            let Some(data) = self.shadows.get_mut(index) else {
                continue;
            };
            if !data.author_styles_dirty {
                continue;
            }
            data.author_styles_dirty = false;
            let (flusher, _invalidations) =
                data.author_stylesheets
                    .flush(Some(&device), &custom_media, &guard);
            let mut difference = CascadeDataDifference::default();
            let _ =
                data.cascade_data
                    .rebuild(&device, quirks, flusher.sheets, &guard, &mut difference);
        }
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
        let links = self.nodes.get_mut(node.index())?;
        (links.generation == node.generation()).then_some(links)
    }

    fn set_prev_sibling_raw(&mut self, node: NodeId, prev: Option<NodeId>) {
        if let Some(links) = self.links_mut(node) {
            links.prev_sibling_raw = prev;
        }
    }

    fn mark_shadow_root_dirty(&mut self, shadow: NodeId) {
        if let Some(payload) = self.shadow_payload_idx(shadow) {
            if let Some(data) = self.shadows.get_mut(payload) {
                data.slot_assignment_dirty = true;
            }
        }
    }

    fn mark_shadow_roots_dirty_for(&mut self, node: NodeId) {
        if !self.has_shadow_roots() {
            return;
        }
        let mut current = Some(node);
        while let Some(id) = current {
            if self
                .links(id)
                .is_some_and(|links| links.kind == NodeKind::ShadowRoot)
            {
                self.mark_shadow_root_dirty(id);
                self.full_restyle_needed = true;
            }
            let shadow_of_element = self.element(id).and_then(|el| el.shadow_root());
            if let Some(shadow) = shadow_of_element {
                self.mark_shadow_root_dirty(shadow);
                self.full_restyle_needed = true;
            }
            current = self.links(id).and_then(|links| links.parent);
        }
    }

    fn purge_slot_maps_for_node(&mut self, node: NodeId) {
        if self.assigned_slot.is_empty() && self.slot_assignments.is_empty() {
            return;
        }
        if let Some(slot) = self.assigned_slot.remove(&node) {
            let empty = if let Some(list) = self.slot_assignments.get_mut(&slot) {
                list.retain(|&id| id != node);
                list.is_empty()
            } else {
                false
            };
            if empty {
                self.slot_assignments.remove(&slot);
            }
        }
        if let Some(list) = self.slot_assignments.remove(&node) {
            for id in list {
                if self.assigned_slot.get(&id) == Some(&node) {
                    self.assigned_slot.remove(&id);
                }
            }
        }
    }

    fn purge_slot_maps_for_subtree(&mut self, root: NodeId) {
        if self.assigned_slot.is_empty() && self.slot_assignments.is_empty() {
            return;
        }
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            self.purge_slot_maps_for_node(id);
            let mut child = self.links(id).and_then(|links| links.first_child);
            while let Some(child_id) = child {
                child = self.links(child_id).and_then(|links| links.next_sibling);
                stack.push(child_id);
            }
        }
    }

    pub(crate) fn set_template_contents(&mut self, template: NodeId, contents: Option<NodeId>) {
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
        }
        if let Some(el) = self.element_mut(template) {
            el.ensure_rare().template_contents = contents;
        }
        if let Some(contents) = contents {
            self.rare_doc_mut()
                .template_owners
                .insert(contents, template);
        }
    }

    fn invalidate_all_slot_assignments(&mut self) {
        if self.slot_assignments.is_empty() && self.assigned_slot.is_empty() {
            return;
        }
        self.slot_assignments.clear();
        self.assigned_slot.clear();
        let count = self.shadows.len() as u32;
        for index in 0..count {
            if let Some(data) = self.shadows.get_mut(index) {
                data.slot_assignment_dirty = true;
            }
        }
    }

    fn refresh_element_state(&mut self, node: NodeId) -> bool {
        let (static_state, old_state) = {
            let Some(el) = self.element(node) else {
                return false;
            };
            (static_element_state(self, node, el), el.state)
        };
        let dynamic = self
            .rare_doc
            .as_deref()
            .and_then(|rare| rare.dynamic_state.get(&node))
            .copied()
            .unwrap_or_else(ElementState::empty);
        let managed = managed_static_state();
        let is_link = static_state.contains(ElementState::UNVISITED);
        let mut new_state = old_state;
        new_state.remove(managed);
        if !is_link && !dynamic.contains(ElementState::VISITED) {
            new_state.remove(ElementState::VISITED);
        }
        new_state.insert(static_state);
        new_state.insert(dynamic);
        if let Some(el) = self.element_mut(node) {
            el.state = new_state;
        }
        old_state != new_state
    }

    fn refresh_state_and_mark(&mut self, node: NodeId) {
        if self.refresh_element_state(node)
            && self.links(node).is_some_and(|links| links.parent.is_some())
        {
            self.mark_style_change_at(node);
        }
    }

    fn detach_links(&mut self, node: NodeId) {
        let Some(links) = self.links(node).copied() else {
            return;
        };
        if let Some(parent) = links.parent {
            let is_first = self
                .links(parent)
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
                        .links(parent)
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
            let Some(links) = self.links(node).copied() else {
                continue;
            };
            if links.kind == NodeKind::Element {
                self.remove_stylesheet_for_node(node);
            }
            self.purge_slot_maps_for_node(node);
            if links.kind == NodeKind::ShadowRoot {
                self.invalidate_all_slot_assignments();
            }
            let owner = self
                .rare_doc
                .as_mut()
                .and_then(|rare| rare.template_owners.remove(&node));
            if let Some(owner) = owner {
                if self.element(owner).and_then(|el| el.template_contents()) == Some(node) {
                    if let Some(el) = self.element_mut(owner) {
                        el.ensure_rare().template_contents = None;
                    }
                }
            }
            let mut child = links.first_child;
            while let Some(child_id) = child {
                let next = self.links(child_id).and_then(|item| item.next_sibling);
                stack.push(child_id);
                child = next;
            }
            let Some(freed) = self.nodes.free(node.index()) else {
                continue;
            };
            self.free_payload(node, freed);
        }
    }

    fn free_payload(&mut self, node: NodeId, links: TreeLinks) {
        if links.payload_idx == NO_PAYLOAD {
            return;
        }
        match links.kind {
            NodeKind::Element => {
                if let Some(el) = self.elements.free(links.payload_idx) {
                    let html = el.ns.is_html();
                    let had_contenteditable =
                        html && el.has_attr(&self.attr_pool, &local_name!("contenteditable"));
                    let was_base = html && &*el.local_name == "base";
                    let was_style = html && &*el.local_name == "style";
                    let was_selectedcontent = html && &*el.local_name == "selectedcontent";
                    let was_disabled_container = html
                        && matches!(&*el.local_name, "fieldset" | "optgroup")
                        && el.has_attr(&self.attr_pool, &local_name!("disabled"));
                    if let Some(rare) = self.rare_doc.as_mut() {
                        rare.dynamic_state.remove(&node);
                        rare.dirty_controls.remove(&node);
                        if had_contenteditable {
                            rare.contenteditable_attr_count =
                                rare.contenteditable_attr_count.saturating_sub(1);
                        }
                        if was_disabled_container {
                            rare.disabled_container_attr_count =
                                rare.disabled_container_attr_count.saturating_sub(1);
                        }
                        if was_base {
                            rare.base_elements = rare.base_elements.saturating_sub(1);
                            rare.first_base_href = rare.first_base_href.filter(|&id| id != node);
                        }
                        if was_style {
                            rare.style_elements = rare.style_elements.saturating_sub(1);
                        }
                        if was_selectedcontent {
                            rare.selectedcontent_elements =
                                rare.selectedcontent_elements.saturating_sub(1);
                        }
                    }
                    if let Some(shadow) = el.shadow_root() {
                        self.free_subtree(shadow);
                    }
                    if let Some(tpl) = el.template_contents() {
                        if let Some(rare) = self.rare_doc.as_mut() {
                            rare.template_owners.remove(&tpl);
                        }
                        self.free_subtree(tpl);
                    }
                }
            }
            NodeKind::Text | NodeKind::Comment => {
                let _ = self.text_spans.free(links.payload_idx);
            }
            NodeKind::ShadowRoot => {
                let host = self.shadows.get(links.payload_idx).map(|data| data.host);
                let _ = self.shadows.free(links.payload_idx);
                if let Some(rare) = self.rare_doc.as_mut() {
                    rare.clonable_shadow_roots.remove(&node);
                    rare.shadow_sheet_features
                        .retain(|&(shadow, _, _, _)| shadow != node);
                }
                self.recompute_selector_features();
                if let Some(host) = host {
                    if let Some(el) = self.element_mut(host) {
                        if el.shadow_root() == Some(node) {
                            el.ensure_rare().shadow_root = None;
                        }
                    }
                }
            }
            NodeKind::DocumentType => {
                if let Some(rare) = self.rare_doc.as_mut() {
                    rare.doctypes.remove(&links.payload_idx);
                }
            }
            NodeKind::ProcessingInstruction => {
                if let Some(rare) = self.rare_doc.as_mut() {
                    rare.pis.remove(&links.payload_idx);
                }
            }
            NodeKind::Document => {}
        }
    }
}

fn is_slot_attr(local: &LocalName, ns: NamespaceId) -> bool {
    ns == NamespaceId::None && (local == &local_name!("slot") || local == &local_name!("name"))
}

fn stylesheet_selector_features(css: &str) -> (bool, bool) {
    let bytes = css.as_bytes();
    let mut filtered = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte == b'/' && bytes.get(index + 1) == Some(&b'*') {
            index += 2;
            while index < bytes.len() {
                if bytes[index] == b'*' && bytes.get(index + 1) == Some(&b'/') {
                    index += 2;
                    break;
                }
                index += 1;
            }
            continue;
        }
        if matches!(byte, b'"' | b'\'') {
            let quote = byte;
            index += 1;
            while index < bytes.len() {
                let current = bytes[index];
                index += 1;
                if current == b'\\' {
                    index += 1;
                    continue;
                }
                if current == quote {
                    break;
                }
            }
            continue;
        }
        filtered.push(byte.to_ascii_lowercase());
        index += 1;
    }
    let has_has = filtered.windows(5).any(|window| window == b":has(");
    let has_sibling = filtered.iter().any(|&byte| matches!(byte, b'+' | b'~'))
        || filtered.windows(5).any(|window| window == b":nth-")
        || filtered.windows(6).any(|window| window == b"-child")
        || filtered.windows(8).any(|window| window == b"-of-type")
        || filtered.windows(3).any(|window| window == b"of ");
    (has_has, has_sibling)
}

fn is_style_element(doc: &Document, node: NodeId) -> bool {
    doc.element(node)
        .is_some_and(|el| el.ns.is_html() && &*el.local_name == "style")
}

fn is_valid_shadow_host(el: &ElementData) -> bool {
    if !el.ns.is_html() {
        return false;
    }
    let name: &str = &el.local_name;
    if name.contains('-') {
        return true;
    }
    matches!(
        name,
        "article"
            | "aside"
            | "blockquote"
            | "body"
            | "div"
            | "footer"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "header"
            | "main"
            | "nav"
            | "p"
            | "section"
            | "span"
    )
}

fn is_form_control_element(el: &ElementData) -> bool {
    el.ns.is_html()
        && matches!(
            &*el.local_name,
            "button" | "input" | "select" | "textarea" | "optgroup" | "option" | "fieldset"
        )
}

fn managed_static_state() -> ElementState {
    ElementState::DEFINED
        | ElementState::ENABLED
        | ElementState::DISABLED
        | ElementState::REQUIRED
        | ElementState::OPTIONAL_
        | ElementState::CHECKED
        | ElementState::READWRITE
        | ElementState::READONLY
        | ElementState::PLACEHOLDER_SHOWN
        | ElementState::VALID
        | ElementState::INVALID
        | ElementState::OPEN
        | ElementState::UNVISITED
}

fn element_value_is_empty(doc: &Document, node: NodeId, name: &str) -> bool {
    if name == "textarea" {
        let mut child = doc.links(node).and_then(|links| links.first_child);
        while let Some(id) = child {
            let is_text = doc
                .links(id)
                .is_some_and(|links| links.kind == NodeKind::Text);
            if is_text && doc.text(id).is_some_and(|text| !text.is_empty()) {
                return false;
            }
            child = doc.links(id).and_then(|links| links.next_sibling);
        }
        return true;
    }
    doc.attr(node, &local_name!("value"))
        .is_none_or(str::is_empty)
}

fn is_contenteditable(doc: &Document, node: NodeId) -> bool {
    doc.element(node)
        .is_some_and(|el| el.flags & EL_CONTENTEDITABLE != 0)
}

fn input_type_matches(raw: Option<&str>, expected: &str) -> bool {
    raw.is_some_and(|value| value.trim().eq_ignore_ascii_case(expected))
}

fn is_text_like_input_type(raw: Option<&str>) -> bool {
    let Some(value) = raw else {
        return true;
    };
    let value = value.trim();
    const EXCLUDED: &[&str] = &[
        "checkbox", "radio", "range", "hidden", "file", "button", "submit", "reset", "image",
        "color",
    ];
    !EXCLUDED
        .iter()
        .any(|excluded| value.eq_ignore_ascii_case(excluded))
}

pub(crate) fn select_ancestor(doc: &Document, node: NodeId) -> Option<NodeId> {
    let mut current = doc.links(node).and_then(|links| links.parent);
    while let Some(id) = current {
        let el = doc.element(id)?;
        if !el.ns.is_html() {
            return None;
        }
        let name: &str = &el.local_name;
        if name == "select" {
            return Some(id);
        }
        if name == "optgroup" {
            current = doc.links(id).and_then(|links| links.parent);
            continue;
        }
        return None;
    }
    None
}

fn option_is_selected(doc: &Document, option: NodeId) -> bool {
    let Some(select) = select_ancestor(doc, option) else {
        return doc.attr(option, &local_name!("selected")).is_some();
    };
    if doc.attr(select, &local_name!("multiple")).is_some() {
        return doc.attr(option, &local_name!("selected")).is_some();
    }
    doc.element(select)
        .and_then(|el| el.rare.as_deref())
        .is_some_and(|rare| rare.selected_option == Some(option))
}

pub(crate) fn control_disabled_by_ancestor(doc: &Document, node: NodeId) -> bool {
    const MAX_WALK: usize = 256;
    let is_option = doc
        .element(node)
        .is_some_and(|el| el.ns.is_html() && &*el.local_name == "option");
    let mut current = doc.links(node).and_then(|links| links.parent);
    let mut depth = 0;
    while let Some(id) = current {
        if depth >= MAX_WALK {
            break;
        }
        depth += 1;
        if let Some(el) = doc.element(id) {
            if el.ns.is_html() {
                let name: &str = &el.local_name;
                if is_option
                    && name == "optgroup"
                    && doc.attr(id, &local_name!("disabled")).is_some()
                {
                    return true;
                }
                if name == "fieldset" && doc.attr(id, &local_name!("disabled")).is_some() {
                    return true;
                }
            }
        }
        current = doc.links(id).and_then(|links| links.parent);
    }
    false
}

fn static_element_state(doc: &Document, node: NodeId, el: &ElementData) -> ElementState {
    let mut state = ElementState::empty();
    let name: &str = &el.local_name;
    let html = el.ns.is_html();
    if !html || !name.contains('-') {
        state.insert(ElementState::DEFINED);
    }
    let is_control = html
        && matches!(
            name,
            "button" | "input" | "select" | "textarea" | "optgroup" | "option" | "fieldset"
        );
    if is_control {
        let disabled = doc.attr(node, &local_name!("disabled")).is_some()
            || control_disabled_by_ancestor(doc, node);
        if disabled {
            state.insert(ElementState::DISABLED);
        } else {
            state.insert(ElementState::ENABLED);
        }
    }
    if html && matches!(name, "input" | "select" | "textarea") {
        if doc.attr(node, &local_name!("required")).is_some() {
            state.insert(ElementState::REQUIRED);
        } else {
            state.insert(ElementState::OPTIONAL_);
        }
    }
    let input_type = if html && name == "input" {
        doc.attr(node, &local_name!("type"))
    } else {
        None
    };
    let is_checkbox = html && name == "input" && input_type_matches(input_type, "checkbox");
    let is_radio = html && name == "input" && input_type_matches(input_type, "radio");
    let checked_attr = html && name == "input" && doc.attr(node, &local_name!("checked")).is_some();
    if checked_attr {
        state.insert(ElementState::CHECKED);
    }
    if html && name == "option" {
        let selected = option_is_selected(doc, node);
        if selected {
            state.insert(ElementState::CHECKED);
        }
    }
    let disabled = state.contains(ElementState::DISABLED);
    let readonly_attr = html
        && matches!(name, "input" | "textarea")
        && doc.attr(node, &local_name!("readonly")).is_some();
    let text_like = html && name == "input" && is_text_like_input_type(input_type);
    let editable = ((text_like || (html && name == "textarea")) && !disabled && !readonly_attr)
        || is_contenteditable(doc, node);
    if editable {
        state.insert(ElementState::READWRITE);
    } else {
        state.insert(ElementState::READONLY);
    }
    if html && matches!(name, "input" | "textarea") {
        let placeholder = doc.attr(node, &local_name!("placeholder")).unwrap_or("");
        let value_empty = element_value_is_empty(doc, node, name);
        if !placeholder.is_empty() && value_empty {
            state.insert(ElementState::PLACEHOLDER_SHOWN);
        }
        let required = state.contains(ElementState::REQUIRED);
        let valid = if required {
            if is_checkbox || is_radio {
                checked_attr
            } else {
                !value_empty
            }
        } else {
            true
        };
        if valid {
            state.insert(ElementState::VALID);
        } else {
            state.insert(ElementState::INVALID);
        }
    }
    if html && name == "select" {
        let required = state.contains(ElementState::REQUIRED);
        let has_selection = el
            .rare
            .as_deref()
            .is_some_and(|rare| rare.select_has_selection);
        let valid = !required || has_selection;
        if valid {
            state.insert(ElementState::VALID);
        } else {
            state.insert(ElementState::INVALID);
        }
    }
    if html
        && matches!(name, "details" | "dialog")
        && doc.attr(node, &local_name!("open")).is_some()
    {
        state.insert(ElementState::OPEN);
    }
    if el.flags & EL_IS_LINK != 0 {
        state.insert(ElementState::UNVISITED);
    }
    state
}

impl Default for Document {
    fn default() -> Self {
        Self::new()
    }
}

pub(crate) fn init_style_prefs() {
    use std::sync::Once;
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        stylo_static_prefs::set_pref!("layout.css.contain.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.counters.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.nth-child-of.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.has-selector.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.color-mix-multi-color.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.container-queries.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.font-variations.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.light-dark.images.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.tree-counting-functions.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.anchor-positioning.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.font-synthesis.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.font-variant-caps.all-values.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.font-variant-emoji.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.hyphens.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.text-autospace.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.text-combine-upright.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.text-emphasis.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.text-wrap-style.balance.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.svg-properties.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.transform-box.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.display-webkit-box.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.filter-urls.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.flexbox-balance.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.writing-mode.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.writing-mode.text-orientation.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.grid-template-subgrid-value.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.appearance.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.appearance-base.enabled", true);
        stylo_static_prefs::set_pref!("dom.select.customizable_select.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.text-overflow.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.zoom.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.word-break.break-word.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.background-clip.text.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.webkit-text-fill-color.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.at-scope.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.starting-style-at-rules.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.style-queries.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.columns.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.masking.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.overscroll-behavior.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.scroll-behavior.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.font-size-adjust.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.text-underline-position.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.text-decoration-inset.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.ruby.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.text-box.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.scrollbar-styling.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.forced-color-adjust.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.math-properties.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.motion-path.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.view-transitions.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.scroll-driven-animations.enabled", true);
    });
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
    use super::{Damage, Document, NodeId, NodeKind, TreeLinks, Viewport};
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

    #[test]
    fn node_id_packs_generation_and_index() {
        let id = NodeId::from_parts(0x00AB_CDEF, 7).expect("id fits");
        assert_eq!(id.index(), 0x00AB_CDEF);
        assert_eq!(id.generation(), 7);
        assert_eq!(NodeId::from_raw(id.raw()), Some(id));
        assert_eq!(NodeId::from_index(0).expect("zero index").generation(), 1);
        assert!(NodeId::from_index(0x0100_0000).is_none());
        assert!(NodeId::from_raw(0).is_none());
    }

    #[test]
    fn removing_slotted_nodes_and_slot_keeps_slot_maps_and_generations_sound() {
        let mut doc = Document::new();
        let host = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
        doc.append_child(doc.root(), host);
        let shadow = doc
            .attach_shadow(host, ShadowRootMode::Open)
            .expect("shadow root");
        let slot = doc.create_element(LocalName::from("slot"), NamespaceId::Html, None);
        doc.append_child(shadow, slot);
        let child = doc.create_element(LocalName::from("span"), NamespaceId::Html, None);
        doc.append_child(host, child);
        doc.resolve_styles();
        assert_eq!(doc.assigned_slot.get(&child), Some(&slot));
        assert_eq!(doc.slot_assignments.get(&slot), Some(&vec![child]));

        let old_slot_raw = slot.raw();
        let old_child_raw = child.raw();
        doc.remove_node(slot);
        doc.remove_node(child);
        assert!(doc.links(slot).is_none());
        assert!(doc.links(child).is_none());
        assert!(!doc.assigned_slot.contains_key(&child));
        assert!(!doc.slot_assignments.contains_key(&slot));

        let new_a = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
        let new_b = doc.create_element(LocalName::from("span"), NamespaceId::Html, None);
        doc.append_child(host, new_a);
        doc.append_child(shadow, new_b);
        doc.resolve_styles();
        assert!(doc.links(slot).is_none());
        assert!(doc.links(child).is_none());
        assert_ne!(new_a.raw(), old_slot_raw);
        assert_ne!(new_b.raw(), old_child_raw);
        assert!(doc.links(new_a).is_some());
        assert!(doc.links(new_b).is_some());
    }

    #[test]
    fn append_and_insert_reject_cycles_and_non_childable_nodes() {
        let mut doc = Document::new();
        let root = doc.root();
        let parent = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
        let child = doc.create_element(LocalName::from("span"), NamespaceId::Html, None);
        assert!(doc.append_child(root, parent));
        assert!(doc.append_child(parent, child));
        assert!(!doc.append_child(child, parent));
        assert!(!doc.append_child(parent, parent));
        assert!(!doc.append_child(root, root));
        let shadow = doc
            .attach_shadow(parent, ShadowRootMode::Open)
            .expect("shadow root");
        assert!(!doc.append_child(root, shadow));
        let template = doc.create_element(LocalName::from("template"), NamespaceId::Html, None);
        let contents = doc.create_node(NodeKind::Document);
        doc.element_mut(template)
            .expect("template element")
            .ensure_rare()
            .template_contents = Some(contents);
        assert!(doc.append_child(root, template));
        assert!(!doc.append_child(root, contents));
        let other = doc.create_element(LocalName::from("p"), NamespaceId::Html, None);
        assert!(doc.append_child(parent, other));
        assert!(!doc.insert_before(other, parent));
        assert!(!doc.insert_before(other, shadow));
        let inserted = doc.create_element(LocalName::from("em"), NamespaceId::Html, None);
        assert!(doc.insert_before(other, inserted));
        assert_eq!(doc.prev_sibling(other), Some(inserted));
    }

    #[test]
    fn layout_dirty_bits_propagate_and_clear_only_dirty_nodes() {
        let mut doc = Document::new();
        let parent = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
        let child = doc.create_element(LocalName::from("span"), NamespaceId::Html, None);
        let clean = doc.create_element(LocalName::from("p"), NamespaceId::Html, None);
        doc.append_child(doc.root(), parent);
        doc.append_child(parent, child);
        doc.append_child(parent, clean);
        doc.clear_all_layout_dirty();
        assert!(!doc.is_layout_dirty(child));
        assert!(!doc.has_dirty_layout_descendants(parent));
        assert!(!doc.is_layout_dirty(clean));

        doc.mark_layout_dirty(child);
        assert!(doc.is_layout_dirty(child));
        assert!(doc.has_dirty_layout_descendants(parent));
        assert!(doc.has_dirty_layout_descendants(doc.root()));
        assert!(!doc.is_layout_dirty(parent));
        assert!(!doc.is_layout_dirty(clean));
        assert!(!doc.has_dirty_layout_descendants(clean));

        doc.clear_all_layout_dirty();
        assert!(!doc.is_layout_dirty(child));
        assert!(!doc.has_dirty_layout_descendants(parent));
        assert!(!doc.has_dirty_layout_descendants(doc.root()));
        assert!(!doc.is_layout_dirty(clean));

        doc.mark_node_dirty(parent, false, true);
        assert!(doc.is_layout_dirty(parent));
        doc.clear_all_layout_dirty();
        assert!(!doc.is_layout_dirty(parent));
    }

    #[test]
    fn compact_pools_reclaims_dead_text_and_attr_bytes_keeping_live_data() {
        let mut doc = Document::new();
        let div = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
        let text = doc.create_text("start");
        doc.append_child(doc.root(), div);
        doc.append_child(div, text);
        for i in 0..5000 {
            let attr_value = format!("value-{i:04}-padding-padding-padding");
            doc.set_attr(
                div,
                LocalName::from("data-i"),
                NamespaceId::None,
                None,
                &attr_value,
            );
            let text_value = format!("text-{i:04}-padding-padding-padding");
            doc.set_text(text, &text_value);
        }
        doc.set_attr(
            div,
            LocalName::from("id"),
            NamespaceId::None,
            None,
            "live-id",
        );
        doc.set_text(text, "live text");
        let text_before = doc.text_buf.total_bytes();
        let strings_before = doc.strings.total_bytes();
        let attrs_before = doc.attr_pool.attrs.len();
        assert!(text_before > 50_000, "text_before={text_before}");
        assert!(strings_before > 100_000, "strings_before={strings_before}");

        doc.compact_pools();

        assert_eq!(doc.text(text), Some("live text"));
        assert_eq!(doc.attr(div, &LocalName::from("id")), Some("live-id"));
        let data_i = doc
            .attr(div, &LocalName::from("data-i"))
            .expect("data-i live");
        assert!(data_i.starts_with("value-4999-"));
        assert_eq!(doc.attr_pool.attrs.len(), attrs_before);
        let text_after = doc.text_buf.total_bytes();
        let strings_after = doc.strings.total_bytes();
        assert!(text_after < 1024, "text_after={text_after}");
        assert!(strings_after < 1024, "strings_after={strings_after}");
        assert!(text_after * 10 < text_before);
        assert!(strings_after * 10 < strings_before);
        assert!(doc.outer_html(div).contains("live text"));
    }

    #[test]
    fn document_remove_attr_updates_state_damage_and_inline_style() {
        use stylo_dom::ElementState;
        let mut doc = Document::new();
        let input = doc.create_element(LocalName::from("input"), NamespaceId::Html, None);
        doc.append_child(doc.root(), input);
        doc.set_attr(
            input,
            LocalName::from("required"),
            NamespaceId::None,
            None,
            "",
        );
        doc.set_attr(
            input,
            LocalName::from("style"),
            NamespaceId::None,
            None,
            "color: red",
        );
        doc.take_damage();
        assert!(doc.remove_attr(input, &LocalName::from("required"), NamespaceId::None));
        let damage = doc.damage();
        assert!(damage.contains(Damage::STYLE));
        assert!(damage.contains(Damage::CONSTRUCT_BOX));
        assert!(damage.contains(Damage::COUNTERS));
        assert!(damage.contains(Damage::SLOTS));
        let state = doc.element(input).expect("element").state;
        assert!(!state.contains(ElementState::REQUIRED));
        assert!(state.contains(ElementState::OPTIONAL_));

        doc.resolve_styles();
        assert!(doc
            .element(input)
            .expect("element")
            .inline_style()
            .is_some());
        assert!(doc.remove_attr(input, &LocalName::from("style"), NamespaceId::None));
        assert!(doc
            .element(input)
            .expect("element")
            .inline_style()
            .is_none());
        assert!(doc.inline_styles_dirty);
        assert!(!doc.remove_attr(input, &LocalName::from("style"), NamespaceId::None));
    }

    #[test]
    fn empty_text_set_text_toggles_construct_box() {
        let mut doc = Document::new();
        let div = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
        let text = doc.create_text("   ");
        doc.append_child(doc.root(), div);
        doc.append_child(div, text);
        doc.take_damage();
        assert!(doc.set_text(text, "hello"));
        assert!(doc.damage().contains(Damage::CONSTRUCT_BOX));
        doc.take_damage();
        assert!(doc.set_text(text, "world"));
        assert!(!doc.damage().contains(Damage::CONSTRUCT_BOX));
        doc.take_damage();
        assert!(doc.set_text(text, ""));
        assert!(doc.damage().contains(Damage::CONSTRUCT_BOX));
    }

    #[test]
    fn lazy_style_subtree_dirty_defers_expansion_until_collection() {
        use crate::{NODE_STYLE_DESCENDANT_DIRTY, NODE_STYLE_DIRTY, NODE_STYLE_SUBTREE_DIRTY};
        let mut doc = Document::new();
        let mut parent = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
        doc.append_child(doc.root(), parent);
        let mut children = Vec::new();
        for _ in 0..64 {
            let child = doc.create_element(LocalName::from("span"), NamespaceId::Html, None);
            doc.append_child(parent, child);
            children.push(child);
            parent = child;
        }
        doc.clear_style_dirty();
        let top = doc
            .links(doc.root())
            .and_then(|links| links.first_child)
            .expect("top div");
        doc.mark_style_subtree_dirty(top);
        let top_flags = doc.links(top).expect("top").flags;
        assert_ne!(top_flags & NODE_STYLE_SUBTREE_DIRTY, 0);
        assert_ne!(top_flags & NODE_STYLE_DIRTY, 0);
        assert_ne!(
            doc.links(doc.root()).expect("root").flags & NODE_STYLE_DESCENDANT_DIRTY,
            0
        );
        let deepest = *children.last().expect("deepest");
        assert_eq!(
            doc.links(deepest).expect("deepest").flags & NODE_STYLE_DIRTY,
            0
        );
        let dirty = doc.collect_style_dirty_elements();
        assert_eq!(dirty.len(), 65);
        assert_ne!(
            doc.links(deepest).expect("deepest").flags & NODE_STYLE_DIRTY,
            0
        );
        assert_eq!(
            doc.links(deepest).expect("deepest").flags & NODE_STYLE_SUBTREE_DIRTY,
            0
        );
        doc.clear_style_dirty();
        assert_eq!(
            doc.links(deepest).expect("deepest").flags & NODE_STYLE_DIRTY,
            0
        );
    }

    #[test]
    fn template_contents_cleared_when_freed_directly() {
        let mut doc = Document::new();
        let template = doc.create_element(LocalName::from("template"), NamespaceId::Html, None);
        doc.append_child(doc.root(), template);
        let contents = doc.create_node(NodeKind::Document);
        doc.set_template_contents(template, Some(contents));
        assert_eq!(
            doc.element(template).and_then(|el| el.template_contents()),
            Some(contents)
        );
        doc.remove_node(contents);
        assert_eq!(
            doc.element(template).and_then(|el| el.template_contents()),
            None
        );
    }

    #[test]
    fn contenteditable_and_fieldset_disabled_refresh_descendants() {
        use stylo_dom::ElementState;
        let mut doc = Document::new();
        let fieldset = doc.create_element(LocalName::from("fieldset"), NamespaceId::Html, None);
        let input = doc.create_element(LocalName::from("input"), NamespaceId::Html, None);
        doc.append_child(doc.root(), fieldset);
        doc.append_child(fieldset, input);
        doc.set_attr(
            fieldset,
            LocalName::from("disabled"),
            NamespaceId::None,
            None,
            "",
        );
        assert!(doc
            .element(input)
            .expect("input")
            .state
            .contains(ElementState::DISABLED));
        assert!(doc.remove_attr(fieldset, &LocalName::from("disabled"), NamespaceId::None));
        assert!(doc
            .element(input)
            .expect("input")
            .state
            .contains(ElementState::ENABLED));

        let editable = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
        let span = doc.create_element(LocalName::from("span"), NamespaceId::Html, None);
        doc.append_child(doc.root(), editable);
        doc.append_child(editable, span);
        doc.set_attr(
            editable,
            LocalName::from("contenteditable"),
            NamespaceId::None,
            None,
            "true",
        );
        assert!(doc
            .element(span)
            .expect("span")
            .state
            .contains(ElementState::READWRITE));
        assert!(doc.remove_attr(
            editable,
            &LocalName::from("contenteditable"),
            NamespaceId::None
        ));
        assert!(doc
            .element(span)
            .expect("span")
            .state
            .contains(ElementState::READONLY));
    }

    #[test]
    fn style_epoch_tracks_every_stylesheet_mutation() {
        let mut doc = Document::new();
        let host = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
        doc.append_child(doc.root(), host);
        let shadow = doc
            .attach_shadow(host, ShadowRootMode::Open)
            .expect("shadow root");
        let style = doc.create_element(LocalName::from("style"), NamespaceId::Html, None);
        let text = doc.create_text("p { color: red; }");
        doc.append_child(doc.root(), style);
        doc.append_child(style, text);
        let mut epoch = doc.style_epoch();
        doc.add_author_stylesheet("p { color: blue; }");
        assert!(doc.style_epoch() > epoch);
        epoch = doc.style_epoch();
        doc.update_style_element(style);
        assert!(doc.style_epoch() > epoch);
        epoch = doc.style_epoch();
        doc.add_shadow_stylesheet(shadow, "span { display: block; }");
        assert!(doc.style_epoch() > epoch);
        epoch = doc.style_epoch();
        let link = doc.create_element(LocalName::from("link"), NamespaceId::Html, None);
        doc.append_child(doc.root(), link);
        doc.add_linked_stylesheet(link, "em { color: green; }", None);
        assert!(doc.style_epoch() > epoch);
        epoch = doc.style_epoch();
        assert!(doc.remove_stylesheet_for_node(link));
        assert!(doc.style_epoch() > epoch);
        epoch = doc.style_epoch();
        doc.set_viewport(Viewport {
            width: 1024.0,
            height: 768.0,
            hidpi_scale: 1.0,
        });
        assert!(doc.style_epoch() > epoch);
    }

    #[test]
    fn has_style_elements_tracks_connected_styles() {
        let mut doc = Document::new();
        assert!(!doc.has_style_elements());
        let style = doc.create_element(LocalName::from("style"), NamespaceId::Html, None);
        assert!(!doc.has_style_elements());
        doc.append_child(doc.root(), style);
        assert!(doc.has_style_elements());
        doc.detach_node(style);
        assert!(!doc.has_style_elements());
        doc.append_child(doc.root(), style);
        assert!(doc.has_style_elements());
        doc.remove_node(style);
        assert!(!doc.has_style_elements());

        let host = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
        doc.append_child(doc.root(), host);
        let shadow = doc
            .attach_shadow(host, ShadowRootMode::Open)
            .expect("shadow root");
        let shadow_style = doc.create_element(LocalName::from("style"), NamespaceId::Html, None);
        doc.append_child(shadow, shadow_style);
        assert!(doc.has_style_elements());
        doc.remove_node(host);
        assert!(!doc.has_style_elements());
    }

    #[test]
    fn detached_contenteditable_and_disabled_fieldset_insert_refresh_descendants() {
        use stylo_dom::ElementState;
        let mut doc = Document::new();
        let body = doc.create_element(LocalName::from("body"), NamespaceId::Html, None);
        doc.append_child(doc.root(), body);

        let editable = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
        doc.append_child(body, editable);
        let detached = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
        let span = doc.create_element(LocalName::from("span"), NamespaceId::Html, None);
        doc.append_child(detached, span);
        assert!(doc
            .element(span)
            .expect("span")
            .state
            .contains(ElementState::READONLY));
        doc.set_attr(
            editable,
            LocalName::from("contenteditable"),
            NamespaceId::None,
            None,
            "true",
        );
        assert!(doc.append_child(editable, detached));
        assert!(doc
            .element(span)
            .expect("span")
            .state
            .contains(ElementState::READWRITE));
        assert!(doc.remove_attr(
            editable,
            &LocalName::from("contenteditable"),
            NamespaceId::None
        ));
        assert!(doc
            .element(span)
            .expect("span")
            .state
            .contains(ElementState::READONLY));

        let detached_editable = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
        let child_span = doc.create_element(LocalName::from("em"), NamespaceId::Html, None);
        doc.append_child(detached_editable, child_span);
        doc.set_attr(
            detached_editable,
            LocalName::from("contenteditable"),
            NamespaceId::None,
            None,
            "true",
        );
        assert!(doc
            .element(child_span)
            .expect("child")
            .state
            .contains(ElementState::READWRITE));

        let fieldset = doc.create_element(LocalName::from("fieldset"), NamespaceId::Html, None);
        doc.append_child(body, fieldset);
        doc.set_attr(
            fieldset,
            LocalName::from("disabled"),
            NamespaceId::None,
            None,
            "",
        );
        let wrapper = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
        let input = doc.create_element(LocalName::from("input"), NamespaceId::Html, None);
        doc.append_child(wrapper, input);
        assert!(doc.append_child(fieldset, wrapper));
        assert!(doc
            .element(input)
            .expect("input")
            .state
            .contains(ElementState::DISABLED));

        let detached_fieldset =
            doc.create_element(LocalName::from("fieldset"), NamespaceId::Html, None);
        let detached_input = doc.create_element(LocalName::from("input"), NamespaceId::Html, None);
        doc.append_child(detached_fieldset, detached_input);
        doc.set_attr(
            detached_fieldset,
            LocalName::from("disabled"),
            NamespaceId::None,
            None,
            "",
        );
        assert!(doc.append_child(body, detached_fieldset));
        assert!(doc
            .element(detached_input)
            .expect("detached input")
            .state
            .contains(ElementState::DISABLED));
    }

    #[test]
    fn runtime_select_and_textarea_updates_refresh_owner_states() {
        use stylo_dom::ElementState;
        let mut doc = Document::new();
        let body = doc.create_element(LocalName::from("body"), NamespaceId::Html, None);
        doc.append_child(doc.root(), body);
        let select = doc.create_element(LocalName::from("select"), NamespaceId::Html, None);
        doc.set_attr(
            select,
            LocalName::from("required"),
            NamespaceId::None,
            None,
            "",
        );
        doc.append_child(body, select);
        assert!(doc
            .element(select)
            .expect("select")
            .state
            .contains(ElementState::INVALID));
        let option = doc.create_element(LocalName::from("option"), NamespaceId::Html, None);
        let text = doc.create_text("a");
        doc.append_child(option, text);
        doc.append_child(select, option);
        let select_state = doc.element(select).expect("select").state;
        assert!(select_state.contains(ElementState::VALID));
        assert!(doc
            .element(option)
            .expect("option")
            .state
            .contains(ElementState::CHECKED));

        let textarea = doc.create_element(LocalName::from("textarea"), NamespaceId::Html, None);
        doc.set_attr(
            textarea,
            LocalName::from("required"),
            NamespaceId::None,
            None,
            "",
        );
        doc.set_attr(
            textarea,
            LocalName::from("placeholder"),
            NamespaceId::None,
            None,
            "p",
        );
        doc.append_child(body, textarea);
        assert!(doc
            .element(textarea)
            .expect("textarea")
            .state
            .contains(ElementState::PLACEHOLDER_SHOWN));
        let content = doc.create_text("hello");
        doc.append_child(textarea, content);
        let textarea_state = doc.element(textarea).expect("textarea").state;
        assert!(textarea_state.contains(ElementState::VALID));
        assert!(!textarea_state.contains(ElementState::PLACEHOLDER_SHOWN));
    }

    #[test]
    fn moving_slot_out_of_shadow_purges_assignments() {
        let mut doc = Document::new();
        let host = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
        doc.append_child(doc.root(), host);
        let shadow = doc
            .attach_shadow(host, ShadowRootMode::Open)
            .expect("shadow root");
        let slot = doc.create_element(LocalName::from("slot"), NamespaceId::Html, None);
        doc.append_child(shadow, slot);
        let child = doc.create_element(LocalName::from("span"), NamespaceId::Html, None);
        doc.append_child(host, child);
        doc.resolve_styles();
        assert_eq!(doc.assigned_slot.get(&child), Some(&slot));
        let elsewhere = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
        doc.append_child(doc.root(), elsewhere);
        assert!(doc.append_child(elsewhere, slot));
        assert!(!doc.assigned_slot.contains_key(&child));
        assert!(!doc.slot_assignments.contains_key(&slot));
    }

    fn test_el(doc: &mut Document, tag: &str) -> NodeId {
        doc.create_element(LocalName::from(tag), NamespaceId::Html, None)
    }

    #[test]
    fn chrome_159_static_prefs_are_enabled() {
        let _ = Document::new();
        let prefs = [
            "layout.css.writing-mode.enabled",
            "layout.css.writing-mode.text-orientation.enabled",
            "layout.css.grid-template-subgrid-value.enabled",
            "layout.css.appearance.enabled",
            "layout.css.appearance-base.enabled",
            "dom.select.customizable_select.enabled",
            "layout.css.text-overflow.enabled",
            "layout.css.zoom.enabled",
            "layout.css.word-break.break-word.enabled",
            "layout.css.background-clip.text.enabled",
            "layout.css.webkit-text-fill-color.enabled",
            "layout.css.at-scope.enabled",
            "layout.css.starting-style-at-rules.enabled",
            "layout.css.style-queries.enabled",
            "layout.css.columns.enabled",
            "layout.css.masking.enabled",
            "layout.css.overscroll-behavior.enabled",
            "layout.css.scroll-behavior.enabled",
            "layout.css.font-size-adjust.enabled",
            "layout.css.text-underline-position.enabled",
            "layout.css.text-decoration-inset.enabled",
            "layout.css.ruby.enabled",
            "layout.css.text-box.enabled",
            "layout.css.scrollbar-styling.enabled",
            "layout.css.forced-color-adjust.enabled",
            "layout.css.math-properties.enabled",
            "layout.css.motion-path.enabled",
            "layout.css.view-transitions.enabled",
            "layout.css.scroll-driven-animations.enabled",
        ];
        for pref in prefs {
            assert!(pref_enabled(pref), "{pref}");
        }
    }

    fn pref_enabled(name: &str) -> bool {
        match name {
            "layout.css.writing-mode.enabled" => {
                stylo_static_prefs::pref!("layout.css.writing-mode.enabled")
            }
            "layout.css.writing-mode.text-orientation.enabled" => {
                stylo_static_prefs::pref!("layout.css.writing-mode.text-orientation.enabled")
            }
            "layout.css.grid-template-subgrid-value.enabled" => {
                stylo_static_prefs::pref!("layout.css.grid-template-subgrid-value.enabled")
            }
            "layout.css.appearance.enabled" => {
                stylo_static_prefs::pref!("layout.css.appearance.enabled")
            }
            "layout.css.appearance-base.enabled" => {
                stylo_static_prefs::pref!("layout.css.appearance-base.enabled")
            }
            "dom.select.customizable_select.enabled" => {
                stylo_static_prefs::pref!("dom.select.customizable_select.enabled")
            }
            "layout.css.text-overflow.enabled" => {
                stylo_static_prefs::pref!("layout.css.text-overflow.enabled")
            }
            "layout.css.zoom.enabled" => stylo_static_prefs::pref!("layout.css.zoom.enabled"),
            "layout.css.word-break.break-word.enabled" => {
                stylo_static_prefs::pref!("layout.css.word-break.break-word.enabled")
            }
            "layout.css.background-clip.text.enabled" => {
                stylo_static_prefs::pref!("layout.css.background-clip.text.enabled")
            }
            "layout.css.webkit-text-fill-color.enabled" => {
                stylo_static_prefs::pref!("layout.css.webkit-text-fill-color.enabled")
            }
            "layout.css.at-scope.enabled" => {
                stylo_static_prefs::pref!("layout.css.at-scope.enabled")
            }
            "layout.css.starting-style-at-rules.enabled" => {
                stylo_static_prefs::pref!("layout.css.starting-style-at-rules.enabled")
            }
            "layout.css.style-queries.enabled" => {
                stylo_static_prefs::pref!("layout.css.style-queries.enabled")
            }
            "layout.css.columns.enabled" => {
                stylo_static_prefs::pref!("layout.css.columns.enabled")
            }
            "layout.css.masking.enabled" => {
                stylo_static_prefs::pref!("layout.css.masking.enabled")
            }
            "layout.css.overscroll-behavior.enabled" => {
                stylo_static_prefs::pref!("layout.css.overscroll-behavior.enabled")
            }
            "layout.css.scroll-behavior.enabled" => {
                stylo_static_prefs::pref!("layout.css.scroll-behavior.enabled")
            }
            "layout.css.font-size-adjust.enabled" => {
                stylo_static_prefs::pref!("layout.css.font-size-adjust.enabled")
            }
            "layout.css.text-underline-position.enabled" => {
                stylo_static_prefs::pref!("layout.css.text-underline-position.enabled")
            }
            "layout.css.text-decoration-inset.enabled" => {
                stylo_static_prefs::pref!("layout.css.text-decoration-inset.enabled")
            }
            "layout.css.ruby.enabled" => stylo_static_prefs::pref!("layout.css.ruby.enabled"),
            "layout.css.text-box.enabled" => {
                stylo_static_prefs::pref!("layout.css.text-box.enabled")
            }
            "layout.css.scrollbar-styling.enabled" => {
                stylo_static_prefs::pref!("layout.css.scrollbar-styling.enabled")
            }
            "layout.css.forced-color-adjust.enabled" => {
                stylo_static_prefs::pref!("layout.css.forced-color-adjust.enabled")
            }
            "layout.css.math-properties.enabled" => {
                stylo_static_prefs::pref!("layout.css.math-properties.enabled")
            }
            "layout.css.motion-path.enabled" => {
                stylo_static_prefs::pref!("layout.css.motion-path.enabled")
            }
            "layout.css.view-transitions.enabled" => {
                stylo_static_prefs::pref!("layout.css.view-transitions.enabled")
            }
            "layout.css.scroll-driven-animations.enabled" => {
                stylo_static_prefs::pref!("layout.css.scroll-driven-animations.enabled")
            }
            other => panic!("unknown pref {other}"),
        }
    }

    #[test]
    fn attribute_change_does_not_restyle_clean_siblings() {
        let mut doc = Document::new();
        let body = test_el(&mut doc, "body");
        let changed = test_el(&mut doc, "div");
        let changed_child = test_el(&mut doc, "span");
        let clean = test_el(&mut doc, "div");
        let clean_child = test_el(&mut doc, "span");
        doc.append_child(doc.root(), body);
        doc.append_child(body, changed);
        doc.append_child(changed, changed_child);
        doc.append_child(body, clean);
        doc.append_child(clean, clean_child);
        doc.add_author_stylesheet("#a.hot { color: red; }");
        doc.resolve_styles();
        doc.clear_style_dirty();
        doc.set_attr(changed, LocalName::from("id"), NamespaceId::None, None, "a");
        doc.set_attr(
            changed,
            LocalName::from("class"),
            NamespaceId::None,
            None,
            "hot",
        );
        let dirty = doc.collect_style_dirty_elements();
        assert!(dirty.contains(&changed));
        assert!(dirty.contains(&changed_child));
        assert!(!dirty.contains(&clean));
        assert!(!dirty.contains(&clean_child));
    }

    #[test]
    fn select_selected_attr_transitions_and_fast_option_append() {
        use crate::stylo_bridge::matches_selector;
        use std::time::Instant;
        let mut doc = Document::from_html(
            "<!doctype html><html><body>\
             <select id=\"s\"><option id=\"a\">a</option>\
             <option id=\"b\">b</option><option id=\"c\">c</option></select>\
             <select id=\"s2\"><option id=\"d\">d</option>\
             <option id=\"e\" selected>e</option></select>\
             </body></html>",
        );
        let find = |doc: &Document, id: &str| {
            doc.query_selector(doc.root(), &format!("#{id}"))
                .expect("selector parses")
                .expect("element exists")
        };
        let select = find(&doc, "s");
        let a = find(&doc, "a");
        let b = find(&doc, "b");
        let c = find(&doc, "c");
        let select2 = find(&doc, "s2");
        let d = find(&doc, "d");
        let e = find(&doc, "e");
        let selected_of = |doc: &Document, select: NodeId| {
            doc.element(select)
                .and_then(|el| el.rare.as_deref())
                .and_then(|rare| rare.selected_option)
        };
        assert_eq!(selected_of(&doc, select), Some(a));
        assert_eq!(matches_selector(&doc, a, ":checked"), Ok(true));
        assert_eq!(selected_of(&doc, select2), Some(e));
        assert!(doc.set_attr(b, LocalName::from("selected"), NamespaceId::None, None, ""));
        assert_eq!(selected_of(&doc, select), Some(b));
        assert_eq!(matches_selector(&doc, a, ":checked"), Ok(false));
        assert_eq!(matches_selector(&doc, b, ":checked"), Ok(true));
        assert_eq!(matches_selector(&doc, c, ":checked"), Ok(false));
        assert!(doc.remove_attr(b, &LocalName::from("selected"), NamespaceId::None));
        assert_eq!(selected_of(&doc, select), Some(a));
        assert_eq!(matches_selector(&doc, a, ":checked"), Ok(true));
        assert_eq!(matches_selector(&doc, b, ":checked"), Ok(false));
        assert!(doc.set_attr(d, LocalName::from("selected"), NamespaceId::None, None, ""));
        assert_eq!(selected_of(&doc, select2), Some(d));
        assert_eq!(matches_selector(&doc, d, ":checked"), Ok(true));
        assert_eq!(matches_selector(&doc, e, ":checked"), Ok(false));

        let mut fast = Document::new();
        let select = test_el(&mut fast, "select");
        fast.append_child(fast.root(), select);
        let mut created = Vec::with_capacity(20_000);
        let started = Instant::now();
        for _ in 0..20_000 {
            created.push(test_el(&mut fast, "option"));
        }
        let create_elapsed = started.elapsed();
        let started = Instant::now();
        let mut first = None;
        for option in created {
            if first.is_none() {
                first = Some(option);
            }
            fast.append_child(select, option);
        }
        let elapsed = started.elapsed();
        assert!(
            elapsed.as_millis() < 500,
            "option append took {elapsed:?} (create {create_elapsed:?})"
        );
        assert_eq!(
            matches_selector(&fast, first.expect("first"), ":checked"),
            Ok(true)
        );
    }

    #[test]
    fn contenteditable_shadow_boundary_and_detach_cleanup() {
        use crate::stylo_bridge::matches_selector;
        let mut doc = Document::new();
        let body = test_el(&mut doc, "body");
        let host = test_el(&mut doc, "div");
        doc.append_child(doc.root(), body);
        doc.append_child(body, host);
        let shadow = doc
            .attach_shadow(host, ShadowRootMode::Open)
            .expect("shadow root");
        let shadow_child = test_el(&mut doc, "span");
        doc.append_child(shadow, shadow_child);
        let light_child = test_el(&mut doc, "span");
        doc.append_child(host, light_child);
        doc.set_attr(
            host,
            LocalName::from("contenteditable"),
            NamespaceId::None,
            None,
            "true",
        );
        assert_eq!(matches_selector(&doc, light_child, ":read-write"), Ok(true));
        assert_eq!(
            matches_selector(&doc, shadow_child, ":read-write"),
            Ok(false)
        );
        let wrapper = test_el(&mut doc, "div");
        let leaf = test_el(&mut doc, "span");
        doc.append_child(host, wrapper);
        doc.append_child(wrapper, leaf);
        assert_eq!(matches_selector(&doc, leaf, ":read-write"), Ok(true));
        doc.detach_node(wrapper);
        assert_eq!(matches_selector(&doc, wrapper, ":read-write"), Ok(false));
        assert_eq!(matches_selector(&doc, leaf, ":read-write"), Ok(false));
        let leaf2 = test_el(&mut doc, "span");
        doc.append_child(host, leaf2);
        assert_eq!(matches_selector(&doc, leaf2, ":read-write"), Ok(true));
        doc.detach_node(leaf2);
        assert_eq!(matches_selector(&doc, leaf2, ":read-write"), Ok(false));
    }

    fn red() -> style::color::AbsoluteColor {
        style::color::AbsoluteColor::srgb_legacy(255, 0, 0, 1.0)
    }

    fn computed_color(doc: &Document, node: NodeId) -> style::color::AbsoluteColor {
        *crate::stylo_bridge::computed_style(doc, node)
            .expect("style")
            .get_color()
    }

    #[test]
    fn option_checked_restyles_previous_option() {
        let mut doc = Document::from_html(
            "<!doctype html><html><body><select id=\"s\">\
             <option id=\"a\">a</option><option id=\"b\">b</option>\
             </select></body></html>",
        );
        doc.add_author_stylesheet("option:checked { color: rgb(255, 0, 0); }");
        doc.resolve_styles();
        let find = |doc: &Document, id: &str| {
            doc.query_selector(doc.root(), &format!("#{id}"))
                .expect("selector parses")
                .expect("element exists")
        };
        let a = find(&doc, "a");
        let b = find(&doc, "b");
        assert_eq!(computed_color(&doc, a), red());
        assert_ne!(computed_color(&doc, b), red());
        doc.set_attr(b, LocalName::from("selected"), NamespaceId::None, None, "");
        doc.resolve_styles();
        assert_ne!(computed_color(&doc, a), red());
        assert_eq!(computed_color(&doc, b), red());
    }

    #[test]
    fn select_valid_plus_sibling_invalidates() {
        let mut doc = Document::from_html(
            "<!doctype html><html><body>\
             <select id=\"s\" required></select><span id=\"t\">t</span>\
             </body></html>",
        );
        doc.add_author_stylesheet(
            "select:valid + span { color: rgb(255, 0, 0); } \
             select:valid option { color: rgb(0, 128, 0); }",
        );
        doc.resolve_styles();
        let find = |doc: &Document, id: &str| {
            doc.query_selector(doc.root(), &format!("#{id}"))
                .expect("selector parses")
                .expect("element exists")
        };
        let select = find(&doc, "s");
        let span = find(&doc, "t");
        assert_ne!(computed_color(&doc, span), red());
        let option = test_el(&mut doc, "option");
        doc.append_child(select, option);
        doc.resolve_styles();
        assert_eq!(computed_color(&doc, span), red());
        assert_eq!(
            computed_color(&doc, option),
            style::color::AbsoluteColor::srgb_legacy(0, 128, 0, 1.0)
        );
    }

    #[test]
    fn disabled_selected_option_stays_selected() {
        use crate::stylo_bridge::matches_selector;
        let mut doc = Document::from_html(
            "<!doctype html><html><body><select id=\"s\">\
             <option id=\"a\">a</option><option id=\"b\" selected>b</option>\
             </select></body></html>",
        );
        let find = |doc: &Document, id: &str| {
            doc.query_selector(doc.root(), &format!("#{id}"))
                .expect("selector parses")
                .expect("element exists")
        };
        let select = find(&doc, "s");
        let a = find(&doc, "a");
        let b = find(&doc, "b");
        let selected_of = |doc: &Document, select: NodeId| {
            doc.element(select)
                .and_then(|el| el.rare.as_deref())
                .and_then(|rare| rare.selected_option)
        };
        assert_eq!(selected_of(&doc, select), Some(b));
        assert!(doc.set_attr(b, LocalName::from("disabled"), NamespaceId::None, None, ""));
        assert_eq!(selected_of(&doc, select), Some(b));
        assert_eq!(matches_selector(&doc, b, ":checked"), Ok(true));
        assert_eq!(matches_selector(&doc, a, ":checked"), Ok(false));

        let parsed = Document::from_html(
            "<!doctype html><html><body><select id=\"s\">\
             <option id=\"a\" disabled selected>a</option><option id=\"b\">b</option>\
             </select></body></html>",
        );
        let select = find(&parsed, "s");
        let a = find(&parsed, "a");
        assert_eq!(selected_of(&parsed, select), Some(a));
        assert_eq!(matches_selector(&parsed, a, ":checked"), Ok(true));
    }

    #[test]
    fn nth_last_child_of_stale_preceding_sibling() {
        let mut doc = Document::new();
        let body = test_el(&mut doc, "body");
        doc.append_child(doc.root(), body);
        let a = test_el(&mut doc, "div");
        let b = test_el(&mut doc, "div");
        doc.set_attr(a, LocalName::from("id"), NamespaceId::None, None, "a");
        doc.set_attr(a, LocalName::from("class"), NamespaceId::None, None, "c");
        doc.set_attr(b, LocalName::from("class"), NamespaceId::None, None, "c");
        doc.append_child(body, a);
        doc.append_child(body, b);
        doc.add_author_stylesheet("#a:nth-last-child(2 of .c) { color: rgb(255, 0, 0); }");
        doc.resolve_styles();
        assert_eq!(computed_color(&doc, a), red());
        doc.set_attr(b, LocalName::from("class"), NamespaceId::None, None, "");
        doc.resolve_styles();
        assert_ne!(computed_color(&doc, a), red());
    }

    #[test]
    fn dir_auto_sibling_restyles_on_descendant_text_change() {
        let mut doc = Document::from_html(
            "<!doctype html><html><body>\
             <div id=\"d\" dir=\"auto\"><span id=\"s\"></span></div>\
             <p id=\"p\">p</p></body></html>",
        );
        doc.add_author_stylesheet("[dir=\"auto\"]:dir(rtl) + p { color: rgb(255, 0, 0); }");
        doc.resolve_styles();
        let find = |doc: &Document, id: &str| {
            doc.query_selector(doc.root(), &format!("#{id}"))
                .expect("selector parses")
                .expect("element exists")
        };
        let s = find(&doc, "s");
        let p = find(&doc, "p");
        assert_ne!(computed_color(&doc, p), red());
        let text = doc.create_text("שלום");
        doc.append_child(s, text);
        doc.resolve_styles();
        assert_eq!(computed_color(&doc, p), red());
    }

    #[test]
    fn unicode_bidi_ua_rules_match_chrome() {
        use style::values::computed::UnicodeBidi;
        let mut doc = Document::from_html(
            "<!doctype html><html><body>\
             <span id=\"invalid\" dir=\"INVALID\">x</span>\
             <span id=\"ltr\" dir=\"LTR\">x</span>\
             <span id=\"rtl\" dir=\"rtl\">x</span>\
             <span id=\"auto\" dir=\"auto\">x</span>\
             <bdo id=\"bdo\" dir=\"rtl\">x</bdo><bdo id=\"bdo_plain\">x</bdo>\
             <div id=\"div\">x</div><bdi id=\"bdi\">x</bdi>\
             <output id=\"output\">x</output>\
             <textarea id=\"ta\" dir=\"auto\">x</textarea>\
             <pre id=\"pre\" dir=\"auto\">x</pre>\
             <input id=\"search\" type=\"search\" dir=\"auto\">\
             <input id=\"tel\" type=\"tel\" dir=\"auto\">\
             <input id=\"url\" type=\"url\" dir=\"auto\">\
             <input id=\"email\" type=\"email\" dir=\"auto\">\
             <input id=\"text\" type=\"text\" dir=\"auto\">\
             </body></html>",
        );
        doc.resolve_styles();
        let find = |doc: &Document, id: &str| {
            doc.query_selector(doc.root(), &format!("#{id}"))
                .expect("selector parses")
                .expect("element exists")
        };
        let bidi = |doc: &Document, id: &str| {
            let node = find(doc, id);
            *crate::stylo_bridge::computed_style(doc, node)
                .expect("style")
                .get_unicode_bidi()
        };
        assert_eq!(bidi(&doc, "invalid"), UnicodeBidi::Normal);
        assert_eq!(bidi(&doc, "ltr"), UnicodeBidi::Isolate);
        assert_eq!(bidi(&doc, "rtl"), UnicodeBidi::Isolate);
        assert_eq!(bidi(&doc, "auto"), UnicodeBidi::Isolate);
        assert_eq!(bidi(&doc, "bdo"), UnicodeBidi::IsolateOverride);
        assert_eq!(bidi(&doc, "bdo_plain"), UnicodeBidi::IsolateOverride);
        assert_eq!(bidi(&doc, "div"), UnicodeBidi::Isolate);
        assert_eq!(bidi(&doc, "bdi"), UnicodeBidi::Isolate);
        assert_eq!(bidi(&doc, "output"), UnicodeBidi::Isolate);
        assert_eq!(bidi(&doc, "ta"), UnicodeBidi::Plaintext);
        assert_eq!(bidi(&doc, "pre"), UnicodeBidi::Plaintext);
        assert_eq!(bidi(&doc, "search"), UnicodeBidi::Plaintext);
        assert_eq!(bidi(&doc, "tel"), UnicodeBidi::Plaintext);
        assert_eq!(bidi(&doc, "url"), UnicodeBidi::Plaintext);
        assert_eq!(bidi(&doc, "email"), UnicodeBidi::Plaintext);
        assert_eq!(bidi(&doc, "text"), UnicodeBidi::Isolate);
    }
}
