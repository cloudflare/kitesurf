// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![deny(unsafe_code)]

//! Wasm32-first DOM storage, HTML/XML parsing, Shadow flat-tree, and Stylo 0.25 bridge.

mod attr_damage;
mod attr_mutation;
mod attr_references;
pub mod arena;
pub mod child_changes;
mod child_lists;
mod clone;
mod connected_styles;
mod css_compat;
mod dirty;
pub mod element;
pub mod flat_tree;
mod forms;
mod fragment_index;
mod fragment_lookup;
mod inherited_state;
mod inner_html;
mod inline_style;
mod interaction;
mod linked_rules;
mod media_flips;
pub mod names;
mod node_alloc;
mod node_free;
pub mod parse;
mod pools;
mod presentational_hints;
pub mod range_pool;
mod recascade;
#[cfg(test)]
mod restyle_reads_tests;
mod imported_sheets;
mod rule_change;
pub mod sand_change;
mod sand_damage;
pub mod sand_access;
pub mod sand_dom;
#[cfg(test)]
mod sand_hint_tests;
pub mod sand_inline;
pub mod sand_media;
pub mod sand_query;
pub mod sand_sheets;
pub mod sand_driver;
mod selector_features;
mod selectors;
pub mod serialize;
mod shadow;
mod shadow_restyle;
mod sheet_sets;
mod sheets;
#[cfg(test)]
mod sheets_sand_tests;
mod simple_query;
mod size_containers;
mod style_device;
#[cfg(test)]
mod style_element_tests;
mod style_elements;
mod style_pass;
mod style_snapshot;
pub mod stylo_bridge;
mod text;
pub mod text_buf;
mod tree_mutation;
pub mod ua_css;
mod url;
#[cfg(test)]
mod url_target_tests;

use std::cell::{Cell, RefCell};
use std::mem::size_of;
use std::num::NonZeroU32;
use std::rc::Rc;
use std::sync::Arc;

use arena::{ChunkedArena, ElementArena, NodeArena};
use element::{
    AttrPool, ElementData, EL_HAS_EXPORTPARTS, EL_HAS_ID, EL_HAS_PART, EL_HAS_PRES_HINTS,
    EL_HAS_STYLE_ATTR, EL_IS_LINK,
};
pub use element::{
    AttrEntry, CaretHint, FormControlState, ImageResourceState, NamespaceId, ReplacedData,
    ShadowRootData, ShadowRootMode, ShadowRootOptions, SvgSnapshot,
};
use fragment_index::FragmentIndex;
use html5ever::{interface::Attribute as HtmlAttribute, QualName};
use markup5ever::{local_name, LocalName, Prefix};
pub use parse::{ParseMode, ParseOptions};
use rule_change::KnownRules;
use rustc_hash::{FxHashMap, FxHashSet};
use servo_arc::Arc as ServoArc;
use style::animation::DocumentAnimationSet;
use style::context::QuirksMode;
use style::data::ElementDataWrapper;
use style::media_queries::MediaList;
use style::selector_parser::PseudoElement;
pub use style::selector_parser::SelectorImpl;
use style::shared_lock::{Locked, SharedRwLock};
use style::stylesheets::{AllowImportRules, DocumentStyleSheet, Origin, Stylesheet, UrlExtraData};
pub use style::stylist::Stylist;
use style::values::computed::{Contain, Perspective, Rotate, Scale, Translate};
use style::values::specified::box_::WillChangeBits;
use stylo_dom::ElementState;
use text_buf::{StringInterner, TextBuffer, TextSpan, TEXT_CHUNK_BYTES};
use ::url::Url;

pub(crate) use forms::{control_disabled_by_ancestor, select_ancestor};
use forms::{input_type_matches, static_element_state};
use fragment_lookup::fragment_names;
use node_free::{
    attr_damage, has_pseudo_rules, has_state_from_children, is_form_control_element,
    is_plain_state_tag, is_slot_attr, is_text_field, is_valid_shadow_host, keep_edits,
    managed_static_state, tag_has_state_work,
};
pub use style_device::init_style_prefs;
#[cfg(test)]
use style_device::media_list_matches;
use style_device::{
    cached_ua_sheets, make_media_data, make_stylo_device, sheet_conditional_rules_need_epoch,
};
use style_elements::is_style_element;

/// Selector list parsed by Sand for DOM queries.
pub type SelectorList = sand::selectors::SelectorList;

thread_local! {
    static LIVE_INPUT_VALUE_IN_STYLE: Cell<bool> = const { Cell::new(false) };
}

#[cfg(test)]
thread_local! {
    pub(crate) static LINK_READS: Cell<usize> = const { Cell::new(0) };
    pub(crate) static SHEET_PARSES: Cell<usize> = const { Cell::new(0) };
    pub(crate) static SAND_SHEET_PARSES: Cell<usize> = const { Cell::new(0) };
    pub(crate) static RULE_SPLITS: Cell<usize> = const { Cell::new(0) };
}

struct LiveInputValueGuard;

impl LiveInputValueGuard {
    fn enter() -> Self {
        LIVE_INPUT_VALUE_IN_STYLE.with(|flag| flag.set(true));
        Self
    }
}

impl Drop for LiveInputValueGuard {
    fn drop(&mut self) {
        LIVE_INPUT_VALUE_IN_STYLE.with(|flag| flag.set(false));
    }
}

const _: () = assert!(size_of::<NodeId>() == 4);
const _: () = assert!(size_of::<Option<NodeId>>() == 4);
const _: () = assert!(size_of::<TreeLinks>() == 24);
const _: () = assert!(ElementArena::<ElementData>::SLOT_BYTES <= 64);
#[cfg(target_pointer_width = "32")]
const _: () = assert!(ElementArena::<ElementData>::SLOT_BYTES <= 40);

/// Growth below which a pool is left alone. A joined text reserves a whole chunk, so a smaller
/// limit would compact a small document on nearly every append.
const MIN_POOL_GROWTH: usize = 4 * TEXT_CHUNK_BYTES;
/// Distinct `@media` conditions whose lists stay shared between sheets.
const MAX_SHARED_MEDIA_LISTS: usize = 512;

/// Sentinel `payload_idx` for nodes without a typed side-arena payload.
pub const NO_PAYLOAD: u32 = u32::MAX;

/// Per-node incremental style and layout dirty bits stored on [`TreeLinks::flags()`].
pub const NODE_STYLE_DIRTY: u8 = 1 << 0;
pub const NODE_STYLE_DESCENDANT_DIRTY: u8 = 1 << 1;
pub const NODE_LAYOUT_DIRTY: u8 = 1 << 2;
pub const NODE_LAYOUT_DESCENDANT_DIRTY: u8 = 1 << 3;
pub const NODE_STYLE_SUBTREE_DIRTY: u8 = 1 << 4;
pub const NODE_HAS_SNAPSHOT: u8 = 1 << 5;
pub const NODE_HANDLED_SNAPSHOT: u8 = 1 << 6;
const NODE_INLINE_TEXT: u8 = 1 << 7;

// Only pure attribute-derived bits travel to a clone; tree/document flags never do.
const CLONE_COPIED_EL_FLAGS: u8 = EL_HAS_STYLE_ATTR
    | EL_HAS_PRES_HINTS
    | EL_HAS_PART
    | EL_HAS_EXPORTPARTS
    | EL_IS_LINK
    | EL_HAS_ID;

const NODE_INDEX_BITS: u32 = 24;
const NODE_INDEX_MASK: u32 = (1 << NODE_INDEX_BITS) - 1;

/// Maximum node slots per document; the top index `NODE_INDEX_MASK` stays reserved for overflow.
pub const MAX_NODES: u32 = NODE_INDEX_MASK;

/// Identifier of a node in a [`Document`].
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct NodeId(NonZeroU32);

impl NodeId {
    /// Node id returned at the node limit; no arena slot backs it, so every lookup fails.
    pub const OVERFLOW: Self = Self(match NonZeroU32::new(u32::MAX) {
        Some(raw) => raw,
        None => NonZeroU32::MIN,
    });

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
/// The 8 data bytes hold first child and payload for containers, or a text span (or up to 7 inline
/// UTF-8 bytes) for text and comment nodes; accessors check the kind so a span is never a child.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TreeLinks {
    pub parent: Option<NodeId>,
    data: [u8; 8],
    pub(crate) prev_sibling_raw: Option<NodeId>,
    pub next_sibling: Option<NodeId>,
    pub kind: NodeKind,
    flags: Cell<u8>,
    pub generation: u8,
    pub(crate) vacant: bool,
}

impl Default for TreeLinks {
    fn default() -> Self {
        Self {
            parent: None,
            data: [0, 0, 0, 0, 0xFF, 0xFF, 0xFF, 0xFF],
            prev_sibling_raw: None,
            next_sibling: None,
            kind: NodeKind::Document,
            flags: Cell::new(0),
            generation: 1,
            vacant: false,
        }
    }
}

impl TreeLinks {
    /// Node dirty and snapshot flags.
    #[inline]
    pub fn flags(&self) -> u8 {
        self.flags.get()
    }

    #[inline]
    pub fn or_flags(&self, bits: u8) {
        self.flags.set(self.flags.get() | bits);
    }

    #[inline]
    pub fn clear_flags(&self, bits: u8) {
        self.flags.set(self.flags.get() & !bits);
    }

    fn data_word(&self, start: usize) -> u32 {
        u32::from_le_bytes([
            self.data[start],
            self.data[start + 1],
            self.data[start + 2],
            self.data[start + 3],
        ])
    }

    fn set_data_word(&mut self, start: usize, value: u32) {
        self.data[start..start + 4].copy_from_slice(&value.to_le_bytes());
    }

    /// First child of a container node; text and comment nodes have none.
    #[inline]
    pub fn first_child(&self) -> Option<NodeId> {
        if self.vacant || matches!(self.kind, NodeKind::Text | NodeKind::Comment) {
            return None;
        }
        NodeId::from_raw(self.data_word(0))
    }

    pub(crate) fn set_first_child(&mut self, child: Option<NodeId>) {
        self.set_data_word(0, child.map_or(0, NodeId::raw));
    }

    /// Typed payload index for container and document metadata nodes; none for text nodes.
    #[inline]
    pub fn payload_idx(&self) -> u32 {
        if self.vacant || matches!(self.kind, NodeKind::Text | NodeKind::Comment) {
            return NO_PAYLOAD;
        }
        self.data_word(4)
    }

    pub(crate) fn set_payload_idx(&mut self, idx: u32) {
        self.set_data_word(4, idx);
    }

    #[inline]
    pub(crate) fn text_span(&self) -> Option<TextSpan> {
        if self.is_inline_text() || !matches!(self.kind, NodeKind::Text | NodeKind::Comment) {
            return None;
        }
        let chunk = u16::from_le_bytes([self.data[0], self.data[1]]);
        let offset = u16::from_le_bytes([self.data[2], self.data[3]]);
        Some(TextSpan {
            chunk,
            offset,
            len: self.data_word(4),
        })
    }

    pub(crate) fn set_text_span(&mut self, span: TextSpan) {
        self.data[0..2].copy_from_slice(&span.chunk.to_le_bytes());
        self.data[2..4].copy_from_slice(&span.offset.to_le_bytes());
        self.data[4..8].copy_from_slice(&span.len.to_le_bytes());
        self.clear_flags(NODE_INLINE_TEXT);
    }

    #[inline]
    pub(crate) fn inline_text(&self) -> Option<&str> {
        if self.flags() & NODE_INLINE_TEXT == 0 {
            return None;
        }
        let len = self.data[7] as usize;
        if len > 7 {
            return None;
        }
        std::str::from_utf8(&self.data[..len]).ok()
    }

    pub(crate) fn set_inline_text(&mut self, text: &str) -> bool {
        let bytes = text.as_bytes();
        if bytes.len() > 7 {
            return false;
        }
        self.data = [0; 8];
        self.data[..bytes.len()].copy_from_slice(bytes);
        self.data[7] = bytes.len() as u8;
        self.or_flags(NODE_INLINE_TEXT);
        true
    }

    pub(crate) fn append_inline_text(&mut self, extra: &str) -> bool {
        if self.flags() & NODE_INLINE_TEXT == 0 {
            return false;
        }
        let old_len = self.data[7] as usize;
        if old_len > 7 {
            return false;
        }
        let bytes = extra.as_bytes();
        let Some(new_len) = old_len.checked_add(bytes.len()) else {
            return false;
        };
        if new_len > 7 {
            return false;
        }
        self.data[old_len..new_len].copy_from_slice(bytes);
        self.data[7] = new_len as u8;
        true
    }

    #[inline]
    pub(crate) fn is_inline_text(&self) -> bool {
        self.flags() & NODE_INLINE_TEXT != 0
    }

    #[inline]
    pub(crate) fn inline_len(&self) -> usize {
        let len = self.data[7] as usize;
        if len <= 7 {
            len
        } else {
            0
        }
    }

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
    /// Whether the node has a pending style snapshot.
    pub const NODE_HAS_SNAPSHOT: u8 = NODE_HAS_SNAPSHOT;
    /// Whether the node's style snapshot was already processed.
    pub const NODE_HANDLED_SNAPSHOT: u8 = NODE_HANDLED_SNAPSHOT;

    /// Create unlinked links for a node of `kind`.
    pub fn new(kind: NodeKind) -> Self {
        Self {
            kind,
            ..Self::default()
        }
    }
}

/// The eager pseudo-elements that get boxes. Their styles live beside the primary style of the
/// element, so a restyle, resource load or paint bound must look at both.
pub const BOX_PSEUDOS: [PseudoElement; 3] = [
    PseudoElement::Before,
    PseudoElement::After,
    PseudoElement::FirstLetter,
];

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

    /// A change of text that leaves every box in place. Anything more makes the next layout build
    /// all boxes of the page again.
    const TEXT: Self = Self::STYLE.union(Self::LAYOUT).union(Self::PAINT);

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

/// A DOM selection anchored at two node/offset boundary points. Offsets in text count UTF-16 code
/// units, as those of a range do, so nobody has to know where one came from.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TextSelection {
    pub anchor: NodeId,
    pub anchor_offset: usize,
    pub focus: NodeId,
    pub focus_offset: usize,
}

/// Natural dimensions of an image, each absent when the image does not define it. Layout fills
/// in a missing one, because the default depends on where the image is used.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct NaturalSize {
    pub width: Option<f32>,
    pub height: Option<f32>,
    pub aspect_ratio: Option<f32>,
}

/// The two ways a URL fragment names an element: any element by its `id`, and an HTML `<a>` by
/// its `name`. Each has an index, so that finding the target never reads the page.
#[derive(Clone, Copy)]
pub(crate) enum FragmentKey {
    Id,
    AnchorName,
}

/// What an attribute update does to one attribute.
#[derive(Clone, Copy)]
enum AttrOp<'a> {
    Set(&'a str),
    Remove { exact_custom: bool },
}

/// Where an inserted child lands among its parent's children.
#[derive(Clone, Copy)]
enum InsertPos {
    /// The parent's last child.
    Tail,
    /// Immediately before this reference node.
    Before(NodeId),
}

/// What a subtree clone keeps beyond the element's own name and attributes.
#[derive(Clone, Copy)]
pub(crate) struct CloneOptions {
    skip_embedded: bool,
    clone_shadow_roots: bool,
}

impl CloneOptions {
    /// DOM `cloneNode(true)`: every node, and no shadow roots.
    pub(crate) const DOM: Self = Self {
        skip_embedded: false,
        clone_shadow_roots: false,
    };
    /// `<selectedcontent>`: the option's content, without embedded elements.
    pub(crate) const SELECTED_CONTENT: Self = Self {
        skip_embedded: true,
        clone_shadow_roots: true,
    };
}

/// Whether a `<selectedcontent>` clone leaves this element out.
fn clone_skips_element(pool: &AttrPool, el: &ElementData) -> bool {
    el.ns().is_html()
        && matches!(
            &**pool.tag_name(el),
            "script" | "frame" | "iframe" | "embed" | "object" | "selectedcontent"
        )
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
    pub iframe_elements: u32,
    pub disabled_container_attr_count: u32,
    /// Whether any element of [`has_state_from_children`] was ever made. Most pages have none.
    pub has_state_from_children: bool,
    pub dirty_controls: FxHashSet<NodeId>,
    pub form_validity_dirty: bool,
    pub form_invalid: FxHashSet<NodeId>,
    /// Controls that match `:invalid` now, connected or not.
    pub invalid_controls: FxHashSet<NodeId>,
    pub has_datalist: bool,
    pub selectedcontent_elements: u32,
    pub has_has_selector: bool,
    pub has_sibling_selector: bool,
    /// Shadow roots with a `+` or a `~` in one of their sheets.
    pub shadow_sibling_roots: FxHashSet<NodeId>,
    pub end_reach: selector_features::EndReach,
    pub child_list_changes: FxHashMap<NodeId, child_lists::ChildListChange>,
    pub last_indexes: FxHashMap<NodeId, child_lists::LastIndex>,
    pub attr_references: attr_references::AttrReferences,
    pub document_selector_flags: Cell<usize>,
    pub fragment_scratch: Option<NodeId>,
    pub node_limit: Option<u32>,
    pub shadow_sheet_features: Vec<(NodeId, Option<NodeId>, bool, bool)>,
    pub has_far_shadow_rules: bool,
    pub has_new_shadow_rules: bool,
    pub focus_node: Option<NodeId>,
    pub hover_node: Option<NodeId>,
    pub active_node: Option<NodeId>,
    pub text_selection: Option<TextSelection>,
    pub caret_hint: Option<(NodeId, usize, CaretHint)>,
    pub changed_fields: FxHashSet<NodeId>,
    pub no_scripting: bool,
    pub base_epoch: u32,
    pub style_text_epoch: u32,
    pub pending_style_elements: Vec<NodeId>,
    pub inline_style_cache: Option<Rc<RefCell<InlineStyleCache>>>,
    /// `<style>` elements whose static media type does not match; they hold an empty sheet.
    pub deferred_media_style_elements: Vec<NodeId>,
    pub linked_stylesheet_urls: FxHashMap<NodeId, String>,
    pub linked_loads: u32,
    pub next_sheet_key: u32,
    pub edited_links: FxHashMap<NodeId, Vec<String>>,
    pub enabled_links: FxHashSet<NodeId>,
    pub preferred_sheet_set: Option<String>,
    pub marker_image_sizes: FxHashMap<String, NaturalSize>,
    pub content_image_sizes: FxHashMap<String, NaturalSize>,
    pub marker_styles: FxHashMap<NodeId, ServoArc<style::properties::ComputedValues>>,
    pub restyled_markers: Vec<(NodeId, Damage)>,
    pub replaced_styles: Vec<(NodeId, style::data::ElementStyles)>,
    pub keeps_replaced_styles: bool,
    /// Every element got its first style in the last pass, which listed none of them.
    pub replaced_all_new: bool,
    /// Whether any style pass has run, so no element has a style before the first one.
    pub styled_once: bool,
    /// The elements whose style attribute was set since the last style resolution, which parses it.
    /// Any other element with the attribute has its declarations.
    pub unparsed_styles: FxHashSet<NodeId>,
    /// The base URL of each inline style that resolves a `url()`, as it was when written.
    pub inline_style_bases: FxHashMap<NodeId, Box<Url>>,
    pub id_index: FragmentIndex,
    pub anchor_name_index: FragmentIndex,
    pub url_fragment_names: Vec<String>,
    pub url_target_node_id: Option<NodeId>,
    pub url_target_dirty: bool,
    pub print_media: bool,
    pub dark_color_scheme: bool,
    pub media_features: MediaFeatures,
    pub terminal_ua: bool,
    /// UA sheets added after construction, such as the terminal UA sheet.
    pub ua_stylesheets: Vec<Arc<str>>,
    pub preserve_damage: bool,
    pub emptied: Option<Emptied>,
    pub child_changes: child_changes::ChildChanges,
    pub replaced_texts: FxHashMap<NodeId, NodeId>,
    pub(crate) size_containers: size_containers::SizeContainers,
    pub background_attachment_changed: bool,
    pub has_unstyled_change: bool,
    pub has_unplaced_change: bool,
    /// Parsed selectors for DOM queries, bounded to a few hundred entries.
    pub(crate) sand_selector_cache: RefCell<FxHashMap<Arc<str>, sand::selectors::SelectorList>>,
    /// Offscreen `content-visibility: auto` containers whose descendants Stylo skips.
    pub style_skipped: FxHashSet<NodeId>,
}

/// Media features that a client can emulate on the document.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MediaFeatures {
    pub reduced_motion: bool,
    pub contrast: sand::dom::PrefersContrast,
    pub forced_colors: bool,
    pub color_gamut: sand::dom::ColorGamut,
}

/// An element that just lost `text`, its only child. Other text in its place would leave the
/// boxes as they are.
#[derive(Clone, Copy)]
pub(crate) struct Emptied {
    parent: NodeId,
    text: NodeId,
}

impl RareDocumentData {
    fn fragment_index(&self, key: FragmentKey) -> &FragmentIndex {
        match key {
            FragmentKey::Id => &self.id_index,
            FragmentKey::AnchorName => &self.anchor_name_index,
        }
    }

    fn fragment_index_mut(&mut self, key: FragmentKey) -> &mut FragmentIndex {
        match key {
            FragmentKey::Id => &mut self.id_index,
            FragmentKey::AnchorName => &mut self.anchor_name_index,
        }
    }

    fn note_fragment_name_change(&mut self, name: &str) {
        self.url_target_dirty |= self.url_fragment_names.iter().any(|own| own == name);
    }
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

/// How a new sheet enters the cascade. A disabled or replaced sheet needs the full restyle.
#[derive(Clone, Copy)]
struct SheetArrival {
    disabled: bool,
    replaced: bool,
}

/// An author stylesheet parsed before it is attached to a document.
#[derive(Clone)]
pub struct PreparsedStylesheet {
    sheet: ServoArc<Stylesheet>,
    css: Arc<str>,
    quirks: QuirksMode,
    media: Option<String>,
    references: attr_references::AttrReferences,
    rule_texts: Option<KnownRules>,
}

/// Parsed inline `<style>` sheets keyed by their text, media and base URL. A streaming parse
/// shares one with the temporary documents that paint a prefix of its HTML.
#[derive(Clone, Default)]
pub struct InlineStyleCache {
    sheets: FxHashMap<(usize, u64, u64), PreparsedStylesheet>,
}

impl InlineStyleCache {
    const MAX_SHEETS: usize = 64;

    fn key(css: &str, media: Option<&str>, base: &Url) -> (usize, u64, u64) {
        use std::hash::{Hash, Hasher};
        let mut fx = rustc_hash::FxHasher::default();
        css.hash(&mut fx);
        media.hash(&mut fx);
        base.as_str().hash(&mut fx);
        let mut sip = std::collections::hash_map::DefaultHasher::new();
        1u8.hash(&mut sip);
        css.hash(&mut sip);
        media.hash(&mut sip);
        base.as_str().hash(&mut sip);
        (css.len(), fx.finish(), sip.finish())
    }

    pub fn len(&self) -> usize {
        self.sheets.len()
    }

    pub fn is_empty(&self) -> bool {
        self.sheets.is_empty()
    }

    fn get(&self, key: &(usize, u64, u64), quirks: QuirksMode) -> Option<PreparsedStylesheet> {
        self.sheets
            .get(key)
            .filter(|sheet| sheet.quirks == quirks)
            .cloned()
    }

    fn insert(&mut self, key: (usize, u64, u64), sheet: PreparsedStylesheet) {
        if self.sheets.len() < Self::MAX_SHEETS {
            self.sheets.insert(key, sheet);
        }
    }
}

/// The conditions an `@import` rule puts around the sheet it brings.
#[derive(Clone, Default)]
pub struct SheetConditions {
    pub media: Vec<String>,
    pub layer: Option<String>,
    pub supports: Option<String>,
}

/// An author stylesheet entry with its owning DOM node and media list.
pub(crate) struct AuthorSheetEntry {
    pub key: u32,
    pub sheet: ServoArc<Stylesheet>,
    pub css: Arc<str>,
    pub base_url: Option<Url>,
    pub owner: Option<NodeId>,
    pub media: Option<String>,
    pub conditions: SheetConditions,
    pub import_parent: Option<u32>,
    pub import_order: u32,
    pub disabled: bool,
    pub has_has_selector: bool,
    pub has_sibling_selector: bool,
    pub rule_texts: Option<KnownRules>,
    pub load: u32,
}

/// A shadow root sheet's text and media, in the order of its owner's `sheet_owners`.
#[derive(Clone)]
pub(crate) struct ShadowSheetEntry {
    pub key: u32,
    pub css: Arc<str>,
    pub media: Option<String>,
    pub conditions: SheetConditions,
    pub import_parent: Option<u32>,
    pub import_order: u32,
}

/// Result of writing an attribute on a node.
/// Tells a missing element, an unchanged write, and an applied change apart.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SetAttrOutcome {
    Missing,
    Unchanged,
    Changed,
}

/// SoA DOM tree, text/string arenas, Shadow DOM slot maps, and Stylo 0.25 stylist.
pub struct Document {
    pub(crate) nodes: NodeArena,
    // Element and shadow slots carry no generation: every access starts from a live node
    // whose generation `links()` checks, and iterators skip vacant slots.
    pub(crate) elements: ElementArena<ElementData>,
    // Stylo's per-element data lives beside `elements`, at the same payload index.
    pub(crate) element_styles: Box<ElementArena<ElementDataWrapper>>,
    /// Whether an SVG element was ever made, attached or not. Pages without one skip SVG walks.
    has_svg_elements: bool,
    pub(crate) shadows: ChunkedArena<ShadowRootData>,
    pub(crate) attr_pool: Box<AttrPool>,
    pub(crate) text_buf: TextBuffer,
    pub(crate) strings: StringInterner,
    /// Whether any shadow root has a dirty slot assignment, so a clean page looks at none.
    pub(crate) slots_dirty: bool,
    pub(crate) slot_assignments: FxHashMap<NodeId, Vec<NodeId>>,
    pub(crate) slotted_handles: FxHashMap<NodeId, Vec<stylo_bridge::WaveNode<'static>>>,
    pub(crate) assigned_slot: FxHashMap<NodeId, NodeId>,
    pub(crate) rare_doc: Option<Box<RareDocumentData>>,
    pub(crate) quirks_mode: QuirksMode,
    pub(crate) is_xml: bool,
    pub(crate) base_url: Box<Url>,
    pub(crate) document_url: Option<Box<Url>>,
    pub(crate) url_extra_data: UrlExtraData,
    pub(crate) shared_lock: SharedRwLock,
    pub(crate) stylist: Box<Stylist>,
    pub(crate) styles: Box<RefCell<crate::sand_driver::SandStyles>>,
    pub(crate) author_stylesheets: Vec<AuthorSheetEntry>,
    /// The text of each shadow root's sheets, in the same order as its `sheet_owners`.
    pub(crate) shadow_sheet_entries: FxHashMap<NodeId, Vec<ShadowSheetEntry>>,
    /// Parsed media lists shared by the `@media` rules of the page, keyed by their text.
    media_lists: RefCell<FxHashMap<Box<str>, ServoArc<Locked<MediaList>>>>,
    pub(crate) stylo_scratch: stylo_bridge::StyleScratchRef,
    pub(crate) viewport: Viewport,
    pub(crate) animations: Box<DocumentAnimationSet>,
    root: NodeId,
    damage: Damage,
    pub(crate) full_restyle_needed: bool,
    pub(crate) style_snapshots: Option<Box<style::selector_parser::SnapshotMap>>,
    style_epoch: u32,
    /// Counts the style changes that layout cannot learn from the styles of the elements.
    layout_style_epoch: u32,
}

#[cfg(target_pointer_width = "32")]
const _: () = assert!(size_of::<Document>() <= 512);

/// Whether every element that shows the text makes the same boxes for it as for any other such
/// text. White space may collapse away, vanish between boxes or be too little for a line.
fn always_makes_box(text: &str) -> bool {
    text.bytes().any(|byte| !byte.is_ascii_whitespace())
}

/// Whether a computed style establishes a containing block for fixed descendants.
fn establishes_fixed_cb(style: &style::properties::ComputedValues) -> bool {
    let effects = style.get_effects();
    let box_style = style.get_box();
    let transform = !box_style.transform.0.is_empty()
        || !matches!(box_style.translate, Translate::None)
        || !matches!(box_style.rotate, Rotate::None)
        || !matches!(box_style.scale, Scale::None);
    let contain = box_style.contain;
    let has_contain = contain.contains(Contain::LAYOUT)
        || contain.contains(Contain::PAINT)
        || contain.contains(Contain::STRICT)
        || contain.contains(Contain::CONTENT);
    let will_change = box_style.will_change.bits.intersects(
        WillChangeBits::TRANSFORM
            | WillChangeBits::PERSPECTIVE
            | WillChangeBits::FIXPOS_CB_NON_SVG
            | WillChangeBits::CONTAIN,
    );
    transform
        || !effects.filter.0.is_empty()
        || !effects.backdrop_filter.0.is_empty()
        || !matches!(box_style.perspective, Perspective::None)
        || has_contain
        || will_change
}

impl Document {
    /// Create a new document with a single root node and default viewport.
    pub fn new() -> Self {
        let base_url = Url::parse("about:blank").expect("static URL must parse");
        Self::with_base_url(base_url, Viewport::default())
    }

    /// Create a new document with an explicit base URL and viewport.
    pub fn with_base_url(base_url: Url, viewport: Viewport) -> Self {
        init_style_prefs();
        let mut nodes = NodeArena::new();
        let root_index = nodes.alloc(TreeLinks::new(NodeKind::Document));
        let root = NodeId::from_index(root_index).unwrap_or(NodeId::OVERFLOW);
        let url_extra_data = UrlExtraData::from(base_url.clone());
        let device = make_stylo_device(
            viewport,
            QuirksMode::NoQuirks,
            false,
            false,
            MediaFeatures::default(),
        );
        let mut stylist = Box::new(Stylist::new(device, QuirksMode::NoQuirks));
        let sheets = cached_ua_sheets();
        let shared_lock = sheets.lock.clone();
        {
            let guard = shared_lock.read();
            stylist.append_stylesheet(DocumentStyleSheet(sheets.base.clone()), &guard);
            stylist.append_stylesheet(DocumentStyleSheet(sheets.scripting.clone()), &guard);
        }
        let rare_doc = RareDocumentData {
            url_fragment_names: fragment_names(&base_url),
            ..RareDocumentData::default()
        };
        Self {
            nodes,
            elements: ElementArena::new(),
            element_styles: Box::new(ElementArena::new()),
            has_svg_elements: false,
            shadows: ChunkedArena::new(),
            attr_pool: Box::new(AttrPool::new()),
            text_buf: TextBuffer::new(),
            strings: StringInterner::new(),
            slots_dirty: false,
            slot_assignments: FxHashMap::default(),
            slotted_handles: FxHashMap::default(),
            assigned_slot: FxHashMap::default(),
            rare_doc: Some(Box::new(rare_doc)),
            quirks_mode: QuirksMode::NoQuirks,
            is_xml: false,
            base_url: Box::new(base_url),
            document_url: None,
            url_extra_data,
            shared_lock,
            stylist,
            author_stylesheets: Vec::new(),
            shadow_sheet_entries: FxHashMap::default(),
            styles: Box::new(RefCell::new(crate::sand_driver::SandStyles::empty())),
            media_lists: RefCell::default(),
            stylo_scratch: stylo_bridge::StyleScratch::new(),
            viewport,
            animations: Box::new(DocumentAnimationSet::default()),
            root,
            damage: Damage::ALL,
            full_restyle_needed: true,
            style_snapshots: None,
            style_epoch: 0,
            layout_style_epoch: 0,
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
        self.note_end_reach(self.selector_features(&arc));
        self.rare_doc_mut().terminal_ua = true;
        self.rare_doc_mut().ua_stylesheets.push(Arc::from(css));
        let guard = self.shared_lock.read();
        self.stylist
            .append_stylesheet(style::stylesheets::DocumentStyleSheet(arc), &guard);
        drop(guard);
        self.full_restyle_needed = true;
        self.note_sand_sheets_changed();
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

    /// Number of node arena slots issued so far.
    #[inline]
    pub fn node_slot_count(&self) -> usize {
        self.nodes.len()
    }

    /// Generation of the occupied node at arena slot `index`, or `None` when vacant.
    #[inline]
    pub fn node_slot_generation(&self, index: u32) -> Option<u8> {
        self.nodes.get(index).map(|links| links.generation)
    }

    /// Return the document quirks mode.
    #[inline]
    pub fn quirks_mode(&self) -> QuirksMode {
        self.quirks_mode
    }

    /// Whether the document is in full quirks mode.
    #[inline]
    pub fn is_quirks_mode(&self) -> bool {
        self.quirks_mode == QuirksMode::Quirks
    }

    /// Whether the terminal user-agent stylesheet was appended.
    #[inline]
    pub fn is_terminal_mode(&self) -> bool {
        self.rare_doc
            .as_deref()
            .is_some_and(|rare| rare.terminal_ua)
    }

    /// Borrow the document's Stylo animation set.
    #[inline]
    pub fn animations(&self) -> &DocumentAnimationSet {
        &self.animations
    }

    /// Whether any animation set still needs timeline ticks.
    pub fn has_active_animations(&self) -> bool {
        let sets = self.animations.sets.read();
        sets.values().any(|state| state.needs_animation_ticks())
    }

    /// Whether the parser ran with scripting enabled for this document.
    #[inline]
    pub fn scripting(&self) -> bool {
        self.rare_doc
            .as_deref()
            .is_none_or(|rare| !rare.no_scripting)
    }

    /// Set the scripting flag and toggle the scripting UA rule.
    pub fn set_scripting(&mut self, scripting: bool) {
        if self.scripting() == scripting {
            return;
        }
        self.rare_doc_mut().no_scripting = !scripting;
        let sheet = DocumentStyleSheet(cached_ua_sheets().scripting.clone());
        let guard = self.shared_lock.read();
        if scripting {
            self.stylist.append_stylesheet(sheet, &guard);
        } else {
            self.stylist.remove_stylesheet(sheet, &guard);
        }
        drop(guard);
        self.full_restyle_needed = true;
        self.note_sand_sheets_changed();
        self.damage
            .insert(Damage::STYLE | Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
    }

    /// Whether the document media type is print.
    #[inline]
    pub fn is_print_media(&self) -> bool {
        self.rare_doc
            .as_deref()
            .is_some_and(|rare| rare.print_media)
    }

    /// Switch between screen and print media, rebuilding the Stylo device.
    pub fn set_media_type(&mut self, print: bool) {
        if self.is_print_media() == print {
            return;
        }
        self.rare_doc_mut().print_media = print;
        self.reparse_deferred_media_styles();
        self.rebuild_device_and_dirty_styles();
        self.note_sand_sheets_changed();
    }

    /// Whether the document prefers a dark color scheme.
    #[inline]
    pub fn is_dark_color_scheme(&self) -> bool {
        self.rare_doc
            .as_deref()
            .is_some_and(|rare| rare.dark_color_scheme)
    }

    /// Switch between light and dark preferred color schemes.
    pub fn set_color_scheme(&mut self, dark: bool) {
        if self.is_dark_color_scheme() == dark {
            return;
        }
        self.rare_doc_mut().dark_color_scheme = dark;
        self.rebuild_device_and_dirty_styles();
        self.note_sand_sheets_changed();
    }

    /// The emulated media features of the document.
    #[inline]
    pub fn media_features(&self) -> MediaFeatures {
        self.rare_doc
            .as_deref()
            .map_or(MediaFeatures::default(), |rare| rare.media_features)
    }

    /// Replace the emulated media features and restyle what their change flips.
    pub fn set_media_features(&mut self, features: MediaFeatures) {
        if self.media_features() == features {
            return;
        }
        self.rare_doc_mut().media_features = features;
        self.rebuild_device_and_dirty_styles();
        self.note_sand_sheets_changed();
    }

    /// Return the base that URLs in the document's own declarations are relative to. A declaration
    /// that a script writes needs it too.
    #[inline]
    pub fn url_extra_data(&self) -> &UrlExtraData {
        &self.url_extra_data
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
        self.rare_doc_mut().preserve_damage = true;
        self.rebuild_device_and_dirty_styles();
    }

    /// Counts the changes that layout cannot learn from the styles of elements, such as a rule for
    /// counter styles or a new viewport. A layout of another epoch builds all boxes again.
    #[inline]
    pub fn style_epoch(&self) -> u32 {
        self.style_epoch
    }

    fn bump_style_epoch(&mut self) {
        self.style_epoch = self.style_epoch.wrapping_add(1);
        self.layout_style_epoch = self.layout_style_epoch.wrapping_add(1);
        self.damage.insert(Damage::STYLE | Damage::LAYOUT);
        self.mark_layout_dirty(self.root);
        // Often no element gets another style from this. The style resolution would then drop the
        // damage and the mark, and the frame would not draw the new boxes.
        self.mark_preserve_damage();
    }

    /// Borrow a node's tree links.
    #[inline]
    pub fn links(&self, node: NodeId) -> Option<&TreeLinks> {
        #[cfg(test)]
        LINK_READS.set(LINK_READS.get() + 1);
        let links = self.nodes.get_raw(node.index())?;
        (links.generation == node.generation() && links.generation != 0).then_some(links)
    }

    /// Return the last child of `parent`, using the first child's circular back-link.
    #[inline]
    pub fn last_child(&self, parent: NodeId) -> Option<NodeId> {
        self.links(parent)?
            .first_child()
            .and_then(|fc| self.links(fc)?.prev_sibling_raw)
    }

    /// Return the previous sibling of `node`, or `None` when it is first or detached.
    #[inline]
    pub fn prev_sibling(&self, node: NodeId) -> Option<NodeId> {
        let links = self.links(node)?;
        let parent = links.parent?;
        if self.links(parent)?.first_child() == Some(node) {
            None
        } else {
            links.prev_sibling_raw
        }
    }

    /// Borrow an element's data by `NodeId` in O(1) via shift+mask arena indexing.
    #[inline]
    pub fn element(&self, node: NodeId) -> Option<&ElementData> {
        let links = self.links(node)?;
        self.elements.get_live(Self::element_payload_of(links)?)
    }

    /// Borrow the element at arena slot `index`, or `None` when it is not an element.
    #[inline]
    pub fn element_at_slot(&self, index: u32) -> Option<&ElementData> {
        let links = self.nodes.get(index)?;
        self.elements.get(Self::element_payload_of(links)?)
    }

    /// Return the tag name of `el` from this document's name table.
    #[inline]
    pub fn tag_name(&self, el: &ElementData) -> &LocalName {
        self.attr_pool.names.name(el.name)
    }

    /// The tag of `node` when it is an HTML element, so callers look it up once.
    #[inline]
    pub fn html_tag(&self, node: NodeId) -> Option<&LocalName> {
        let el = self.element(node)?;
        if !el.ns().is_html() {
            return None;
        }
        Some(self.tag_name(el))
    }

    /// Mutably borrow an element's data by `NodeId`.
    #[inline]
    pub fn element_mut(&mut self, node: NodeId) -> Option<&mut ElementData> {
        let idx = self.element_payload_idx(node)?;
        self.elements.get_mut(idx)
    }

    /// Borrow the Stylo element data stored beside the element at the same slot.
    #[inline]
    pub fn stylo_data(&self, node: NodeId) -> Option<&ElementDataWrapper> {
        self.element_styles.get(self.element_payload_idx(node)?)
    }

    #[inline]
    fn element_payload_idx(&self, node: NodeId) -> Option<u32> {
        Self::element_payload_of(self.links(node)?)
    }

    #[inline]
    fn element_payload_of(links: &TreeLinks) -> Option<u32> {
        let idx = links.payload_idx();
        (links.kind == NodeKind::Element && idx != NO_PAYLOAD).then_some(idx)
    }

    #[inline]
    fn is_html_element(&self, node: NodeId) -> bool {
        self.html_tag(node).is_some()
    }

    #[inline]
    pub fn is_html_tag(&self, node: NodeId, tag: &LocalName) -> bool {
        self.html_tag(node) == Some(tag)
    }

    /// Borrow the flat attribute and class pool for this document.
    #[inline]
    pub fn attr_pool(&self) -> &AttrPool {
        &self.attr_pool
    }

    /// Read an attribute value on an element (HTML / no-namespace fast path).
    #[inline]
    pub fn attr(&self, node: NodeId, local: &LocalName) -> Option<&str> {
        if *local == local_name!("value") && LIVE_INPUT_VALUE_IN_STYLE.with(|flag| flag.get()) {
            if let Some(value) = self.live_dir_auto_input_value(node) {
                return Some(value);
            }
        }
        let el = self.element(node)?;
        el.attr(&self.attr_pool, &self.strings, local)
    }

    fn live_dir_auto_input_value(&self, node: NodeId) -> Option<&str> {
        if self.html_tag(node) != Some(&local_name!("input")) {
            return None;
        }
        if stylo_bridge::dir_state(self, node) != Some(stylo_bridge::DirState::Auto) {
            return None;
        }
        match self.form_control_state(node)? {
            FormControlState::TextInput {
                value,
                value_dirty: true,
                ..
            } => Some(value.as_str()),
            _ => None,
        }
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

    /// Return the accumulated damage flags.
    #[inline]
    pub fn damage(&self) -> Damage {
        if self.emptied().is_some() {
            return Damage::ALL;
        }
        self.damage_with_child_changes()
    }

    /// Record additional damage flags.
    #[inline]
    pub fn mark_damage(&mut self, damage: Damage) {
        if damage
            .contains(Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::COUNTERS | Damage::SLOTS)
        {
            self.mark_preserve_damage();
        }
        self.damage.insert(damage);
    }

    /// Return the accumulated damage flags and reset them to empty.
    #[inline]
    pub fn take_damage(&mut self) -> Damage {
        let taken = self.damage();
        if let Some(rare) = self.rare_doc.as_deref_mut() {
            rare.emptied = None;
            rare.child_changes = child_changes::ChildChanges::default();
        }
        self.damage.clear();
        taken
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

    /// Parse one or more HTML/XHTML UTF-8 slices without concatenating them.
    pub fn parse_html_parts_deferred(
        parts: &[&str],
        base_url: Url,
        viewport: Viewport,
        scripting: bool,
    ) -> Self {
        parse::parse_html_parts_deferred(parts, base_url, viewport, scripting)
    }

    /// Parse an owned HTML/XHTML source, releasing it before styles settle.
    pub fn parse_html_owned_deferred(
        html: String,
        base_url: Url,
        viewport: Viewport,
        scripting: bool,
    ) -> Self {
        parse::parse_html_owned_deferred(html, base_url, viewport, scripting)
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

    /// Whether `node` is connected to the document root.
    #[inline]
    pub fn is_in_document(&self, node: NodeId) -> bool {
        self.is_node_connected(node)
    }

    /// Whether `node` lies under `ancestor`, following shadow roots to their hosts.
    pub fn is_descendant_of(&self, node: NodeId, ancestor: NodeId, include_self: bool) -> bool {
        if include_self && node == ancestor {
            return true;
        }
        let mut current = self.next_parent_or_host(node);
        while let Some(id) = current {
            if id == ancestor {
                return true;
            }
            current = self.next_parent_or_host(id);
        }
        false
    }

    /// Return the light-DOM children of `node` in order.
    pub fn children(&self, node: NodeId) -> Vec<NodeId> {
        let mut out = Vec::new();
        let mut child = self.links(node).and_then(|links| links.first_child());
        while let Some(id) = child {
            out.push(id);
            child = self.links(id).and_then(|links| links.next_sibling);
        }
        out
    }

    /// Return the number of light-DOM children of `node`.
    pub fn child_count(&self, node: NodeId) -> usize {
        let mut count = 0;
        let mut child = self.links(node).and_then(|links| links.first_child());
        while let Some(id) = child {
            count += 1;
            child = self.links(id).and_then(|links| links.next_sibling);
        }
        count
    }

    /// Return the `index`-th light-DOM child of `node`.
    pub fn child_at(&self, node: NodeId, index: usize) -> Option<NodeId> {
        let mut child = self.links(node).and_then(|links| links.first_child());
        let mut current = 0;
        while let Some(id) = child {
            if current == index {
                return Some(id);
            }
            current += 1;
            child = self.links(id).and_then(|links| links.next_sibling);
        }
        None
    }

    /// Whether `node` is an element node.
    #[inline]
    pub fn is_element(&self, node: NodeId) -> bool {
        self.element(node).is_some()
    }

    /// Whether `node` is a text node.
    #[inline]
    pub fn is_text_node(&self, node: NodeId) -> bool {
        self.links(node)
            .is_some_and(|links| links.kind == NodeKind::Text)
    }

    /// Return the shadow root attached to `node`, if any.
    #[inline]
    pub fn attached_shadow_root_id(&self, node: NodeId) -> Option<NodeId> {
        self.element(node).and_then(|el| el.shadow_root())
    }

    /// Iterate over every live node and its tree links.
    pub fn iter_nodes(&self) -> impl Iterator<Item = (NodeId, &TreeLinks)> + '_ {
        let count = self.nodes.len() as u32;
        (0..count).filter_map(move |index| {
            #[cfg(test)]
            LINK_READS.set(LINK_READS.get() + 1);
            let links = self.nodes.get(index)?;
            let id = NodeId::from_parts(index, links.generation)?;
            Some((id, links))
        })
    }

    #[inline]
    pub fn has_svg_elements(&self) -> bool {
        self.has_svg_elements
    }

    /// Return the number of live nodes.
    #[inline]
    pub fn node_count(&self) -> usize {
        self.live_node_count()
    }

    /// Return the pseudo-element node at `index` (0 after, 1 before).
    pub fn pe_by_index(&self, node: NodeId, index: usize) -> Option<NodeId> {
        let rare = self.element(node)?.rare()?;
        match index {
            0 => rare.after_pseudo,
            1 => rare.before_pseudo,
            2 => rare.marker_pseudo,
            _ => None,
        }
    }

    /// Return the `<template>` contents fragment of `node`, if any.
    #[inline]
    pub fn template_contents(&self, node: NodeId) -> Option<NodeId> {
        self.element(node).and_then(|el| el.template_contents())
    }

    /// Return the stored XML prefix for attribute `attr_index` on `node`.
    pub fn attr_prefix(&self, node: NodeId, attr_index: usize) -> Option<&Prefix> {
        if self.attr_pool.prefixes.is_empty() {
            return None;
        }
        let el = self.element(node)?;
        if attr_index >= el.attr_len() as usize {
            return None;
        }
        let slot = el.attr_start.checked_add(u32::try_from(attr_index).ok()?)?;
        self.attr_pool.prefix(slot)
    }

    /// Create an element from a qualified name and parsed attributes.
    pub fn create_element_with_attrs(
        &mut self,
        name: QualName,
        attrs: Vec<HtmlAttribute>,
    ) -> NodeId {
        let ns = NamespaceId::from_markup5ever(&name.ns);
        let id = self.create_element(name.local.clone(), ns, name.prefix.clone());
        if ns == NamespaceId::Custom {
            self.set_element_custom_namespace(id, name.ns.clone());
        }
        for attr in attrs {
            self.set_attribute_by_qname(id, &attr.name, &attr.value);
        }
        id
    }

    #[inline]
    fn links_mut(&mut self, node: NodeId) -> Option<&mut TreeLinks> {
        let links = self.nodes.get_raw_mut(node.index())?;
        (links.generation == node.generation() && links.generation != 0).then_some(links)
    }

    fn set_prev_sibling_raw(&mut self, node: NodeId, prev: Option<NodeId>) {
        if let Some(links) = self.links_mut(node) {
            links.prev_sibling_raw = prev;
        }
    }
}

#[cfg(test)]
thread_local! {
    static FORM_VALIDITY_VISITED_ANCESTORS: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
}

impl Default for Document {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests;
