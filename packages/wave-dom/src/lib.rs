// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![deny(unsafe_code)]

//! Wasm32-first DOM storage, HTML/XML parsing, Shadow flat-tree, and Stylo 0.25 bridge.

mod attr_references;
pub mod arena;
pub mod child_changes;
mod child_lists;
mod css_compat;
pub mod element;
pub mod flat_tree;
mod fragment_index;
mod inline_style;
pub mod sand_change;
mod sand_damage;
pub mod sand_dom;
#[cfg(test)]
mod sand_hint_tests;
pub mod sand_inline;
pub mod sand_query;
pub mod sand_sheets;
pub mod parse;
mod linked_rules;
mod media_flips;
pub mod names;
mod presentational_hints;
pub mod range_pool;
#[cfg(test)]
mod restyle_reads_tests;
mod rule_change;
mod selector_features;
pub mod serialize;
mod shadow_restyle;
mod sheet_sets;
mod simple_query;
mod size_containers;
mod style_snapshot;
#[cfg(test)]
mod style_element_tests;
pub mod stylo_bridge;
pub mod text_buf;
pub mod ua_css;
#[cfg(test)]
mod url_target_tests;

use std::borrow::Cow;
use std::rc::Rc;
use std::cell::{Cell, RefCell};
use std::mem::{size_of, size_of_val};
use std::num::NonZeroU32;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use arena::{ChunkedArena, ElementArena, NodeArena};
use child_changes::RemovedChild;
use cssparser::Parser as CssParser;
pub use element::{
    AttrEntry, CaretHint, FormControlState, ImageResourceState, NamespaceId, ReplacedData,
    ShadowRootData, ShadowRootMode, ShadowRootOptions, SvgSnapshot,
};
use element::{
    AttrPool, AttrSpec, ElementData, EL_CONTENTEDITABLE, EL_HAS_EXPORTPARTS, EL_HAS_ID,
    EL_HAS_PART, EL_HAS_PRES_HINTS, EL_HAS_STYLESHEET, EL_HAS_STYLE_ATTR, EL_IS_LINK,
};
use html5ever::{interface::Attribute as HtmlAttribute, QualName};
use markup5ever::{local_name, LocalName, Namespace, Prefix};
pub use parse::{ParseMode, ParseOptions};
use child_lists::{ChildChange, Neighbors};
use fragment_index::{FragmentIndex, FragmentTable, MAX_SCANNED_CARRIERS};
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use servo_arc::Arc as ServoArc;
use selector_features::SelectorFeatures;
use selectors::matching::ElementSelectorFlags;
use style::animation::DocumentAnimationSet;
use style::computed_value_flags::ComputedValueFlags;
use style::context::QuirksMode;
use style::data::{ElementDataFlags, ElementDataWrapper};
use style::device::Device;
use style::invalidation::element::restyle_hints::RestyleHint;
use style::media_queries::{MediaList, MediaType};
use style::parser::ParserContext;
pub use style::selector_parser::SelectorImpl;
use style::selector_parser::PseudoElement;
use style::shared_lock::{Locked, SharedRwLock, SharedRwLockReadGuard};
use style::stylesheets::{
    AllowImportRules, CounterStyleRule, CssRule, CssRules, DocumentStyleSheet, FontFaceRule,
    MediaRule, Namespaces, Origin, Stylesheet, UrlExtraData,
};
use style::stylist::{CascadeData, LayerOrderedMap};
pub use style::stylist::Stylist;
use style::substitution::AttrTaint;
use style::values::computed::{Contain, Perspective, Rotate, Scale, Translate};
use style::values::specified::box_::WillChangeBits;
use style_traits::{CssWriter, ParsingMode};
use stylo_dom::ElementState;
use rule_change::KnownRules;
use text_buf::{InternedStr, StringInterner, TextBuffer, TextSpan, TEXT_CHUNK_BYTES};
use url::Url;

/// Selector list parsed with this crate's Stylo selector implementation.
pub type SelectorList = selectors::parser::SelectorList<SelectorImpl>;

thread_local! {
    static LIVE_INPUT_VALUE_IN_STYLE: Cell<bool> = const { Cell::new(false) };
}

#[cfg(test)]
thread_local! {
    pub(crate) static LINK_READS: Cell<usize> = const { Cell::new(0) };
    pub(crate) static SHEET_PARSES: Cell<usize> = const { Cell::new(0) };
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
    pub id_index: FragmentIndex,
    pub anchor_name_index: FragmentIndex,
    pub url_fragment_names: Vec<String>,
    pub url_target_node_id: Option<NodeId>,
    pub url_target_dirty: bool,
    pub print_media: bool,
    pub dark_color_scheme: bool,
    pub terminal_ua: bool,
    pub preserve_damage: bool,
    pub emptied: Option<Emptied>,
    pub child_changes: child_changes::ChildChanges,
    pub replaced_texts: FxHashMap<NodeId, NodeId>,
    pub(crate) size_containers: size_containers::SizeContainers,
    pub background_attachment_changed: bool,
    pub has_unstyled_change: bool,
    pub has_unplaced_change: bool,
    /// Parsed selectors for `matches_selector` and `closest`, bounded to a few hundred entries.
    pub selector_cache: RefCell<FxHashMap<Arc<str>, SelectorList>>,
    pub(crate) sand_selector_cache: RefCell<FxHashMap<Arc<str>, sand::selectors::SelectorList>>,
    /// Offscreen `content-visibility: auto` containers whose descendants Stylo skips.
    pub style_skipped: FxHashSet<NodeId>,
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

/// An author stylesheet entry with its owning DOM node and media list.
pub(crate) struct AuthorSheetEntry {
    pub sheet: ServoArc<Stylesheet>,
    pub owner: Option<NodeId>,
    pub media: Option<String>,
    pub disabled: bool,
    pub has_has_selector: bool,
    pub has_sibling_selector: bool,
    pub rule_texts: Option<KnownRules>,
    pub load: u32,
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
    pub(crate) author_stylesheets: Vec<AuthorSheetEntry>,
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

/// Parse a media attribute list against a base, quirks mode and shared lock.
fn parse_media_list_for(
    media: Option<&str>,
    url_extra_data: &UrlExtraData,
    quirks_mode: QuirksMode,
    shared_lock: &SharedRwLock,
) -> ServoArc<Locked<MediaList>> {
    let list = match media {
        Some(css) if !css.trim().is_empty() => {
            let mut parser = CssParser::new(css);
            let mut context = ParserContext::new(
                Origin::Author,
                url_extra_data,
                None,
                ParsingMode::DEFAULT,
                quirks_mode,
                Cow::Owned(Namespaces::default()),
                None,
                None,
                AttrTaint::default(),
            );
            MediaList::parse(&mut context, &mut parser)
        }
        _ => MediaList::empty(),
    };
    ServoArc::new(shared_lock.wrap(list))
}

/// Parse author sheet text under `shared_lock`, counting the parse in tests.
fn parse_sheet_shared(
    source: Arc<str>,
    range: std::ops::Range<usize>,
    url_extra_data: UrlExtraData,
    media: Option<&str>,
    shared_lock: &SharedRwLock,
    quirks: QuirksMode,
) -> ServoArc<Stylesheet> {
    #[cfg(test)]
    SHEET_PARSES.set(SHEET_PARSES.get() + 1);
    let media_list = parse_media_list_for(media, &url_extra_data, quirks, shared_lock);
    let sheet = Stylesheet::from_shared(
        source,
        range,
        url_extra_data,
        Origin::Author,
        media_list,
        shared_lock.clone(),
        None,
        None,
        quirks,
        AllowImportRules::No,
    );
    ServoArc::new(sheet)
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
        let device = make_stylo_device(viewport, QuirksMode::NoQuirks, false, false);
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
            media_lists: RefCell::default(),
            stylo_scratch: stylo_bridge::StyleScratch::new(),
            viewport,
            animations: Box::new(DocumentAnimationSet::default()),
            root,
            damage: Damage::ALL,
            full_restyle_needed: true,
            style_snapshots: None,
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
        self.note_end_reach(self.selector_features(&arc));
        self.rare_doc_mut().terminal_ua = true;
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
    }

    fn rebuild_device_and_dirty_styles(&mut self) {
        let had_settled_styles = self.has_settled_styles();
        let old_viewport_size = self.stylist.device().au_viewport_size();
        let old_color_scheme = self.stylist.device().color_scheme();
        let old_media_data = self.stylist.device().media_data().clone();
        let media_data = make_media_data(
            self.viewport,
            self.quirks_mode,
            self.is_print_media(),
            self.is_dark_color_scheme(),
        );
        let new_color_scheme = media_data.prefers_color_scheme;
        self.stylist.device_mut().set_media_data(media_data);
        let viewport_size_changed = old_viewport_size != self.stylist.device().au_viewport_size();
        let viewport_units_changed =
            viewport_size_changed && self.stylist.device().used_viewport_size();
        let color_scheme_changed = old_color_scheme != new_color_scheme;
        let guard = self.shared_lock.read();
        let origins = {
            let guards = style::shared_lock::StylesheetGuards::same(&guard);
            let origins = self
                .stylist
                .media_features_change_changed_style(&guards, self.stylist.device());
            if !origins.is_empty() {
                self.stylist.force_stylesheet_origins_dirty(origins);
            }
            origins
        };
        let old_device = (!origins.is_empty() || self.has_shadow_roots()).then(|| {
            Device::new(
                self.stylist.device().default_computed_values_arc().clone(),
                Box::new(stylo_bridge::WaveFontMetricsProvider),
                Box::from("Submit"),
                (0x9e37_79b9_7f4a_7c15, 0xbf58_476d_1ce4_e5b9),
                old_media_data,
            )
        });
        let origins_need_epoch = !origins.is_empty()
            && self.origins_need_epoch(
                origins,
                &guard,
                old_device.as_ref().expect("old device for origins"),
                self.stylist.device(),
            );
        let flipped_rules = old_device
            .as_ref()
            .filter(|_| had_settled_styles)
            .and_then(|old_device| self.flipped_rules(origins, &guard, old_device));
        let mut shadow_rules_need_epoch = false;
        if self.has_shadow_roots() {
            let shadow_device = make_stylo_device(
                self.viewport,
                self.quirks_mode,
                self.is_print_media(),
                self.is_dark_color_scheme(),
            );
            let quirks = self.quirks_mode;
            for index in 0..self.shadows.len() as u32 {
                let Some(data) = self.shadows.get_mut(index) else {
                    continue;
                };
                let media_changed = data.author_stylesheets.iter().any(|sheet| {
                    !data.cascade_data.media_feature_affected_matches(
                        sheet,
                        &guard,
                        &shadow_device,
                        quirks,
                    )
                });
                if media_changed {
                    shadow_rules_need_epoch |= old_device.as_ref().is_some_and(|old_device| {
                        data.author_stylesheets.iter().any(|sheet| {
                            sheet_conditional_rules_need_epoch(
                                &sheet.0,
                                &guard,
                                old_device,
                                &shadow_device,
                                quirks,
                            )
                        })
                    });
                    data.author_styles_dirty = true;
                    data.author_stylesheets.force_dirty();
                }
            }
        }
        drop(guard);
        let mut damage = Damage::STYLE | Damage::PAINT;
        if viewport_size_changed {
            damage.insert(Damage::LAYOUT);
        }
        if viewport_units_changed {
            if self
                .stylist
                .get_custom_property_initial_values_flags()
                .intersects(ComputedValueFlags::USES_VIEWPORT_UNITS)
            {
                self.stylist.rebuild_initial_values_for_custom_properties();
            }
            self.invalidate_viewport_unit_styles();
        }
        if let Some(rules) = &flipped_rules {
            self.restyle_flipped(rules);
        }
        if !origins.is_empty() && flipped_rules.is_none() {
            self.full_restyle_needed = true;
        } else if color_scheme_changed {
            self.recascade_styles();
        }
        if origins_need_epoch || shadow_rules_need_epoch {
            self.bump_style_epoch();
        }
        self.damage.insert(damage);
    }

    fn document_element(&self) -> Option<NodeId> {
        let mut current = self
            .links(self.root())
            .and_then(|links| links.first_child());
        while let Some(id) = current {
            let links = self.links(id)?;
            if links.kind == NodeKind::Element {
                return Some(id);
            }
            current = links.next_sibling;
        }
        None
    }

    fn recascade_styles(&mut self) {
        let Some(root) = self.document_element() else {
            return;
        };
        if self
            .stylist
            .get_custom_property_initial_values_flags()
            .intersects(ComputedValueFlags::USES_COLOR_SCHEME)
        {
            self.stylist.rebuild_initial_values_for_custom_properties();
            if let Some(data) = self.stylo_data(root) {
                data.borrow_mut()
                    .hint
                    .insert(RestyleHint::recascade_subtree());
            }
            self.mark_node_dirty(root, true, false);
            return;
        }
        let uses_scheme = |id: NodeId| {
            self.stylo_data(id).is_some_and(|wrapper| {
                let data = wrapper.borrow();
                let style_uses = |style: &style::properties::ComputedValues| {
                    style
                        .flags
                        .intersects(ComputedValueFlags::USES_COLOR_SCHEME)
                };
                data.styles.primary.as_ref().is_some_and(|s| style_uses(s))
                    || data
                        .styles
                        .pseudos
                        .as_array()
                        .iter()
                        .flatten()
                        .any(|s| style_uses(s))
            })
        };
        let mut flagged = Vec::new();
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            if uses_scheme(id) {
                flagged.push(id);
            }
            crate::flat_tree::for_each_flat_child(self, id, |child| stack.push(child));
        }
        for id in flagged {
            if let Some(data) = self.stylo_data(id) {
                data.borrow_mut().hint.insert(RestyleHint::RECASCADE_SELF);
            }
            self.mark_node_dirty(id, true, false);
        }
    }

    fn origins_need_epoch(
        &self,
        origins: style::stylesheets::OriginSet,
        guard: &SharedRwLockReadGuard,
        old_device: &Device,
        new_device: &Device,
    ) -> bool {
        use style::stylesheets::OriginSet;
        if origins.intersects(OriginSet::ORIGIN_AUTHOR | OriginSet::ORIGIN_USER) {
            for entry in &self.author_stylesheets {
                if !entry.disabled
                    && sheet_conditional_rules_need_epoch(
                        &entry.sheet,
                        guard,
                        old_device,
                        new_device,
                        self.quirks_mode,
                    )
                {
                    return true;
                }
            }
        }
        if origins.contains(OriginSet::ORIGIN_USER_AGENT) {
            let sheets = cached_ua_sheets();
            for sheet in [&sheets.base, &sheets.scripting, &sheets.quirks] {
                if sheet_conditional_rules_need_epoch(
                    sheet,
                    guard,
                    old_device,
                    new_device,
                    self.quirks_mode,
                ) {
                    return true;
                }
            }
        }
        false
    }

    fn invalidate_viewport_unit_styles(&mut self) {
        let Some(root) = self.document_element() else {
            return;
        };
        let uses_units = self.stylo_data(root).is_some_and(|data| {
            data.borrow()
                .flags
                .contains(ElementDataFlags::HAS_VIEWPORT_UNIT_DESCENDANT)
        });
        if !uses_units {
            return;
        }
        // Stylo recurses here once per level and has no limit.
        if stylo_bridge::is_too_deep_to_invalidate(self) {
            self.full_restyle_needed = true;
            return;
        }
        let invalidated = stylo_bridge::with_doc(self, |scope| {
            style::invalidation::viewport_units::invalidate(scope.node(root))
        });
        if !invalidated {
            return;
        }
        let marked = |id: NodeId| {
            let has_hint = self.stylo_data(id).is_some_and(|data| {
                data.borrow()
                    .hint
                    .intersects(RestyleHint::RESTYLE_SELF | RestyleHint::RECASCADE_SELF)
            });
            let has_dirty_descendants = self.links(id).is_some_and(|links| {
                links.flags() & (NODE_STYLE_DESCENDANT_DIRTY | NODE_STYLE_SUBTREE_DIRTY) != 0
            });
            (has_hint, has_hint || has_dirty_descendants)
        };
        let mut hinted = Vec::new();
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            let (has_hint, descend) = marked(id);
            if has_hint {
                hinted.push(id);
            }
            if !descend {
                continue;
            }
            crate::flat_tree::for_each_flat_child(self, id, |child| {
                if marked(child).1 {
                    stack.push(child);
                }
            });
        }
        for id in hinted {
            self.mark_node_dirty(id, true, false);
        }
    }

    /// Return the monotonic epoch bumped on connected `<base href>` changes.
    #[inline]
    pub fn base_epoch(&self) -> u32 {
        self.rare_doc.as_deref().map_or(0, |rare| rare.base_epoch)
    }

    /// Return the monotonic epoch bumped on `<style>` text or child changes.
    #[inline]
    pub fn style_text_epoch(&self) -> u32 {
        self.rare_doc
            .as_deref()
            .map_or(0, |rare| rare.style_text_epoch)
    }

    fn bump_base_epoch(&mut self) {
        let rare = self.rare_doc_mut();
        rare.base_epoch = rare.base_epoch.wrapping_add(1);
    }

    fn bump_style_text_epoch(&mut self) {
        let rare = self.rare_doc_mut();
        rare.style_text_epoch = rare.style_text_epoch.wrapping_add(1);
    }

    /// Borrow the Stylo stylist.
    #[inline]
    pub fn stylist(&self) -> &Stylist {
        self.stylist.as_ref()
    }

    /// Return the stored primary computed style for `node`.
    #[inline]
    pub fn primary_styles(
        &self,
        node: NodeId,
    ) -> Option<ServoArc<style::properties::ComputedValues>> {
        stylo_bridge::computed_style(self, node)
    }

    /// Resolve and return the style of an undisplayed element without storing it.
    pub fn resolve_undisplayed_style(
        &self,
        node: NodeId,
    ) -> Option<ServoArc<style::properties::ComputedValues>> {
        stylo_bridge::resolve_undisplayed_style(self, node)
    }

    /// Add a restyle hint to `node` and mark it dirty.
    pub fn set_restyle_hint(
        &mut self,
        node: NodeId,
        hint: style::invalidation::element::restyle_hints::RestyleHint,
    ) {
        let Some(data) = self.stylo_data(node) else {
            return;
        };
        data.borrow_mut().hint.insert(hint);
        self.mark_node_dirty(node, true, true);
        self.mark_style_change_at(node);
        self.damage.insert(Damage::STYLE | Damage::LAYOUT);
    }

    /// Update the document quirks mode and propagate to Stylo.
    pub fn set_quirks_mode(&mut self, mode: QuirksMode) {
        if self.quirks_mode != mode {
            self.settle_style_elements();
            self.quirks_mode = mode;
            self.stylist.set_quirks_mode(mode);
            // The device stays for the life of the document: it knows the size of a root `rem`,
            // which Stylo sets only when the font size of the root changes.
            let media_data = make_media_data(
                self.viewport,
                mode,
                self.is_print_media(),
                self.is_dark_color_scheme(),
            );
            self.stylist.device_mut().set_media_data(media_data);
            let sheet = DocumentStyleSheet(cached_ua_sheets().quirks.clone());
            let guard = self.shared_lock.read();
            if mode == QuirksMode::Quirks {
                self.stylist.append_stylesheet(sheet, &guard);
            } else {
                self.stylist.remove_stylesheet(sheet, &guard);
            }
            drop(guard);
            self.rare_doc_mut().preserve_damage = true;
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
        self.base_url.as_ref()
    }

    /// Return the document's original URL (before any `<base href>`).
    #[inline]
    pub fn document_url(&self) -> &Url {
        self.document_url
            .as_deref()
            .unwrap_or(self.base_url.as_ref())
    }

    /// Update the document base URL and Stylo URL extra data.
    pub fn set_base_url(&mut self, url: Url) {
        self.settle_style_elements();
        if self.document_url.is_none() {
            self.document_url = Some(Box::new(self.base_url.as_ref().clone()));
        }
        self.url_extra_data = UrlExtraData::from(url.clone());
        self.clear_selector_cache();
        *self.base_url = url;
        self.full_restyle_needed = true;
        self.damage
            .insert(Damage::STYLE | Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
        self.sync_url_target();
    }

    /// Navigate to `url` in this document, as a fragment navigation or a history traversal does:
    /// the document URL and the base URL follow it, and so does the element `:target` matches.
    pub fn set_url(&mut self, url: Url) {
        self.rare_doc_mut().url_fragment_names = fragment_names(&url);
        self.set_history_url(url);
        self.sync_url_target();
    }

    /// Take the URL of a pushed or replaced history entry, which is not a navigation: `:target`
    /// stays. Nothing restyles, because a style keeps the URLs it resolved when it was parsed.
    pub fn set_history_url(&mut self, url: Url) {
        self.document_url = Some(Box::new(url));
        self.update_base_url();
    }

    /// Point `:target` at the element named by the document URL fragment.
    pub fn sync_url_target(&mut self) {
        let new_target = self.fragment_target_node();
        let rare = self.rare_doc_mut();
        rare.url_target_dirty = false;
        let old_target = std::mem::replace(&mut rare.url_target_node_id, new_target);
        if old_target == new_target {
            let unchanged = match new_target {
                Some(id) => self
                    .element(id)
                    .is_some_and(|el| el.state().contains(ElementState::URLTARGET)),
                None => true,
            };
            if unchanged {
                return;
            }
        }
        if let Some(old) = old_target {
            self.set_element_state(old, ElementState::URLTARGET, false);
        }
        if let Some(new) = new_target {
            self.set_element_state(new, ElementState::URLTARGET, true);
        }
    }

    /// The fragment as written wins over its percent-decoded form, and in each an id over a name.
    /// `top` comes last and needs no code: it is the start of the page, which is not an element.
    fn fragment_target_node(&self) -> Option<NodeId> {
        let rare = self.rare_doc.as_deref()?;
        rare.url_fragment_names.iter().find_map(|name| {
            self.get_element_by_id(name)
                .or_else(|| self.first_connected_fragment(FragmentKey::AnchorName, name))
        })
    }

    /// A moved subtree changes the target only when it holds an element the fragment names. The
    /// indexes list those, usually none, so the page and the subtree are never searched.
    pub(crate) fn sync_url_target_after_move(&mut self, root: NodeId) {
        if self.holds_fragment_match(root) {
            self.rare_doc_mut().url_target_dirty = true;
        }
        self.sync_url_target_if_dirty();
    }

    fn holds_fragment_match(&self, root: NodeId) -> bool {
        let Some(rare) = self.rare_doc.as_deref() else {
            return false;
        };
        if self.element(root).is_none() {
            return false;
        }
        rare.url_fragment_names.iter().any(|name| {
            [FragmentKey::Id, FragmentKey::AnchorName]
                .into_iter()
                .any(|key| {
                    if rare.fragment_index(key).carriers_bound(name) > MAX_SCANNED_CARRIERS {
                        return true;
                    }
                    let mut found = false;
                    self.for_each_fragment_node(key, name, |node| {
                        found |= self.is_ancestor_or_self(root, node);
                    });
                    found
                })
        })
    }

    /// Recompute the document base URL from the first connected non-inert `<base href>`.
    pub fn refresh_base_url(&mut self) {
        if self.update_base_url() {
            self.full_restyle_needed = true;
            self.damage
                .insert(Damage::STYLE | Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
        }
    }

    fn update_base_url(&mut self) -> bool {
        let original = self
            .document_url
            .as_deref()
            .cloned()
            .unwrap_or_else(|| self.base_url.as_ref().clone());
        let found = self.find_first_base_href_entry();
        let resolved = found
            .as_ref()
            .and_then(|(_, href)| original.join(href).ok())
            .filter(|url| !matches!(url.scheme(), "data" | "javascript"));
        let first_id = found.as_ref().map(|(id, _)| *id);
        let old_first = self.rare_doc.as_ref().and_then(|rare| rare.first_base_href);
        if let Some(rare) = self.rare_doc.as_mut() {
            rare.first_base_href = first_id;
        } else if first_id.is_some() {
            self.rare_doc_mut().first_base_href = first_id;
        }
        let target = resolved.unwrap_or_else(|| original.clone());
        if target == *self.base_url {
            if old_first != first_id {
                self.bump_base_epoch();
            }
            return false;
        }
        if self.document_url.is_none() {
            self.document_url = Some(Box::new(original));
        }
        self.settle_style_elements();
        self.url_extra_data = UrlExtraData::from(target.clone());
        self.clear_selector_cache();
        *self.base_url = target;
        self.bump_base_epoch();
        true
    }

    /// Find the first `<base href>` under `root` that is not in an inert subtree.
    fn find_base_href_inert(&self, root: NodeId, start_inert: bool) -> Option<NodeId> {
        let mut stack = vec![(root, start_inert)];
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
                        && el.ns().is_html()
                        && *self.tag_name(el) == local_name!("base")
                        && el.has_attr(&self.attr_pool, &local_name!("href"))
                    {
                        return Some(id);
                    }
                    if el.ns().is_html() && *self.tag_name(el) == local_name!("template") {
                        continue;
                    }
                    if el.ns().is_svg() {
                        let local: &str = self.tag_name(el);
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

    fn find_first_base_href_entry(&self) -> Option<(NodeId, String)> {
        if !self.has_base_elements() {
            return None;
        }
        let id = self.find_base_href_inert(self.root, false)?;
        let href = self.attr(id, &local_name!("href")).unwrap_or_default();
        Some((id, href.to_owned()))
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
            if let Some(el) = self.element(id).filter(|el| el.ns().is_svg()) {
                let local: &str = self.tag_name(el);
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
            el.ns().is_html()
                && *self.tag_name(el) == local_name!("base")
                && el.has_attr(&self.attr_pool, &local_name!("href"))
        })
    }

    fn subtree_has_base_href(&self, root: NodeId) -> bool {
        if !self.has_base_elements() {
            return false;
        }
        if !self.has_base_href_self(root)
            && self.links(root).is_some_and(|l| l.first_child().is_none())
        {
            return false;
        }
        let start_inert = self.base_context_is_inert(root);
        self.find_base_href_inert(root, start_inert).is_some()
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
            Some(tracked) if tracked == node => {
                self.refresh_base_url();
                // The shim resolves href with the platform's URL parser, which keeps a file: host
                // that ours drops, so baseURI can change while our own base URL stays equal.
                self.bump_base_epoch();
            }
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
        self.damage.insert(Damage::STYLE | Damage::LAYOUT);
        self.mark_layout_dirty(self.root);
        // Often no element gets another style from this. The style resolution would then drop the
        // damage and the mark, and the frame would not draw the new boxes.
        self.mark_preserve_damage();
    }

    /// Node slot budget for this document, clamped to the addressable index space.
    fn node_limit(&self) -> usize {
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

    fn alloc_node(&mut self, links: TreeLinks) -> NodeId {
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
    fn alloc_element_payload(&mut self, data: ElementData) -> u32 {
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
        if !self.can_alloc_node() {
            return NodeId::OVERFLOW;
        }
        let is_base = ns.is_html() && local_name == local_name!("base");
        let is_style = ns.is_html() && local_name == local_name!("style");
        let is_selectedcontent = ns.is_html() && local_name == local_name!("selectedcontent");
        let is_iframe = str::eq_ignore_ascii_case(&local_name, "iframe");
        let is_plain = !ns.is_html() || is_plain_state_tag(&local_name);
        let from_children = ns.is_html() && has_state_from_children(&local_name);
        let name = self.attr_pool.names.key(&local_name, ns);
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
        } else {
            self.refresh_element_state(id);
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

    fn clear_selector_cache(&self) {
        if let Some(rare) = self.rare_doc.as_deref() {
            rare.selector_cache.borrow_mut().clear();
            rare.sand_selector_cache.borrow_mut().clear();
        }
    }

    fn rare_doc_mut(&mut self) -> &mut RareDocumentData {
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

    fn set_node_flags(&self, node: NodeId, bits: u8) {
        if bits == 0 {
            return;
        }
        if let Some(links) = self.links(node) {
            links.or_flags(bits);
        }
    }

    fn is_template_contents(&self, node: NodeId) -> bool {
        self.rare_doc.as_ref().is_some_and(|rare| {
            !rare.template_owners.is_empty() && rare.template_owners.contains_key(&node)
        })
    }

    fn next_parent_or_host(&self, node: NodeId) -> Option<NodeId> {
        let links = self.links(node)?;
        if let Some(parent) = links.parent {
            return Some(parent);
        }
        if links.kind == NodeKind::ShadowRoot {
            return self.shadow_root_data(node).map(|data| data.host);
        }
        None
    }

    fn next_ancestor_for_dirty(&self, node: NodeId) -> Option<NodeId> {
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

    fn mark_attr_dirty(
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
    fn mark_child_list_dirty(&mut self, parent: NodeId) {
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

    fn mark_style_subtree_dirty(&mut self, root: NodeId) {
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
    fn mark_inserted_dirty(&mut self, child: NodeId) {
        self.mark_node_dirty(child, true, true);
        if stylo_bridge::with_computed_style(self, child, |_| ()).is_some() {
            self.mark_style_subtree_dirty(child);
        }
    }

    fn mark_slot_style_path_dirty(&mut self, slot: NodeId) {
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

    fn is_auto_dir_scope(&self, node: NodeId) -> bool {
        let Some(el) = self.element(node) else {
            return false;
        };
        if !el.ns().is_html() {
            return false;
        }
        match stylo_bridge::dir_state(self, node) {
            Some(state) => state == stylo_bridge::DirState::Auto,
            None => &**self.tag_name(el) == "bdi",
        }
    }

    /// Whether a control's descendants take their state from `node` itself.
    fn owns_descendant_state(&self, node: NodeId) -> bool {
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

    fn selector_flags_of(&self, node: NodeId) -> ElementSelectorFlags {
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

    fn apply_restyle_hint(&mut self, node: NodeId, hint: RestyleHint) {
        if let Some(data) = self.stylo_data(node) {
            data.borrow_mut().hint.insert(hint);
        }
        self.mark_node_dirty(node, true, true);
    }

    fn mark_child_list_change(&mut self, parent: NodeId, child: NodeId, change: ChildChange) {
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

    /// Borrow a node's tree links.
    #[inline]
    pub fn links(&self, node: NodeId) -> Option<&TreeLinks> {
        #[cfg(test)]
        LINK_READS.set(LINK_READS.get() + 1);
        let links = self.nodes.get(node.index())?;
        (links.generation == node.generation()).then_some(links)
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
        self.elements.get(self.element_payload_idx(node)?)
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
        let links = self.links(node)?;
        if links.kind != NodeKind::Element || links.payload_idx() == NO_PAYLOAD {
            return None;
        }
        Some(links.payload_idx())
    }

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

    fn shadow_payload_idx(&self, node: NodeId) -> Option<u32> {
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

    fn recompute_selector_features(&mut self) {
        let mut has_has = self
            .author_stylesheets
            .iter()
            .any(|entry| entry.has_has_selector);
        let has_sibling = self
            .author_stylesheets
            .iter()
            .any(|entry| entry.has_sibling_selector);
        if let Some(rare) = self.rare_doc.as_mut() {
            rare.shadow_sibling_roots.clear();
            for &(shadow, _, sheet_has, sheet_sibling) in &rare.shadow_sheet_features {
                has_has |= sheet_has;
                if sheet_sibling {
                    rare.shadow_sibling_roots.insert(shadow);
                }
            }
            rare.has_has_selector = has_has;
            rare.has_sibling_selector = has_sibling;
        } else if has_has || has_sibling {
            let rare = self.rare_doc_mut();
            rare.has_has_selector = has_has;
            rare.has_sibling_selector = has_sibling;
        }
    }

    /// Whether a sheet of a tree has a `+` or a `~`. Those of a shadow tree match only in it.
    fn tree_has_sibling_selector(&self, tree: Option<NodeId>) -> bool {
        let Some(root) = tree else {
            return self.has_sibling_selector();
        };
        let rare = self.rare_doc.as_deref();
        rare.is_some_and(|rare| rare.shadow_sibling_roots.contains(&root))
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

    fn note_attr_references(&mut self, found: attr_references::AttrReferences) {
        if !found.is_empty() {
            self.rare_doc_mut().attr_references.extend(found);
        }
    }

    fn attr_affects_generated_content(
        &self,
        node: NodeId,
        local: &LocalName,
        ns: NamespaceId,
    ) -> bool {
        // A pending sheet may name the attribute too. That needs no answer here: the elements of
        // its rules get new pseudo-element styles and with them new boxes, whatever is written.
        let references = self.rare_doc.as_deref().map(|rare| &rare.attr_references);
        if ns != NamespaceId::None {
            return references.is_some_and(|references| !references.is_empty());
        }
        let tag_listed = match &**local {
            "value" => self.html_tag(node) == Some(&local_name!("li")),
            "start" | "reversed" => self.html_tag(node) == Some(&local_name!("ol")),
            _ => false,
        };
        tag_listed || references.is_some_and(|references| references.may_name(local))
    }

    /// Whether layout reads the attribute itself. No computed style changes along with it, so the
    /// cascade would find nothing to lay out and drop the damage.
    fn attr_changes_boxes(&self, node: NodeId, local: &LocalName, ns: NamespaceId) -> bool {
        let local: &str = local;
        if ns != NamespaceId::None {
            return false;
        }
        if matches!(local, "contenteditable" | "lang") {
            return true;
        }
        if matches!(local, "width" | "height") {
            let is_svg_root = self
                .element(node)
                .is_some_and(|el| el.ns().is_svg() && *self.tag_name(el) == local_name!("svg"));
            if is_svg_root {
                return true;
            }
        }
        let Some(el) = self.element(node).filter(|el| el.ns().is_html()) else {
            return false;
        };
        match &**self.tag_name(el) {
            "details" => local == "open",
            "img" => {
                matches!(local, "src" | "srcset" | "sizes")
                    || (matches!(local, "alt" | "title") && self.image_without_picture(node))
            }
            "td" | "th" => matches!(local, "colspan" | "rowspan"),
            "select" => matches!(local, "size" | "multiple"),
            "optgroup" => local == "label",
            "input" => {
                local == "type" || (matches!(local, "alt" | "value") && self.is_button_input(el))
            }
            "object" => matches!(local, "data" | "type"),
            "canvas" => matches!(local, "width" | "height"),
            "legend" => local == "align",
            _ => false,
        }
    }

    /// An element that is not on the page has no boxes to damage. It gets all of them once it is
    /// put in, whatever its attributes are by then.
    fn mark_attr_damage(&mut self, node: NodeId, damage: Damage, changes_boxes: bool) {
        if !self.is_in_document(node) {
            self.damage.insert(Damage::TEXT);
            return;
        }
        if changes_boxes {
            self.mark_preserve_damage();
        }
        self.damage.insert(damage);
    }

    /// Whether the attribute only changes what a control shows in the box that it has. Frameworks
    /// set `value` again for each letter, which must not cost the page its boxes.
    fn attr_is_shown_text(&self, node: NodeId, local: &LocalName, ns: NamespaceId) -> bool {
        let is_placeholder = *local == local_name!("placeholder");
        if ns != NamespaceId::None || !(is_placeholder || *local == local_name!("value")) {
            return false;
        }
        let Some(el) = self.element(node).filter(|el| el.ns().is_html()) else {
            return false;
        };
        match &**self.tag_name(el) {
            "input" => !self.is_button_input(el),
            "textarea" => is_placeholder,
            _ => false,
        }
    }

    /// Whether no style can depend on such an attribute. A restyle would look at all siblings of
    /// the field and of everything around it, and find nothing.
    fn attr_is_only_shown(&self, node: NodeId, local: &LocalName, ns: NamespaceId) -> bool {
        self.attr_is_shown_text(node, local, ns)
            && !self.attr_affects_generated_content(node, local, ns)
            && !self.styles_read_attr(node, local)
    }

    /// Whether a selector or the last style of `node` reads the attribute. An inline style can do
    /// so with `attr()`, and no sheet tells about that.
    fn styles_read_attr(&self, node: NodeId, local: &LocalName) -> bool {
        let name = style::LocalName::from(&**local);
        let reads = |style: &style::properties::ComputedValues| {
            let names = style.attribute_references.as_ref();
            names.is_some_and(|names| names.contains_key(&name))
        };
        self.has_attribute_selector(local) || self.with_computed_style(node, reads).unwrap_or(true)
    }

    /// Whether an `<input>` is as wide as the label that its attributes give it.
    fn is_button_input(&self, el: &ElementData) -> bool {
        let kind = el.attr(&self.attr_pool, &self.strings, &local_name!("type"));
        kind.is_some_and(|kind| {
            ["button", "image", "reset", "submit"]
                .iter()
                .any(|name| kind.eq_ignore_ascii_case(name))
        })
    }

    /// Whether an attribute only reaches layout through the cascade. A style resolution turns its
    /// change into layout damage when a rule gives it another box.
    fn attr_only_reaches_layout_through_style(local: &LocalName, ns: NamespaceId) -> bool {
        if ns != NamespaceId::None {
            return false;
        }
        let name: &str = local;
        matches!(name, "class" | "id" | "style" | "role")
            || name.starts_with("data-")
            || name.starts_with("aria-")
    }

    /// Layout reads some attributes itself, such as spans and labels, so a restyle without any
    /// effect does not show that it can be left out. These names only reach it through styles.
    fn note_layout_attr_change(&mut self, node: NodeId, local: &LocalName, ns: NamespaceId) {
        if !self.is_in_document(node) {
            return;
        }
        if !Self::attr_only_reaches_layout_through_style(local, ns) {
            self.rare_doc_mut().has_unstyled_change = true;
            self.rare_doc_mut().has_unplaced_change = true;
        }
    }

    /// Whether anything besides styles that layout may read changed since the last layout: text,
    /// children, the state of a control or an attribute.
    pub fn has_unstyled_change(&self) -> bool {
        self.rare_doc
            .as_deref()
            .is_some_and(|rare| rare.has_unstyled_change)
    }

    /// Whether one of these changes is neither a dirty text nor a noted change of a child list.
    /// Then nothing tells layout where it is, and only a pass finds it.
    pub fn has_unplaced_change(&self) -> bool {
        self.rare_doc
            .as_deref()
            .is_some_and(|rare| rare.has_unplaced_change)
    }

    /// Forget the changes that `has_unstyled_change` reports, once a layout has read them.
    pub fn clear_unstyled_change(&mut self) {
        if let Some(rare) = self.rare_doc.as_deref_mut() {
            rare.has_unstyled_change = false;
            rare.has_unplaced_change = false;
        }
    }

    fn image_without_picture(&self, node: NodeId) -> bool {
        let Some(el) = self.element(node).filter(|el| el.ns().is_html()) else {
            return false;
        };
        if *self.tag_name(el) != local_name!("img") {
            return false;
        }
        let src = self.attr(node, &local_name!("src"));
        let srcset = self.attr(node, &local_name!("srcset"));
        let src_empty = src.is_some_and(str::is_empty);
        let no_source = src.is_none() && srcset.is_none();
        match el.replaced() {
            Some(ReplacedData::Image(state)) => {
                if state.failed {
                    return true;
                }
                if state.loaded {
                    return false;
                }
                src_empty
            }
            Some(_) => false,
            None => no_source || src_empty,
        }
    }

    /// Borrow the text slice of a Text or Comment node.
    #[inline]
    pub fn text(&self, node: NodeId) -> Option<&str> {
        let links = self.links(node)?;
        if !matches!(links.kind, NodeKind::Text | NodeKind::Comment) {
            return None;
        }
        if let Some(inline) = links.inline_text() {
            return Some(inline);
        }
        let span = links.text_span()?;
        Some(self.text_buf.get(span))
    }

    /// Byte length of a Text or Comment node's text, without UTF-8 validation.
    pub fn text_len(&self, node: NodeId) -> usize {
        let Some(links) = self.links(node) else {
            return 0;
        };
        if links.is_inline_text() {
            return links.inline_len();
        }
        links.text_span().map_or(0, |span| span.len as usize)
    }

    fn store_text(
        &mut self,
        node: NodeId,
        text: &str,
        old_span: Option<TextSpan>,
        in_place: bool,
    ) -> bool {
        let new_span = if text.len() > 7 {
            Some(match old_span {
                Some(span) => {
                    let overwritten = if in_place {
                        self.text_buf.overwrite_in_place(span, text)
                    } else {
                        None
                    };
                    match overwritten {
                        Some(span) => span,
                        None => self.text_buf.replace(span, text),
                    }
                }
                None => self.text_buf.push(text),
            })
        } else {
            None
        };
        let Some(links) = self.links_mut(node) else {
            return false;
        };
        match new_span {
            Some(span) => links.set_text_span(span),
            None => {
                links.set_inline_text(text);
            }
        }
        true
    }

    /// Replace the text of a Text or Comment node.
    pub fn set_text(&mut self, node: NodeId, text: &str) -> bool {
        let Some(links) = self.links(node).cloned() else {
            return false;
        };
        if !matches!(links.kind, NodeKind::Text | NodeKind::Comment) {
            return false;
        }
        let parent = links.parent;
        let is_comment = links.kind == NodeKind::Comment;
        let old_span = links.text_span();
        let old_text = if let Some(inline) = links.inline_text() {
            inline
        } else if let Some(span) = old_span {
            self.text_buf.get(span)
        } else {
            return false;
        };
        if old_text == text {
            return true;
        }
        let old_is_empty = old_text.is_empty();
        let keeps_boxes = is_comment || (always_makes_box(old_text) && always_makes_box(text));
        let new_is_empty = text.is_empty();
        let in_place = parent.is_none_or(|parent| !is_style_element(self, parent));
        if !self.store_text(node, text, old_span, in_place) {
            return false;
        }
        if old_is_empty == new_is_empty && self.changes_only_a_sheet(node) {
            return true;
        }
        if self.note_field_text(parent, node, old_is_empty != new_is_empty) {
            return true;
        }
        self.keep_damage();
        self.mark_node_dirty(node, true, true);
        self.damage.insert(Damage::TEXT);
        if let Some(parent) = parent {
            if !keeps_boxes {
                self.damage.insert(Damage::CONSTRUCT_BOX);
            }
            let state_changed = self.refresh_element_state(parent);
            if old_is_empty != new_is_empty
                || state_changed
                || self.has_auto_dir_scope_above(parent)
            {
                self.mark_style_change_at(parent);
            } else {
                self.mark_node_dirty(parent, true, false);
            }
            if is_style_element(self, parent) {
                self.update_style_element(parent);
            }
        }
        true
    }

    /// Append text to an existing text node in place when it sits at the chunk tail.
    pub fn append_text_in_place(&mut self, node: NodeId, extra: &str) -> bool {
        let Some(links) = self.links(node).cloned() else {
            return false;
        };
        if links.kind != NodeKind::Text {
            return false;
        }
        let parent = links.parent;
        let old_span = links.text_span();
        let (old_is_empty, keeps_boxes) = if let Some(inline) = links.inline_text() {
            (inline.is_empty(), always_makes_box(inline))
        } else if let Some(span) = old_span {
            let old_text = self.text_buf.get(span);
            (old_text.is_empty(), always_makes_box(old_text))
        } else {
            return false;
        };
        let new_is_empty = if let Some(span) = old_span {
            let new_span = self.text_buf.append_in_place(span, extra);
            if let Some(links) = self.links_mut(node) {
                links.set_text_span(new_span);
            }
            self.text_buf.get(new_span).is_empty()
        } else {
            let old_text = links.inline_text().unwrap_or("");
            let new_is_empty = old_is_empty && extra.is_empty();
            let appended_inline = self
                .links_mut(node)
                .is_some_and(|links| links.append_inline_text(extra));
            if !appended_inline {
                let mut combined = String::with_capacity(old_text.len() + extra.len());
                combined.push_str(old_text);
                combined.push_str(extra);
                let span = self.text_buf.push(&combined);
                if let Some(links) = self.links_mut(node) {
                    links.set_text_span(span);
                }
            }
            new_is_empty
        };
        if old_is_empty == new_is_empty && self.changes_only_a_sheet(node) {
            return true;
        }
        if self.note_field_text(parent, node, old_is_empty != new_is_empty) {
            return true;
        }
        self.keep_damage();
        self.mark_node_dirty(node, true, true);
        self.damage.insert(Damage::TEXT);
        if let Some(parent) = parent {
            if !keeps_boxes {
                self.damage.insert(Damage::CONSTRUCT_BOX);
            }
            let state_changed = self.refresh_element_state(parent);
            if old_is_empty != new_is_empty
                || state_changed
                || self.has_auto_dir_scope_above(parent)
            {
                self.mark_style_change_at(parent);
            } else {
                self.mark_node_dirty(parent, true, false);
            }
            if is_style_element(self, parent) {
                self.update_style_element(parent);
            }
        }
        true
    }

    /// Note the new text of a `<style>` as a change of its sheet and nothing else. That is wrong
    /// if the page shows the element, or if it became empty or stopped, which selectors can see.
    fn changes_only_a_sheet(&mut self, text: NodeId) -> bool {
        let parent = self.links(text).and_then(|links| links.parent);
        let Some(style) = parent.filter(|&parent| is_style_element(self, parent)) else {
            return false;
        };
        if !self.is_hidden(style) {
            return false;
        }
        self.update_style_element(style);
        true
    }

    /// Whether the nearest element with a style, from `node` upwards, has `display: none`. What is
    /// inside such an element has no style of its own.
    fn is_hidden(&self, node: NodeId) -> bool {
        let parent = |&id: &NodeId| self.links(id)?.parent;
        let is_none = |style: &style::properties::ComputedValues| style.get_box().display.is_none();
        std::iter::successors(Some(node), parent)
            .find_map(|id| self.with_computed_style(id, is_none))
            .unwrap_or(false)
    }

    pub(crate) fn append_fresh_text_in_place(&mut self, node: NodeId, extra: &str) -> bool {
        let Some(links) = self.links(node).cloned() else {
            return false;
        };
        if links.kind != NodeKind::Text {
            return false;
        }
        if let Some(span) = links.text_span() {
            let new_span = self.text_buf.append_in_place(span, extra);
            if let Some(links) = self.links_mut(node) {
                links.set_text_span(new_span);
            }
        } else {
            let old_text = links.inline_text().unwrap_or("");
            let appended_inline = self
                .links_mut(node)
                .is_some_and(|links| links.append_inline_text(extra));
            if !appended_inline {
                let mut combined = String::with_capacity(old_text.len() + extra.len());
                combined.push_str(old_text);
                combined.push_str(extra);
                let span = self.text_buf.push(&combined);
                if let Some(links) = self.links_mut(node) {
                    links.set_text_span(span);
                }
            }
        }
        if let Some(parent) = self.links(node).and_then(|links| links.parent) {
            self.mark_control_dirty_for_parent(parent);
            if is_style_element(self, parent) {
                self.bump_style_text_epoch();
            }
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
        self.set_attr_inner(node, local, ns, prefix, None, value) != SetAttrOutcome::Missing
    }

    /// Set an attribute with an exact custom XML namespace.
    pub fn set_attr_with_custom_ns(
        &mut self,
        node: NodeId,
        local: LocalName,
        ns: NamespaceId,
        prefix: Option<Prefix>,
        custom_ns: Option<&Namespace>,
        value: &str,
    ) -> bool {
        self.set_attr_inner(node, local, ns, prefix, custom_ns, value) != SetAttrOutcome::Missing
    }

    pub fn set_attr_outcome(
        &mut self,
        node: NodeId,
        local: LocalName,
        ns: NamespaceId,
        prefix: Option<Prefix>,
        custom_ns: Option<&Namespace>,
        value: &str,
    ) -> SetAttrOutcome {
        let is_style = ns == NamespaceId::None && local == local_name!("style");
        let outcome = self.set_attr_inner(node, local, ns, prefix, custom_ns, value);
        if outcome == SetAttrOutcome::Changed && is_style {
            self.flush_pending_inline_style(node);
        }
        outcome
    }

    pub fn set_attribute_by_qname_outcome(
        &mut self,
        node: NodeId,
        name: &QualName,
        value: &str,
    ) -> SetAttrOutcome {
        let ns = NamespaceId::from_markup5ever(&name.ns);
        let custom = (ns == NamespaceId::Custom).then_some(&name.ns);
        self.set_attr_outcome(
            node,
            name.local.clone(),
            ns,
            name.prefix.clone(),
            custom,
            value,
        )
    }

    /// Set an attribute from a qualified name and string value.
    pub fn set_attribute_by_qname(&mut self, node: NodeId, name: &QualName, value: &str) -> bool {
        self.set_attribute_by_qname_outcome(node, name, value) != SetAttrOutcome::Missing
    }

    /// Parse a pending inline `style` attribute on `node`, if any.
    pub(crate) fn flush_pending_inline_style(&mut self, node: NodeId) {
        stylo_bridge::flush_pending_inline_style(self, node);
    }

    /// Record that the style pass saw these elements as size containers.
    /// Consume whether any element's fixed background attachment presence changed.
    pub fn take_background_attachment_changed(&mut self) -> bool {
        self.rare_doc
            .as_deref_mut()
            .is_some_and(|rare| std::mem::take(&mut rare.background_attachment_changed))
    }

    pub(crate) fn set_background_attachment_changed(&mut self, changed: bool) {
        if changed {
            self.rare_doc_mut().background_attachment_changed = true;
        }
    }

    pub(crate) fn take_preserve_damage(&mut self) -> bool {
        self.rare_doc
            .as_deref_mut()
            .is_some_and(|rare| std::mem::take(&mut rare.preserve_damage))
    }

    /// When layout is deferred, the next cascade's style diff cannot tell which boxes
    /// were still waiting for construction or layout after the previous cascade.
    pub fn mark_preserve_damage(&mut self) {
        self.keep_damage();
        self.rare_doc_mut().has_unplaced_change = true;
    }

    /// The same for damage of a change that layout finds by itself, such as an edited text, and
    /// for damage that was there before.
    pub fn keep_damage(&mut self) {
        let rare = self.rare_doc_mut();
        rare.preserve_damage = true;
        rare.has_unstyled_change = true;
    }

    /// Take the damage of styles out, if a layout has nothing else to do but maybe to paint.
    /// Returns whether it did. New children and an emptied element count as something else.
    pub fn take_lone_style_damage(&mut self) -> bool {
        let mut others = self.damage();
        others.remove(Damage::PAINT);
        let is_alone = others == Damage::STYLE;
        if is_alone {
            self.damage.remove(Damage::STYLE);
        }
        is_alone
    }

    /// Put back damage that was taken or refined. It is no new change.
    pub fn restore_damage(&mut self, damage: Damage) {
        if damage
            .contains(Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::COUNTERS | Damage::SLOTS)
        {
            self.keep_damage();
        }
        self.damage.insert(damage);
    }

    fn sync_url_target_if_dirty(&mut self) {
        if !self
            .rare_doc
            .as_deref()
            .is_some_and(|rare| rare.url_target_dirty)
        {
            return;
        }
        if self.rare_doc.as_deref().is_some_and(|rare| {
            rare.url_fragment_names.iter().any(|name| {
                let bound = |key| rare.fragment_index(key).carriers_bound(name);
                bound(FragmentKey::Id) > MAX_SCANNED_CARRIERS
                    || bound(FragmentKey::AnchorName) > MAX_SCANNED_CARRIERS
            })
        }) {
            return;
        }
        self.sync_url_target();
    }

    /// Remove an attribute identified by a qualified name.
    pub fn clear_attribute_by_qname(&mut self, node: NodeId, name: &QualName) -> bool {
        let ns = NamespaceId::from_markup5ever(&name.ns);
        let exact_custom = ns == NamespaceId::Custom;
        let custom_ns = exact_custom.then_some(&name.ns);
        self.mutate_attr(
            node,
            &name.local,
            ns,
            None,
            custom_ns,
            AttrOp::Remove { exact_custom },
        ) == SetAttrOutcome::Changed
    }

    fn set_attr_inner(
        &mut self,
        node: NodeId,
        local: LocalName,
        ns: NamespaceId,
        prefix: Option<Prefix>,
        custom_ns: Option<&Namespace>,
        value: &str,
    ) -> SetAttrOutcome {
        self.mutate_attr(node, &local, ns, prefix, custom_ns, AttrOp::Set(value))
    }

    /// True when `node`'s payload already carries this exact attribute value.
    fn attr_value_unchanged(
        &self,
        idx: u32,
        local: &LocalName,
        ns: NamespaceId,
        prefix: Option<&Prefix>,
        custom_ns: Option<&Namespace>,
        value: &str,
    ) -> bool {
        let Some(el) = self.elements.get(idx) else {
            return false;
        };
        let start = el.attr_start as usize;
        let len = el.attr_len() as usize;
        for rel in 0..len {
            let slot = (start + rel) as u32;
            let attr = &self.attr_pool.attrs[start + rel];
            if self.attr_pool.names.name(attr.name) != local || attr.name.ns() != ns {
                continue;
            }
            if ns == NamespaceId::Custom && self.attr_pool.custom_attr_ns(slot) != custom_ns {
                continue;
            }
            let same_prefix = if self.attr_pool.prefixes.is_empty() {
                prefix.is_none()
            } else {
                self.attr_pool.prefixes.get(&slot) == prefix
            };
            return same_prefix && self.strings.get(attr.value) == value;
        }
        false
    }

    /// Set or remove one attribute and sync every piece of derived element state.
    fn mutate_attr(
        &mut self,
        node: NodeId,
        local: &LocalName,
        ns: NamespaceId,
        prefix: Option<Prefix>,
        custom_ns: Option<&Namespace>,
        op: AttrOp<'_>,
    ) -> SetAttrOutcome {
        let Some(idx) = self.element_payload_idx(node) else {
            return SetAttrOutcome::Missing;
        };
        if let AttrOp::Set(value) = op {
            let is_style = ns == NamespaceId::None && local == &local_name!("style");
            if !is_style
                && self.attr_value_unchanged(idx, local, ns, prefix.as_ref(), custom_ns, value)
            {
                return SetAttrOutcome::Unchanged;
            }
        }
        let added = matches!(op, AttrOp::Set(_));
        let new_value = match op {
            AttrOp::Set(value) => Some(value),
            AttrOp::Remove { .. } => None,
        };
        let exact_custom = match op {
            AttrOp::Set(_) => ns == NamespaceId::Custom,
            AttrOp::Remove { exact_custom } => exact_custom,
        };
        let fragment_key = self.fragment_key(node, local, ns);
        let old_name =
            fragment_key.and_then(|_| self.attr_value_id(idx, local, ns, custom_ns, exact_custom));
        let had_attr = self
            .elements
            .get(idx)
            .is_some_and(|el| el.has_attr(&self.attr_pool, local));
        let tag = self.html_tag(node);
        let is_html = tag.is_some();
        // A link that gets the value it has keeps its sheet: its load handler may set rel again.
        let is_link_attr = ns == NamespaceId::None
            && matches!(&**local, "href" | "rel" | "disabled")
            && tag == Some(&local_name!("link"));
        let changes_sheet = is_link_attr && self.attr(node, local) != new_value;
        let is_contenteditable =
            ns == NamespaceId::None && local == &local_name!("contenteditable");
        let is_dir = ns == NamespaceId::None && local == &local_name!("dir");
        let is_disabled_container = ns == NamespaceId::None
            && local == &local_name!("disabled")
            && (tag == Some(&local_name!("fieldset")) || tag == Some(&local_name!("optgroup")));
        let is_base_href = ns == NamespaceId::None
            && local == &local_name!("href")
            && tag == Some(&local_name!("base"));
        let is_option_selected = ns == NamespaceId::None
            && local == &local_name!("selected")
            && tag == Some(&local_name!("option"));
        let affects_slots = is_slot_attr(local, ns);
        let affects_generated_content = self.attr_affects_generated_content(node, local, ns);
        let updates_style_sheet = ns == NamespaceId::None
            && (local == &local_name!("media") || local == &local_name!("type"));
        let is_shown_text = self.attr_is_shown_text(node, local, ns);
        let style_only = Self::attr_only_reaches_layout_through_style(local, ns);
        let is_in_doc = self.is_in_document_fast(node);
        let is_only_shown = self.attr_is_only_shown(node, local, ns);
        let precise = is_only_shown
            || !is_in_doc
            || self.full_restyle_needed
            || self.snapshot_before_attribute_change(
                node,
                local,
                ns,
                custom_ns,
                exact_custom,
                new_value,
            );
        let is_style = ns == NamespaceId::None && local == &local_name!("style");
        if is_style {
            if added {
                self.rare_doc_mut().unparsed_styles.insert(node);
            } else if let Some(rare) = self.rare_doc.as_deref_mut() {
                rare.unparsed_styles.remove(&node);
            }
        }
        let removed_value = if added {
            None
        } else {
            self.attr_value_id(idx, local, ns, custom_ns, exact_custom)
        };
        let changed = {
            let Some(el) = self.elements.get_mut(idx) else {
                return SetAttrOutcome::Missing;
            };
            if is_style {
                el.set_inline_style(None);
            }
            match op {
                AttrOp::Set(value) => {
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
                    true
                }
                AttrOp::Remove { exact_custom } => {
                    if exact_custom {
                        el.remove_attr_with_custom_ns(&mut self.attr_pool, local, ns, custom_ns)
                    } else {
                        el.remove_attr(&mut self.attr_pool, local, ns)
                    }
                }
            }
        };
        if !changed {
            return SetAttrOutcome::Unchanged;
        }
        if let Some(value) = removed_value {
            // Forget the removed value's deferred text once nothing else holds it.
            let still_held = self
                .elements
                .get(idx)
                .is_some_and(|el| el.attrs(&self.attr_pool).iter().any(|a| a.value == value));
            if !still_held {
                self.strings.forget_deferred(value);
            }
        }
        self.note_form_validity_attr(node, local, ns);
        if is_only_shown {
            self.follow_attributes(node);
            self.note_field_change(node);
            self.compact_grown_attr_pools();
            return SetAttrOutcome::Changed;
        }
        if is_contenteditable && is_html && added != had_attr {
            let rare = self.rare_doc_mut();
            rare.contenteditable_attr_count = if added {
                rare.contenteditable_attr_count.saturating_add(1)
            } else {
                rare.contenteditable_attr_count.saturating_sub(1)
            };
        }
        if is_disabled_container && added != had_attr {
            let rare = self.rare_doc_mut();
            rare.disabled_container_attr_count = if added {
                rare.disabled_container_attr_count.saturating_add(1)
            } else {
                rare.disabled_container_attr_count.saturating_sub(1)
            };
        }
        if is_shown_text || local == &local_name!("type") {
            self.follow_attributes(node);
        }
        self.refresh_element_state(node);
        self.mark_attr_dirty(
            node,
            is_in_doc,
            !is_shown_text && !style_only,
            precise,
            is_dir,
        );
        if is_option_selected {
            if added {
                if !had_attr {
                    self.select_on_option_selected_added(node);
                }
            } else {
                self.select_on_option_selected_removed(node);
            }
        } else {
            self.handle_attr_descendant_state_refresh(node, local, ns);
        }
        if affects_slots {
            self.mark_slots_dirty_for_attr(node);
        }
        if is_base_href {
            self.maybe_refresh_base_after_href_change(node);
        }
        if is_shown_text && !affects_generated_content {
            self.damage.insert(Damage::STYLE);
        } else if !is_in_doc {
            self.damage.insert(Damage::TEXT);
        } else {
            let changes_boxes =
                affects_generated_content || self.attr_changes_boxes(node, local, ns);
            let mut damage = attr_damage(affects_slots, affects_generated_content);
            if style_only && !affects_generated_content {
                damage.remove(Damage::CONSTRUCT_BOX | Damage::LAYOUT);
            }
            self.mark_attr_damage(node, damage, changes_boxes);
            self.note_layout_attr_change(node, local, ns);
        }
        if updates_style_sheet && is_style_element(self, node) {
            self.update_style_element(node);
        }
        if let Some(key) = fragment_key {
            if let Some(old) = old_name {
                self.index_remove_interned_name(key, node, old);
            }
            if let Some(value) = new_value {
                self.index_add_name(key, node, value);
            }
        }
        if changes_sheet {
            if let Some(rare) = self.rare_doc.as_mut() {
                rare.linked_stylesheet_urls.remove(&node);
            }
        }
        self.sync_url_target_if_dirty();
        self.compact_grown_attr_pools();
        SetAttrOutcome::Changed
    }

    /// The interned value of the attribute an update is about to remove, so its
    /// deferred text can be forgotten once no other attribute holds it.
    fn attr_value_id(
        &self,
        idx: u32,
        local: &LocalName,
        ns: NamespaceId,
        custom_ns: Option<&Namespace>,
        exact_custom: bool,
    ) -> Option<InternedStr> {
        let el = self.elements.get(idx)?;
        let start = el.attr_start as usize;
        let len = el.attr_len() as usize;
        (0..len).find_map(|rel| {
            let slot = (start + rel) as u32;
            let attr = &self.attr_pool.attrs[start + rel];
            if self.attr_pool.names.name(attr.name) != local || attr.name.ns() != ns {
                return None;
            }
            if exact_custom
                && ns == NamespaceId::Custom
                && self.attr_pool.custom_attr_ns(slot) != custom_ns
            {
                return None;
            }
            Some(attr.value)
        })
    }

    /// Remove an attribute from an element and sync derived element state.
    pub fn remove_attr(&mut self, node: NodeId, local: &LocalName, ns: NamespaceId) -> bool {
        self.mutate_attr(
            node,
            local,
            ns,
            None,
            None,
            AttrOp::Remove {
                exact_custom: false,
            },
        ) == SetAttrOutcome::Changed
    }

    /// Whether any stylesheet rule depends on the given element state bits.
    fn style_depends_on_state(&self, state: ElementState) -> bool {
        if self.stylist.iter_origins().any(|(data, _)| {
            data.has_state_dependency(state) || data.has_nth_of_state_dependency(state)
        }) {
            return true;
        }
        let count = self.shadows.len() as u32;
        for index in 0..count {
            let Some(data) = self.shadows.get(index) else {
                continue;
            };
            if data.cascade_data.has_state_dependency(state)
                || data.cascade_data.has_nth_of_state_dependency(state)
            {
                return true;
            }
        }
        false
    }

    /// Set or clear dynamic element state bits used by pseudo-class matching.
    pub fn set_element_state(&mut self, node: NodeId, state: ElementState, enabled: bool) -> bool {
        if self.element(node).is_none() {
            return false;
        }
        let depends = self.style_depends_on_state(state);
        let state_changed = self
            .element(node)
            .is_some_and(|el| el.state().contains(state) != enabled);
        let precise = depends && (!state_changed || self.snapshot_before_change(node, None));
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
        let mut current = el.state();
        if enabled {
            current.insert(state);
        } else {
            current.remove(state);
        }
        el.set_state(current);
        if depends {
            self.mark_node_dirty(node, true, true);
            if !precise {
                self.mark_style_change_at(node);
            }
            self.damage
                .insert(Damage::STYLE | Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
        }
        true
    }

    fn nearest_element_ancestor(&self, node: NodeId) -> Option<NodeId> {
        let mut current = Some(node);
        while let Some(id) = current {
            if self.element(id).is_some() {
                return Some(id);
            }
            current = self.links(id).and_then(|links| links.parent);
        }
        None
    }

    fn element_chain(&self, node: Option<NodeId>) -> Vec<NodeId> {
        let mut chain = Vec::new();
        let mut current = node;
        while let Some(id) = current {
            if self.element(id).is_none() {
                break;
            }
            chain.push(id);
            current = self.links(id).and_then(|links| links.parent);
        }
        chain
    }

    fn update_state_chain(
        &mut self,
        old: Option<NodeId>,
        new: Option<NodeId>,
        state: ElementState,
    ) {
        let old_chain = self.element_chain(old);
        let new_chain = self.element_chain(new);
        for id in old_chain.iter().copied() {
            if !new_chain.contains(&id) {
                self.set_element_state(id, state, false);
            }
        }
        for id in new_chain.iter().copied() {
            if !old_chain.contains(&id) {
                self.set_element_state(id, state, true);
            }
        }
    }

    /// Clear focus, hover and active state chains when `removed` holds their node, while the
    /// ancestors of the removed subtree can still be walked.
    fn clear_states_under(&mut self, removed: NodeId) {
        let under = |doc: &Self, node: NodeId| {
            let mut current = Some(node);
            while let Some(id) = current {
                if id == removed {
                    return true;
                }
                current = doc.links(id).and_then(|links| links.parent);
            }
            false
        };
        let Some(rare) = self.rare_doc.as_deref() else {
            return;
        };
        let (focus, hover, active) = (rare.focus_node, rare.hover_node, rare.active_node);
        if let Some(node) = focus.filter(|&node| under(self, node)) {
            self.set_element_state(node, ElementState::FOCUS | ElementState::FOCUSRING, false);
            self.update_state_chain(Some(node), None, ElementState::FOCUS_WITHIN);
            self.rare_doc_mut().focus_node = None;
        }
        if let Some(node) = hover.filter(|&node| under(self, node)) {
            self.update_state_chain(Some(node), None, ElementState::HOVER);
            self.rare_doc_mut().hover_node = None;
        }
        if let Some(node) = active.filter(|&node| under(self, node)) {
            self.update_state_chain(Some(node), None, ElementState::ACTIVE);
            self.rare_doc_mut().active_node = None;
        }
    }

    /// Move focus to `node`, updating `:focus` and `:focus-within`.
    pub fn set_focus_to(&mut self, node: NodeId) -> bool {
        let Some(node) = self.nearest_element_ancestor(node) else {
            return false;
        };
        if !self.is_in_document(node) {
            return false;
        }
        let old = self.rare_doc.as_deref().and_then(|rare| rare.focus_node);
        if old == Some(node) {
            return false;
        }
        if let Some(old) = old {
            self.set_element_state(old, ElementState::FOCUS | ElementState::FOCUSRING, false);
            self.update_state_chain(Some(old), None, ElementState::FOCUS_WITHIN);
        }
        self.set_element_state(node, ElementState::FOCUS | ElementState::FOCUSRING, true);
        self.update_state_chain(None, Some(node), ElementState::FOCUS_WITHIN);
        self.rare_doc_mut().focus_node = Some(node);
        true
    }

    /// Return the explicitly focused node, if any.
    #[inline]
    pub fn get_focussed_node_id(&self) -> Option<NodeId> {
        self.rare_doc.as_deref().and_then(|rare| rare.focus_node)
    }

    /// Clear focus and its pseudo-class states.
    pub fn clear_focus(&mut self) {
        let Some(node) = self
            .rare_doc
            .as_mut()
            .and_then(|rare| rare.focus_node.take())
        else {
            return;
        };
        self.set_element_state(node, ElementState::FOCUS | ElementState::FOCUSRING, false);
        self.update_state_chain(Some(node), None, ElementState::FOCUS_WITHIN);
    }

    /// Set the hovered node, updating `:hover` on it and its ancestors.
    pub fn set_hover_node(&mut self, node: impl Into<Option<NodeId>>) -> bool {
        let new = node.into().and_then(|id| self.nearest_element_ancestor(id));
        let old = self.rare_doc.as_deref().and_then(|rare| rare.hover_node);
        if old == new {
            return false;
        }
        self.update_state_chain(old, new, ElementState::HOVER);
        self.rare_doc_mut().hover_node = new;
        self.style_depends_on_state(ElementState::HOVER)
    }

    /// Clear hover state from the document.
    pub fn clear_hover(&mut self) -> bool {
        self.set_hover_node(Option::<NodeId>::None)
    }

    /// Set the active node, updating `:active` on it and its ancestors.
    pub fn set_active_node(&mut self, node: impl Into<Option<NodeId>>) -> bool {
        let new = node.into().and_then(|id| self.nearest_element_ancestor(id));
        let old = self.rare_doc.as_deref().and_then(|rare| rare.active_node);
        if old == new {
            return false;
        }
        self.update_state_chain(old, new, ElementState::ACTIVE);
        self.rare_doc_mut().active_node = new;
        true
    }

    /// Set the DOM text selection range.
    pub fn set_dom_selection(
        &mut self,
        anchor: NodeId,
        anchor_offset: usize,
        focus: NodeId,
        focus_offset: usize,
    ) -> bool {
        if self.links(anchor).is_none() || self.links(focus).is_none() {
            self.clear_text_selection();
            return false;
        }
        self.rare_doc_mut().text_selection = Some(TextSelection {
            anchor,
            anchor_offset,
            focus,
            focus_offset,
        });
        self.damage.insert(Damage::PAINT);
        true
    }

    /// Clear the DOM text selection range.
    pub fn clear_text_selection(&mut self) {
        let had = self
            .rare_doc
            .as_mut()
            .and_then(|rare| rare.text_selection.take())
            .is_some();
        if had {
            self.damage.insert(Damage::PAINT);
        }
    }

    /// Return the current DOM text selection range.
    #[inline]
    pub fn text_selection(&self) -> Option<TextSelection> {
        self.rare_doc
            .as_deref()
            .and_then(|rare| rare.text_selection)
    }

    /// Borrow the live form-control state for `node`.
    pub fn form_control_state(&self, node: NodeId) -> Option<&FormControlState> {
        match self.element(node)?.replaced()? {
            ReplacedData::FormControl(state) => Some(state),
            _ => None,
        }
    }

    /// Mutably borrow the live form-control state for `node`.
    pub fn form_control_state_mut(&mut self, node: NodeId) -> Option<&mut FormControlState> {
        let el = self.element_mut(node)?;
        match el.ensure_rare().replaced.as_deref_mut()? {
            ReplacedData::FormControl(state) => Some(state),
            _ => None,
        }
    }

    /// Borrow or allocate the live form-control state for `node`.
    pub fn ensure_form_control_state(&mut self, node: NodeId) -> Option<&mut FormControlState> {
        let has_form_state = self
            .element(node)
            .and_then(|el| el.replaced())
            .is_some_and(|data| matches!(data, ReplacedData::FormControl(_)));
        if !has_form_state {
            let default = self.default_form_control_state(node)?;
            let el = self.element_mut(node)?;
            let rare = el.ensure_rare();
            if rare.replaced.is_some() {
                return None;
            }
            rare.replaced = Some(Box::new(ReplacedData::FormControl(default)));
        }
        let el = self.element_mut(node)?;
        match el.ensure_rare().replaced.as_deref_mut()? {
            ReplacedData::FormControl(state) => Some(state),
            _ => None,
        }
    }

    /// Mutably borrow the replaced-element payload slot for `node`.
    pub fn replaced_mut(&mut self, node: NodeId) -> Option<&mut Option<Box<ReplacedData>>> {
        let el = self.element_mut(node)?;
        Some(&mut el.ensure_rare().replaced)
    }

    /// Synthesize the default form-control state from DOM attributes.
    pub fn default_form_control_state(&self, node: NodeId) -> Option<FormControlState> {
        let el = self.element(node)?;
        if !el.ns().is_html() {
            return None;
        }
        let name: &str = self.tag_name(el);
        let input_type = if name == "input" {
            self.attr(node, &local_name!("type"))
        } else {
            None
        };
        if name == "input" && input_type_matches(input_type, "checkbox") {
            return Some(FormControlState::Checkbox {
                checked: self.attr(node, &local_name!("checked")).is_some(),
                indeterminate: false,
            });
        }
        if name == "input" && input_type_matches(input_type, "radio") {
            return Some(FormControlState::Radio {
                checked: self.attr(node, &local_name!("checked")).is_some(),
            });
        }
        if name == "input" && input_type_matches(input_type, "range") {
            let (min, max, step) = self.range_constraints(node);
            let value = self
                .attr(node, &local_name!("value"))
                .and_then(|v| v.trim().parse::<f64>().ok())
                .unwrap_or((min + max) / 2.0);
            return Some(FormControlState::Range {
                value,
                min,
                max,
                step,
            });
        }
        if name == "input"
            && matches!(
                input_type.map(str::trim),
                Some("submit" | "button" | "reset" | "image")
            )
        {
            let label = self
                .attr(node, &local_name!("value"))
                .unwrap_or("")
                .to_owned();
            return Some(FormControlState::Button { label });
        }
        if name == "input" {
            let value = self
                .attr(node, &local_name!("value"))
                .unwrap_or("")
                .to_owned();
            let placeholder = self
                .attr(node, &local_name!("placeholder"))
                .unwrap_or("")
                .to_owned();
            let size = self
                .attr(node, &local_name!("size"))
                .and_then(|v| v.trim().parse::<u32>().ok())
                .unwrap_or(20);
            let is_password = input_type_matches(input_type, "password");
            return Some(FormControlState::TextInput {
                value,
                placeholder,
                size,
                is_password,
                selection: (0, 0),
                value_dirty: false,
            });
        }
        if name == "textarea" {
            let value = flat_tree::text_content(self, node);
            let placeholder = self
                .attr(node, &local_name!("placeholder"))
                .unwrap_or("")
                .to_owned();
            let rows = self
                .attr(node, &local_name!("rows"))
                .and_then(|v| v.trim().parse::<u32>().ok())
                .unwrap_or(2);
            let cols = self
                .attr(node, &local_name!("cols"))
                .and_then(|v| v.trim().parse::<u32>().ok())
                .unwrap_or(20);
            return Some(FormControlState::TextArea {
                value,
                placeholder,
                rows,
                cols,
                selection: (0, 0),
                value_dirty: false,
            });
        }
        if name == "select" {
            let options = self.collect_select_options(node);
            let selected = self.select_selected_option(node);
            let selected_index =
                selected.and_then(|id| options.iter().position(|&(option, _, _, _)| option == id));
            let label = selected
                .map(|id| flat_tree::text_content(self, id))
                .unwrap_or_default();
            return Some(FormControlState::Select {
                selected_index,
                label,
            });
        }
        if name == "button" {
            let label = self
                .attr(node, &local_name!("value"))
                .map(str::to_owned)
                .unwrap_or_else(|| flat_tree::text_content(self, node));
            return Some(FormControlState::Button { label });
        }
        None
    }

    /// Give a live control what its attributes say now. Only the value stays once the user or a
    /// script has set one, and a script can still turn a password into plain text.
    fn follow_attributes(&mut self, node: NodeId) {
        self.rare_doc_mut().changed_fields.insert(node);
        self.note_field_size(node);
        if self.form_control_state(node).is_none() {
            return;
        }
        let Some(mut fresh) = self.default_form_control_state(node) else {
            return;
        };
        let Some(live) = self.form_control_state_mut(node) else {
            return;
        };
        if is_text_field(live) || is_text_field(&fresh) {
            keep_edits(live, &mut fresh);
            *live = fresh;
        }
    }

    /// A `<textarea>` has other content, which is its value until the user or a script sets one.
    /// It never has boxes for its content.
    fn follow_content(&mut self, field: NodeId) {
        let is_edited = matches!(
            self.form_control_state(field),
            Some(FormControlState::TextArea {
                value_dirty: true,
                ..
            })
        );
        if !is_edited {
            self.follow_attributes(field);
            self.note_field_change(field);
        }
    }

    /// Take an edit of a text if it is the content of a text field. For other texts this returns
    /// false, and those have boxes of their own.
    fn note_field_text(&mut self, parent: Option<NodeId>, text: NodeId, flips: bool) -> bool {
        let Some(field) = parent.filter(|&parent| self.is_text_of_field(parent, text)) else {
            return false;
        };
        if flips {
            self.mark_style_change_at(field);
            self.damage.insert(Damage::STYLE);
        }
        self.follow_content(field);
        true
    }

    fn is_text_of_field(&self, parent: NodeId, child: NodeId) -> bool {
        self.text(child).is_some() && self.is_html_tag(parent, &local_name!("textarea"))
    }

    /// A field shows other text in the box that it has. The next layout does that text and nothing
    /// else, and selectors only see a change such as that of `:placeholder-shown`.
    fn note_field_change(&mut self, node: NodeId) {
        self.rare_doc_mut().changed_fields.insert(node);
        self.note_field_size(node);
        let old = self.element(node).map(|el| el.state());
        // With `dir=auto` the direction comes from the value.
        // Every edit can change that.
        if self.state_now(node) == old && !self.is_auto_dir_scope(node) {
            return;
        }
        let precise = self.snapshot_before_change(node, None);
        self.refresh_element_state(node);
        self.mark_node_dirty(node, true, false);
        if !precise {
            self.mark_style_change_at(node);
        }
        self.damage.insert(Damage::STYLE);
    }

    /// With `field-sizing: content` another text gives the field another size.
    fn note_field_size(&mut self, node: NodeId) {
        use style::values::computed::FieldSizing;
        let is_content = |cv: &style::properties::ComputedValues| {
            cv.get_ui().field_sizing == FieldSizing::Content
        };
        if self.with_computed_style(node, is_content) == Some(true) {
            self.mark_layout_dirty(node);
            self.mark_damage(Damage::LAYOUT);
        }
    }

    /// The controls that show something else since this was last asked. No dirty mark tells about
    /// them, because all of their boxes can stay.
    pub fn take_changed_fields(&mut self) -> Vec<NodeId> {
        let rare = self.rare_doc.as_deref_mut();
        rare.map_or_else(Vec::new, |rare| rare.changed_fields.drain().collect())
    }

    fn refresh_form_control_state(&mut self, node: NodeId) {
        let precise = self.snapshot_before_change(node, None);
        self.refresh_element_state(node);
        self.mark_node_dirty(node, true, true);
        if !precise {
            self.mark_style_change_at(node);
        }
        self.mark_preserve_damage();
        self.damage
            .insert(Damage::STYLE | Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
    }

    /// Set the live checkedness of a checkbox or radio input.
    pub fn set_checkbox_checked(&mut self, node: NodeId, checked: bool) -> bool {
        if !self.is_html_tag(node, &local_name!("input")) {
            return false;
        }
        let Some(state) = self.ensure_form_control_state(node) else {
            return false;
        };
        let (is_toggle, changed) = match state {
            FormControlState::Checkbox { checked: live, .. } => (true, *live != checked),
            FormControlState::Radio { checked: live } => (true, *live != checked),
            _ => (false, false),
        };
        if !is_toggle {
            self.refresh_form_control_state(node);
            return true;
        }
        if !changed {
            return true;
        }
        let precise = self.snapshot_before_change(node, None);
        if let Some(
            FormControlState::Checkbox { checked: live, .. }
            | FormControlState::Radio { checked: live },
        ) = self.ensure_form_control_state(node)
        {
            *live = checked;
        }
        self.refresh_element_state(node);
        // The layout bit feeds the style-only resolve's paint-node fallback.
        self.mark_node_dirty(node, true, true);
        if !precise {
            self.mark_style_change_at(node);
        }
        self.mark_damage(Damage::STYLE | Damage::PAINT);
        true
    }

    fn range_constraints(&self, node: NodeId) -> (f64, f64, f64) {
        let number = |attr: &LocalName, fallback| {
            self.attr(node, attr)
                .and_then(|raw| raw.trim().parse::<f64>().ok())
                .filter(|n| n.is_finite())
                .unwrap_or(fallback)
        };
        (
            number(&local_name!("min"), 0.0),
            number(&local_name!("max"), 100.0),
            number(&local_name!("step"), 1.0),
        )
    }

    /// Set the live value of a range input.
    pub fn set_range_input_value(&mut self, node: NodeId, value: f64) -> bool {
        if !value.is_finite() || !self.is_html_tag(node, &local_name!("input")) {
            return false;
        }
        let input_type = self.attr(node, &local_name!("type"));
        if !input_type_matches(input_type, "range") {
            return false;
        }
        // The shim resanitizes the value when min, max or step changes.
        // Painting needs the same scale, not the one cached at creation.
        let (min, max, step) = self.range_constraints(node);
        let Some(state) = self.ensure_form_control_state(node) else {
            return false;
        };
        *state = FormControlState::Range {
            value,
            min,
            max,
            step,
        };
        self.mark_preserve_damage();
        self.mark_node_dirty(node, true, true);
        self.damage.insert(Damage::LAYOUT | Damage::PAINT);
        true
    }

    /// Set the live value of a text-like input or textarea.
    pub fn set_text_input_value(&mut self, node: NodeId, value: &str) -> bool {
        let is_textarea = self.is_html_tag(node, &local_name!("textarea"));
        let is_input = self.is_html_tag(node, &local_name!("input"))
            && is_text_like_input_type(self.attr(node, &local_name!("type")));
        if !is_textarea && !is_input {
            return false;
        }
        if let Some(rare) = self.rare_doc.as_deref_mut() {
            rare.caret_hint = None;
        }
        let Some(state) = self.ensure_form_control_state(node) else {
            return false;
        };
        match state {
            FormControlState::TextInput {
                value: live,
                selection,
                value_dirty,
                ..
            }
            | FormControlState::TextArea {
                value: live,
                selection,
                value_dirty,
                ..
            } => {
                if *live != value {
                    *live = value.to_owned();
                    let len = live.len();
                    *selection = (len, len);
                }
                *value_dirty = true;
            }
            _ => return false,
        }
        self.note_field_change(node);
        true
    }

    /// Set the selection of a text input or textarea. The caret is at `caret`, which is before
    /// `anchor` if the text was selected backwards.
    pub fn set_text_input_selection(&mut self, node: NodeId, anchor: usize, caret: usize) -> bool {
        let Some(state) = self.ensure_form_control_state(node) else {
            return false;
        };
        match state {
            FormControlState::TextInput {
                value, selection, ..
            }
            | FormControlState::TextArea {
                value, selection, ..
            } => {
                let max = value.len();
                let mut snapped = [anchor, caret];
                for at in &mut snapped {
                    *at = (*at).min(max);
                    while !value.is_char_boundary(*at) {
                        *at -= 1;
                    }
                }
                *selection = (snapped[0], snapped[1]);
            }
            _ => return false,
        }
        if let Some(rare) = self.rare_doc.as_deref_mut() {
            let kept = rare.caret_hint.take();
            rare.caret_hint = kept.filter(|&(field, at, _)| (field, at) == (node, caret));
        }
        self.rare_doc_mut().changed_fields.insert(node);
        true
    }

    /// Keep what a click or a key knows about the caret that it is about to put at `caret`. The
    /// selection is set later, by a call that only has the offset.
    pub fn keep_caret_hint(&mut self, node: NodeId, caret: usize, hint: CaretHint) {
        self.rare_doc_mut().caret_hint = Some((node, caret, hint));
    }

    /// What is known about the caret of a text field besides its offset. A caret that a script has
    /// moved has no hint.
    pub fn caret_hint(&self, node: NodeId) -> CaretHint {
        let caret = match self.form_control_state(node) {
            Some(
                FormControlState::TextInput { selection, .. }
                | FormControlState::TextArea { selection, .. },
            ) => selection.1,
            _ => return CaretHint::default(),
        };
        let kept = self.rare_doc.as_deref().and_then(|rare| rare.caret_hint);
        let kept = kept.filter(|&(field, at, _)| (field, at) == (node, caret));
        kept.map(|(.., hint)| hint).unwrap_or_default()
    }

    /// Set the closed-select label of a select element.
    pub fn set_select_label(&mut self, node: NodeId, label: Option<&str>) -> bool {
        if !self.is_html_tag(node, &local_name!("select")) {
            return false;
        }
        let Some(state) = self.ensure_form_control_state(node) else {
            return false;
        };
        match state {
            FormControlState::Select { label: live, .. } => {
                *live = label.unwrap_or("").to_owned();
            }
            _ => return false,
        }
        self.mark_preserve_damage();
        self.mark_node_dirty(node, true, true);
        self.damage.insert(Damage::LAYOUT | Damage::PAINT);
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
        let fragment_key = self.fragment_key(node, &local, ns);
        let is_contenteditable = ns == NamespaceId::None && local == local_name!("contenteditable");
        let tag = self.html_tag(node);
        let is_html = tag.is_some();
        let is_disabled_container = ns == NamespaceId::None
            && local == local_name!("disabled")
            && (tag == Some(&local_name!("fieldset")) || tag == Some(&local_name!("optgroup")));
        let is_base_href = ns == NamespaceId::None
            && local == local_name!("href")
            && tag == Some(&local_name!("base"));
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
            self.rare_doc_mut().unparsed_styles.insert(node);
        }
        self.note_form_validity_attr(node, &local, ns);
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
            self.mark_slots_dirty_for_attr(node);
        }
        if let Some(key) = fragment_key {
            self.index_add_name(key, node, value);
        }
        slot
    }

    fn fragment_key(
        &self,
        node: NodeId,
        local: &LocalName,
        ns: NamespaceId,
    ) -> Option<FragmentKey> {
        if ns != NamespaceId::None {
            return None;
        }
        if *local == local_name!("id") {
            return Some(FragmentKey::Id);
        }
        (*local == local_name!("name") && self.is_html_tag(node, &local_name!("a")))
            .then_some(FragmentKey::AnchorName)
    }

    fn index_add_name(&mut self, key: FragmentKey, node: NodeId, name: &str) {
        if name.is_empty() {
            return;
        }
        self.rare_doc_mut().note_fragment_name_change(name);
        self.edit_fragment_index(key, |index, doc| {
            index.insert(name, node, &|entry| doc.fragment_name(key, entry));
        });
    }

    fn index_remove_interned_name(&mut self, key: FragmentKey, node: NodeId, name: InternedStr) {
        let affects_target = {
            let text = self.strings.get(name);
            if text.is_empty() {
                return;
            }
            self.rare_doc
                .as_deref()
                .is_some_and(|rare| rare.url_fragment_names.iter().any(|own| own == text))
        };
        let Some(rare) = self.rare_doc.as_mut() else {
            return;
        };
        rare.url_target_dirty |= affects_target;
        self.edit_fragment_index(key, |index, doc| {
            let name = doc.strings.get(name);
            index.remove(name, node, &|entry| doc.fragment_name(key, entry));
        });
    }

    /// Run `edit` on the index for `key`, taken out so it can read the document's attributes.
    fn edit_fragment_index(
        &mut self,
        key: FragmentKey,
        edit: impl FnOnce(&mut FragmentIndex, &Document),
    ) {
        let Some(rare) = self.rare_doc.as_mut() else {
            return;
        };
        let mut index = std::mem::take(rare.fragment_index_mut(key));
        if matches!(key, FragmentKey::AnchorName) {
            index.table(FragmentTable::default);
        }
        edit(&mut index, self);
        if let Some(rare) = self.rare_doc.as_mut() {
            *rare.fragment_index_mut(key) = index;
        }
    }

    /// Walk every live node to size the table, then walk again to insert each id, through the
    /// same function an attribute change uses. Anchor names are few, and are in it from the start.
    pub(crate) fn build_fragment_index(&self, key: FragmentKey) -> FragmentTable {
        let mut table = FragmentTable::default();
        if matches!(key, FragmentKey::AnchorName) {
            return table;
        }
        let name_of = |node: NodeId| self.fragment_name(key, node);
        let ids = || {
            let nodes = self.iter_nodes();
            nodes.filter_map(|(node, _)| Some((node, name_of(node).filter(|id| !id.is_empty())?)))
        };
        table.reserve(ids().count());
        for (node, id) in ids() {
            table.insert(id, node, &name_of);
        }
        table
    }

    /// Whether a read has built the id index.
    #[cfg(test)]
    pub(crate) fn id_index_built(&self) -> bool {
        self.rare_doc
            .as_deref()
            .is_some_and(|rare| rare.id_index.is_built())
    }

    /// The value the index for `key` compares a node by: its `id`, or an anchor's `name`.
    fn fragment_name(&self, key: FragmentKey, node: NodeId) -> Option<&str> {
        match key {
            FragmentKey::Id => self
                .element(node)
                .and_then(|el| el.id_str(&self.attr_pool, &self.strings)),
            FragmentKey::AnchorName => self.attr(node, &local_name!("name")),
        }
    }

    /// Call `visit` for every node that carries `name` in the index for `key`.
    fn for_each_fragment_node(&self, key: FragmentKey, name: &str, visit: impl FnMut(NodeId)) {
        let Some(rare) = self.rare_doc.as_deref() else {
            return;
        };
        rare.fragment_index(key)
            .table(|| self.build_fragment_index(key))
            .for_each(name, &|node| self.fragment_name(key, node), visit);
    }

    /// The first connected node in tree order that carries `name` in the index for `key`.
    fn first_connected_fragment(&self, key: FragmentKey, name: &str) -> Option<NodeId> {
        let crowded = self.rare_doc.as_deref().is_some_and(|rare| {
            rare.fragment_index(key).carriers_bound(name) > MAX_SCANNED_CARRIERS
        });
        if crowded {
            // Many carriers: walk the light tree, which leaves out shadow roots and templates.
            let mut stack = vec![self.root];
            while let Some(node) = stack.pop() {
                if self.fragment_name(key, node) == Some(name) && self.is_connected_to_root(node) {
                    return Some(node);
                }
                let start = stack.len();
                let mut child = self.links(node).and_then(|links| links.first_child());
                while let Some(id) = child {
                    stack.push(id);
                    child = self.links(id).and_then(|links| links.next_sibling);
                }
                stack[start..].reverse();
            }
            return None;
        }
        let mut best: Option<NodeId> = None;
        self.for_each_fragment_node(key, name, |node| {
            if !self.is_connected_to_root(node) {
                return;
            }
            if best.is_none_or(|current| self.node_precedes(node, current)) {
                best = Some(node);
            }
        });
        best
    }

    /// Return the first connected element with the given `id` in tree order.
    /// Whether any strict descendant of `parent` may carry an `id` attribute.
    pub fn has_id_descendant(&self, parent: NodeId) -> bool {
        let Some(rare) = self.rare_doc.as_deref() else {
            return false;
        };
        // A template's contents fragment is detached from the template's parent chain.
        if rare
            .template_owners
            .values()
            .any(|&tpl| self.is_descendant_of(tpl, parent, false))
        {
            return true;
        }
        let key = FragmentKey::Id;
        let index = rare.id_index.table(|| self.build_fragment_index(key));
        let count = index.len();
        if count == 0 {
            return false;
        }
        if count > 64 {
            return true;
        }
        index.any_node(|node| self.is_descendant_of(node, parent, false))
    }

    pub fn get_element_by_id(&self, id: &str) -> Option<NodeId> {
        if id.is_empty() {
            return None;
        }
        self.first_connected_fragment(FragmentKey::Id, id)
    }

    // Quirks matching folds case and scripted queries can enter template contents.
    // Keep the walk for those and for duplicate IDs, which need tree ordering.
    pub(crate) fn query_first_by_id(&self, id: &str) -> Option<Option<NodeId>> {
        if self.is_quirks_mode() {
            return None;
        }
        let Some(rare) = self.rare_doc.as_deref() else {
            return Some(None);
        };
        if self.scripting() && !rare.template_owners.is_empty() {
            return None;
        }
        let key = FragmentKey::Id;
        let index = rare
            .fragment_index(key)
            .table(|| self.build_fragment_index(key));
        let name_of = |node: NodeId| self.fragment_name(key, node);
        match index.count(id, &name_of) {
            0 => Some(None),
            1 => Some(self.first_connected_fragment(FragmentKey::Id, id)),
            _ => None,
        }
    }

    #[inline]
    fn is_html_element(&self, node: NodeId) -> bool {
        self.html_tag(node).is_some()
    }

    #[inline]
    pub fn is_html_tag(&self, node: NodeId, tag: &LocalName) -> bool {
        self.html_tag(node) == Some(tag)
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
        if !matches!(
            &**local,
            "contenteditable" | "disabled" | "multiple" | "required" | "selected"
        ) {
            return;
        }
        let Some(el) = self.element(node) else {
            return;
        };
        if !el.ns().is_html() {
            return;
        }
        let name: &str = self.tag_name(el);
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

    #[inline]
    pub fn has_contenteditable_attr(&self) -> bool {
        self.rare_doc
            .as_ref()
            .is_some_and(|rare| rare.contenteditable_attr_count != 0)
    }

    fn own_contenteditable_state(&self, node: NodeId) -> Option<bool> {
        let el = self.element(node)?;
        if !el.ns().is_html() {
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

    /// Push `node`'s light-DOM children onto `stack`.
    pub(crate) fn push_children(&self, node: NodeId, stack: &mut Vec<NodeId>) {
        let mut child = self.links(node).and_then(|links| links.first_child());
        while let Some(id) = child {
            child = self.links(id).and_then(|links| links.next_sibling);
            stack.push(id);
        }
    }

    /// Push `node`'s light-DOM children in reverse so `stack` pops them in document order.
    pub(crate) fn push_children_reversed(&self, node: NodeId, stack: &mut Vec<NodeId>) {
        let mut child = self.last_child(node);
        while let Some(id) = child {
            stack.push(id);
            child = self.prev_sibling(id);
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
        self.push_children(node, &mut stack);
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
            self.push_children(id, &mut stack);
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
        (self.is_html_tag(node, &local_name!("fieldset"))
            || self.is_html_tag(node, &local_name!("optgroup")))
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
        if let Some(el) = self.element(child) {
            let child_editable = el.flags & EL_CONTENTEDITABLE != 0;
            if self.has_contenteditable_attr() || child_editable {
                let parent_effective = self.effective_parent_contenteditable(parent);
                self.propagate_contenteditable(child, parent_effective);
            }
        }
        let has_disabled_container = self
            .rare_doc
            .as_ref()
            .is_some_and(|rare| rare.disabled_container_attr_count > 0);
        if !has_disabled_container {
            return;
        }
        let disabled_context =
            self.is_disabled_form_container(child) || self.node_in_disabled_form_context(parent);
        if disabled_context {
            self.refresh_descendant_states(child, false);
        }
    }

    fn refresh_descendant_states(&mut self, root: NodeId, include_non_controls: bool) {
        let mut stack = Vec::new();
        self.push_children(root, &mut stack);
        while let Some(id) = stack.pop() {
            let is_element = self.element(id).is_some();
            if is_element {
                let should_refresh = include_non_controls
                    || self
                        .element(id)
                        .is_some_and(|el| is_form_control_element(&self.attr_pool, el));
                if should_refresh {
                    self.refresh_element_state(id);
                }
                self.push_children(id, &mut stack);
            }
        }
    }

    #[inline]
    fn is_in_document_fast(&self, node: NodeId) -> bool {
        let Some(links) = self.links(node) else {
            return false;
        };
        if links.parent.is_none() && links.kind == NodeKind::Element {
            return false;
        }
        self.is_node_connected(node)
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

    fn is_style_element(&self, id: NodeId) -> bool {
        self.element(id)
            .is_some_and(|el| el.ns().is_html() && &**self.tag_name(el) == "style")
    }

    fn subtree_style_count(&self, root: NodeId) -> u32 {
        let live = self.rare_doc.as_ref().map_or(0, |rare| rare.style_elements);
        if live == 0 {
            return 0;
        }
        let Some(links) = self.links(root) else {
            return 0;
        };
        match links.kind {
            NodeKind::Element | NodeKind::Document | NodeKind::ShadowRoot => {}
            _ => return 0,
        }
        let mut count = u32::from(self.is_style_element(root));
        let first = links.first_child();
        let shadow = self.element(root).and_then(|el| el.shadow_root());
        if first.is_none() && shadow.is_none() {
            return count;
        }
        if shadow.is_none() {
            let mut current = first;
            while let Some(id) = current {
                if self.is_style_element(id) {
                    count += 1;
                }
                if let Some(child) = self.links(id).and_then(|links| links.first_child()) {
                    current = Some(child);
                } else {
                    current = self.next_subtree_node(id, root);
                }
            }
            return count;
        }
        let mut stack = Vec::new();
        if let Some(shadow) = shadow {
            stack.push(shadow);
        }
        self.push_children(root, &mut stack);
        while let Some(id) = stack.pop() {
            if let Some(el) = self.element(id) {
                if el.ns().is_html() && &**self.tag_name(el) == "style" {
                    count += 1;
                }
                if let Some(shadow) = el.shadow_root() {
                    stack.push(shadow);
                }
            }
            self.push_children(id, &mut stack);
        }
        count
    }

    fn next_subtree_node(&self, mut node: NodeId, root: NodeId) -> Option<NodeId> {
        loop {
            if node == root {
                return None;
            }
            if let Some(sibling) = self.links(node).and_then(|links| links.next_sibling) {
                return Some(sibling);
            }
            node = self.links(node).and_then(|links| links.parent)?;
        }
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

    fn has_state_from_children(&self) -> bool {
        let rare = self.rare_doc.as_deref();
        rare.is_some_and(|rare| rare.has_state_from_children)
    }

    fn mark_control_dirty_for_parent(&mut self, parent: NodeId) {
        if !self.has_state_from_children() {
            return;
        }
        let owner = if self.is_html_tag(parent, &local_name!("select"))
            || self.is_html_tag(parent, &local_name!("textarea"))
        {
            Some(parent)
        } else if self.is_html_tag(parent, &local_name!("optgroup")) {
            self.links(parent)
                .and_then(|links| links.parent)
                .filter(|id| self.is_html_tag(*id, &local_name!("select")))
        } else {
            None
        };
        if let Some(owner) = owner {
            self.rare_doc_mut().dirty_controls.insert(owner);
        }
    }

    pub(crate) fn finish_control_parse(&mut self, node: NodeId) {
        let is_control = self.is_html_tag(node, &local_name!("select"))
            || self.is_html_tag(node, &local_name!("textarea"));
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
            Some(rare) => rare.dirty_controls.drain().collect(),
            None => Vec::new(),
        };
        for id in dirty {
            if self.links(id).is_some() {
                self.refresh_control_owner(id);
            }
        }
        self.refresh_form_validity();
    }

    fn form_validity_referenced(&self) -> bool {
        self.rare_doc
            .as_deref()
            .is_some_and(|rare| !rare.invalid_controls.is_empty() || !rare.form_invalid.is_empty())
    }

    fn set_control_invalid(&mut self, node: NodeId, invalid: bool) -> bool {
        if invalid {
            self.rare_doc_mut().invalid_controls.insert(node)
        } else {
            self.rare_doc
                .as_mut()
                .is_some_and(|rare| rare.invalid_controls.remove(&node))
        }
    }

    fn note_form_validity_attr(&mut self, node: NodeId, local: &LocalName, ns: NamespaceId) {
        if ns != NamespaceId::None || !matches!(&**local, "form" | "id") {
            return;
        }
        if self.is_html_element(node) && self.form_validity_referenced() {
            self.rare_doc_mut().form_validity_dirty = true;
        }
    }

    fn note_form_validity_insert(
        &mut self,
        parent: NodeId,
        old_parent: Option<NodeId>,
        child: NodeId,
    ) {
        if self.form_validity_referenced() && self.element(child).is_some() {
            self.rare_doc_mut().form_validity_dirty = true;
        }
        if !self.has_state_from_children() {
            return;
        }
        let datalist = self.is_html_tag(parent, &local_name!("datalist"))
            || self.is_html_tag(child, &local_name!("datalist"))
            || old_parent.is_some_and(|old| self.is_html_tag(old, &local_name!("datalist")));
        if datalist {
            self.rare_doc_mut().has_datalist = true;
            self.refresh_descendant_states(child, false);
        }
    }

    fn note_form_validity_remove(&mut self, child: NodeId) {
        if self.element(child).is_some() && self.form_validity_referenced() {
            self.rare_doc_mut().form_validity_dirty = true;
        }
    }

    fn form_by_id_in_tree(&self, id: &str, root: NodeId) -> Option<NodeId> {
        if id.is_empty() {
            return None;
        }
        let mut best: Option<NodeId> = None;
        self.for_each_fragment_node(FragmentKey::Id, id, |node| {
            if self.is_html_tag(node, &local_name!("form"))
                && self.is_in_document(node)
                && self.containing_shadow_root_id(node).unwrap_or(self.root) == root
                && best.is_none_or(|current| self.node_precedes(node, current))
            {
                best = Some(node);
            }
        });
        best
    }

    pub fn refresh_form_validity(&mut self) {
        let Some(rare) = self.rare_doc.as_deref() else {
            return;
        };
        if !rare.form_validity_dirty {
            return;
        }
        let controls: Vec<NodeId> = rare.invalid_controls.iter().copied().collect();
        if let Some(rare) = self.rare_doc.as_deref_mut() {
            rare.form_validity_dirty = false;
        }
        let mut seen: FxHashMap<NodeId, Option<NodeId>> = FxHashMap::default();
        let mut invalid: FxHashSet<NodeId> = FxHashSet::default();
        for control in controls {
            let mut passed: Vec<NodeId> = Vec::new();
            let mut inherited: Option<NodeId> = None;
            let mut current = self.links(control).and_then(|links| links.parent);
            while let Some(id) = current {
                let Some(links) = self.links(id) else {
                    break;
                };
                if links.kind == NodeKind::ShadowRoot {
                    break;
                }
                #[cfg(test)]
                FORM_VALIDITY_VISITED_ANCESTORS.with(|count| count.set(count.get() + 1));
                if let Some(&form) = seen.get(&id) {
                    inherited = form;
                    break;
                }
                passed.push(id);
                if self.is_html_tag(id, &local_name!("fieldset")) {
                    invalid.insert(id);
                }
                current = links.parent;
            }
            let mut form = inherited;
            for &id in passed.iter().rev() {
                if self.is_html_tag(id, &local_name!("form")) {
                    form = Some(id);
                }
                seen.insert(id, form);
            }
            let owner = match self.attr(control, &local_name!("form")) {
                Some(id) if self.is_in_document(control) => {
                    let root = self.containing_shadow_root_id(control).unwrap_or(self.root);
                    self.form_by_id_in_tree(id, root)
                }
                Some(_) => None,
                None => form,
            };
            if let Some(owner) = owner {
                invalid.insert(owner);
            }
        }
        let old = self
            .rare_doc
            .as_deref_mut()
            .map(|rare| std::mem::take(&mut rare.form_invalid))
            .unwrap_or_default();
        let changed: Vec<NodeId> = old.symmetric_difference(&invalid).copied().collect();
        if let Some(rare) = self.rare_doc.as_deref_mut() {
            rare.form_invalid = invalid;
        }
        for node in changed {
            if self.element(node).is_some() {
                self.refresh_state_and_mark(node);
            }
        }
    }

    fn refresh_control_owner(&mut self, node: NodeId) {
        if self.is_html_tag(node, &local_name!("select")) {
            self.refresh_select_and_options(node);
        } else if self.is_html_tag(node, &local_name!("textarea")) {
            self.refresh_element_state(node);
        } else if self.is_html_tag(node, &local_name!("optgroup")) {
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
        self.push_children_reversed(select, &mut stack);
        while let Some(id) = stack.pop() {
            let Some(el) = self.element(id) else {
                continue;
            };
            let is_html = el.ns().is_html();
            if is_html && &**self.tag_name(el) == "option" {
                let disabled = self.attr(id, &local_name!("disabled")).is_some()
                    || control_disabled_by_ancestor(self, id);
                let explicit = self.attr(id, &local_name!("selected")).is_some();
                let checked = el.state().contains(ElementState::CHECKED);
                options.push((id, disabled, explicit, checked));
                continue;
            }
            if is_html && &**self.tag_name(el) == "selectedcontent" {
                continue;
            }
            if is_html && &**self.tag_name(el) == "select" && id != select {
                continue;
            }
            self.push_children_reversed(id, &mut stack);
        }
        options
    }

    fn refresh_select_and_options(&mut self, select: NodeId) {
        for id in self.reset_selection(select) {
            self.refresh_state_and_mark(id);
        }
    }

    /// Choose the selected option again and return all options. Only those that stop or start to
    /// be selected match other selectors by that.
    fn reset_selection(&mut self, select: NodeId) -> Vec<NodeId> {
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
        options.into_iter().map(|(id, ..)| id).collect()
    }

    fn select_selected_option(&self, select: NodeId) -> Option<NodeId> {
        self.element(select)
            .and_then(|el| el.rare())
            .and_then(|rare| rare.selected_option)
    }

    fn select_owner_ancestor(&self, node: NodeId) -> Option<NodeId> {
        let mut current = Some(node);
        while let Some(id) = current {
            if self.is_html_tag(id, &local_name!("select")) {
                return Some(id);
            }
            current = self.next_ancestor_for_dirty(id);
        }
        None
    }

    fn has_selectedcontent_ancestor(&self, node: NodeId) -> bool {
        let mut current = Some(node);
        while let Some(id) = current {
            if self.is_html_tag(id, &local_name!("selectedcontent")) {
                return true;
            }
            if self.is_html_tag(id, &local_name!("select")) {
                return false;
            }
            current = self.next_ancestor_for_dirty(id);
        }
        false
    }

    fn is_selectedcontent_insertion(&self, child: NodeId) -> bool {
        if self.is_html_tag(child, &local_name!("selectedcontent")) {
            return true;
        }
        self.links(child)
            .is_some_and(|links| links.first_child().is_some())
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
                let already_selected = self
                    .element(select)
                    .is_some_and(|el| el.rare().is_some_and(|rare| rare.select_has_selection));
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
        if self.is_html_tag(root, &local_name!("option")) {
            return true;
        }
        if self.element(root).is_none() {
            return false;
        }
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            let mut child = self.links(id).and_then(|links| links.first_child());
            while let Some(child_id) = child {
                child = self.links(child_id).and_then(|links| links.next_sibling);
                if self.is_html_tag(child_id, &local_name!("option")) {
                    return true;
                }
                if self.is_html_tag(child_id, &local_name!("selectedcontent"))
                    || self.is_html_tag(child_id, &local_name!("select"))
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
        if self.is_html_tag(child, &local_name!("option")) {
            self.update_select_for_inserted_option(select, child);
        } else if self.subtree_contains_option(child) {
            self.refresh_select_and_options(select);
        } else {
            self.refresh_state_and_mark(select);
        }
    }

    fn refresh_select_after_child_remove(&mut self, select: NodeId, child: NodeId) {
        let multiple = self.attr(select, &local_name!("multiple")).is_some();
        if self.is_html_tag(child, &local_name!("option")) {
            let explicit = self.attr(child, &local_name!("selected")).is_some();
            let current = self.select_selected_option(select);
            if (multiple && explicit) || (!multiple && current == Some(child)) {
                self.reset_selection(select);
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
        if self.is_html_tag(parent, &local_name!("select")) {
            self.refresh_select_after_child_insert(parent, child);
        } else if self.is_html_tag(parent, &local_name!("optgroup")) {
            if let Some(select) = select_ancestor(self, parent) {
                self.refresh_select_after_child_insert(select, child);
            } else {
                self.refresh_descendant_states(child, true);
                self.maybe_sync_inserted_selectedcontent(parent, child);
            }
        } else if self.is_html_tag(parent, &local_name!("textarea")) {
            self.follow_content(parent);
        } else {
            self.maybe_sync_inserted_selectedcontent(parent, child);
        }
    }

    fn update_control_after_child_remove(&mut self, parent: NodeId, child: NodeId) {
        if self.is_html_tag(parent, &local_name!("select")) {
            self.refresh_select_after_child_remove(parent, child);
        } else if self.is_html_tag(parent, &local_name!("optgroup")) {
            if let Some(select) = select_ancestor(self, parent) {
                self.refresh_select_after_child_remove(select, child);
            }
        } else if self.is_html_tag(parent, &local_name!("textarea")) {
            self.follow_content(parent);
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

    /// Parse an author stylesheet for a link before a document attaches it.
    pub fn preparse_external_stylesheet(
        css: &str,
        base_url: Option<&Url>,
        media: Option<&str>,
        quirks: QuirksMode,
    ) -> PreparsedStylesheet {
        let sheets = cached_ua_sheets();
        let url_extra_data = match base_url {
            Some(url) => UrlExtraData::from(url.clone()),
            None => UrlExtraData::from(Url::parse("about:blank").expect("static URL must parse")),
        };
        let scan = css_compat::SheetScan::of(css);
        let rewritten = css_compat::rewrite_legacy_widget_pseudo_rules(css, &scan.thumb_at);
        let css_text = rewritten.as_deref().unwrap_or(css);
        let sheet = parse_sheet_shared(
            Arc::from(css_text),
            0..css_text.len(),
            url_extra_data,
            media,
            &sheets.lock,
            quirks,
        );
        let rule_texts = KnownRules::hashed(css, &sheet);
        PreparsedStylesheet {
            sheet,
            quirks,
            media: media.map(str::to_owned),
            references: scan.attr_references,
            rule_texts,
        }
    }

    fn parse_media_list(&self, media: Option<&str>) -> ServoArc<Locked<MediaList>> {
        parse_media_list_for(
            media,
            &self.url_extra_data,
            self.quirks_mode,
            &self.shared_lock,
        )
    }

    /// Whether a `media` attribute, or a condition of a `sizes` attribute, matches the page.
    pub fn media_matches(&self, media: Option<&str>) -> bool {
        let list = self.parse_media_list(media);
        let guard = self.shared_lock.read();
        let device = self.stylist.device();
        media_list_matches(list.read_with(&guard), device, self.quirks_mode, &guard)
    }

    fn sheet_url_data(&self, base_url: Option<&Url>) -> UrlExtraData {
        match base_url {
            Some(url) => UrlExtraData::from(url.clone()),
            None => self.url_extra_data.clone(),
        }
    }

    fn build_stylesheet(
        &self,
        css: &str,
        media: Option<&str>,
        base_url: Option<&Url>,
    ) -> (ServoArc<Stylesheet>, attr_references::AttrReferences) {
        let scan = css_compat::SheetScan::of(css);
        let rewritten = css_compat::rewrite_legacy_widget_pseudo_rules(css, &scan.thumb_at);
        let css = rewritten.as_deref().unwrap_or(css);
        let sheet = self.parse_sheet_source(Arc::from(css), 0..css.len(), media, base_url);
        (sheet, scan.attr_references)
    }

    fn parse_sheet_source(
        &self,
        source: Arc<str>,
        range: std::ops::Range<usize>,
        media: Option<&str>,
        base_url: Option<&Url>,
    ) -> ServoArc<Stylesheet> {
        let sheet = parse_sheet_shared(
            source,
            range,
            self.sheet_url_data(base_url),
            media,
            &self.shared_lock,
            self.quirks_mode,
        );
        self.share_media_lists(&sheet);
        sheet
    }

    /// Replace the media list of every `@media` rule in `sheet` with the page's list for the
    /// same text, so equal texts keep one list. Lists are never written in place.
    fn share_media_lists(&self, sheet: &Stylesheet) {
        let guard = self.shared_lock.read();
        let rules = sheet.contents.read_with(&guard).rules.clone();
        drop(guard);
        self.share_media_lists_in(&rules);
    }

    fn share_media_lists_in(&self, rules: &ServoArc<Locked<CssRules>>) {
        let guard = self.shared_lock.read();
        let mut found = Vec::new();
        let mut children = Vec::new();
        let mut text = String::new();
        {
            let contents = rules.read_with(&guard);
            for (index, rule) in contents.0.iter().enumerate() {
                if let CssRule::Media(media) = rule {
                    text.clear();
                    let _ = media
                        .media_queries
                        .read_with(&guard)
                        .to_css(&mut CssWriter::new(&mut text));
                    let shared = {
                        let mut cache = self.media_lists.borrow_mut();
                        match cache.get(text.as_str()) {
                            Some(list) => list.clone(),
                            None => {
                                let list = media.media_queries.clone();
                                // A page that writes ever new conditions must not grow this
                                // for good. A list left out is only not shared.
                                if cache.len() < MAX_SHARED_MEDIA_LISTS {
                                    cache.insert(text.as_str().into(), list.clone());
                                }
                                list
                            }
                        }
                    };
                    if !ServoArc::ptr_eq(&shared, &media.media_queries) {
                        found.push((index, shared));
                    }
                }
                children.extend(Self::child_rule_lists(rule, &guard));
            }
        }
        drop(guard);
        if !found.is_empty() {
            let mut guard = self.shared_lock.write();
            let rules = rules.write_with(&mut guard);
            for (index, shared) in found {
                let CssRule::Media(media) = &mut rules.0[index] else {
                    continue;
                };
                if let Some(rule) = ServoArc::get_mut(media) {
                    rule.media_queries = shared;
                } else {
                    *media = ServoArc::new(MediaRule {
                        media_queries: shared,
                        rules: media.rules.clone(),
                        source_location: media.source_location,
                    });
                }
            }
        }
        for child in children {
            self.share_media_lists_in(&child);
        }
    }

    fn child_rule_lists(
        rule: &CssRule,
        guard: &SharedRwLockReadGuard,
    ) -> Vec<ServoArc<Locked<CssRules>>> {
        let list = match rule {
            CssRule::Style(rule) => rule.read_with(guard).rules.clone(),
            CssRule::Media(rule) => Some(rule.rules.clone()),
            CssRule::Container(rule) => Some(rule.rules.clone()),
            CssRule::Supports(rule) => Some(rule.rules.clone()),
            CssRule::Page(rule) => Some(rule.read_with(guard).rules.clone()),
            CssRule::Document(rule) => Some(rule.rules.clone()),
            CssRule::LayerBlock(rule) => Some(rule.rules.clone()),
            CssRule::Scope(rule) => Some(rule.rules.clone()),
            CssRule::StartingStyle(rule) => Some(rule.rules.clone()),
            CssRule::AppearanceBase(rule) => Some(rule.rules.clone()),
            _ => None,
        };
        list.into_iter().collect()
    }

    /// Parse and append an author CSS stylesheet into Stylo.
    pub fn add_author_stylesheet(&mut self, css: &str) {
        self.settle_style_elements();
        let (arc, references) = self.build_stylesheet(css, None, None);
        self.note_attr_references(references);
        let features = self.selector_features(&arc);
        self.note_end_reach(features);
        let guard = self.shared_lock.read();
        self.stylist
            .append_stylesheet(DocumentStyleSheet(arc.clone()), &guard);
        drop(guard);
        self.author_stylesheets.push(AuthorSheetEntry {
            sheet: arc,
            owner: None,
            media: None,
            disabled: false,
            has_has_selector: features.has_relative,
            has_sibling_selector: features.has_sibling,
            rule_texts: None,
            load: 0,
        });
        self.recompute_selector_features();
        self.full_restyle_needed = true;
        self.damage
            .insert(Damage::STYLE | Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
        self.bump_style_epoch();
    }

    /// Iterate over the document's author stylesheets in cascade order. Call it only after
    /// [`Self::settle_style_elements`] or a style resolution: it cannot parse a pending sheet.
    pub fn author_stylesheets(&self) -> impl Iterator<Item = &ServoArc<Stylesheet>> {
        debug_assert!(!self.has_pending_style_elements(), "unsettled sheets");
        self.author_stylesheets.iter().map(|entry| &entry.sheet)
    }

    /// The `@counter-style` rules in effect in `tree`, a shadow root or the document. Stylo applied
    /// media, disabled sheets and layer order when styles were last resolved.
    fn counter_styles_in(
        &self,
        tree: NodeId,
    ) -> &LayerOrderedMap<ServoArc<Locked<CounterStyleRule>>> {
        let data = match self.shadow_root_data(tree) {
            Some(shadow) => &*shadow.cascade_data,
            None => self
                .stylist
                .cascade_data()
                .borrow_for_origin(Origin::Author),
        };
        &data.extra_data().counter_styles
    }

    /// Whether any `@counter-style` rule of the document's author sheets is in effect. Shadow trees
    /// do not count, because `has_shadow_counter_style_rules` asks for those.
    pub fn has_counter_style_rules(&self) -> bool {
        !self.counter_styles_in(self.root).is_empty()
    }

    /// Whether any shadow tree has a `@counter-style` rule. Only then can one name mean different
    /// rules, and only then does it matter which tree uses it.
    pub fn has_shadow_counter_style_rules(&self) -> bool {
        (0..self.shadows.len() as u32)
            .filter_map(|index| self.shadows.get(index))
            .any(|shadow| !shadow.cascade_data.extra_data().counter_styles.is_empty())
    }

    /// The tree with the author rule that `name` means in `scope`: that tree itself, or the nearest
    /// one around it that has a rule. `None` leaves the name to the built-in styles.
    pub fn counter_style_tree(&self, name: &style::Atom, scope: NodeId) -> Option<NodeId> {
        let mut tree = scope;
        while self.counter_styles_in(tree).get(name).is_none() {
            let host = self.shadow_root_data(tree)?.host;
            tree = self.containing_shadow_root_id(host).unwrap_or(self.root);
        }
        Some(tree)
    }

    /// The author rule for `name` in `tree` itself, which `counter_style_tree` finds. It is a copy,
    /// because a caller that resolves `extends` holds several rules at once.
    pub fn counter_style_rule(&self, name: &style::Atom, tree: NodeId) -> Option<CounterStyleRule> {
        let rule = self.counter_styles_in(tree).get(name)?;
        let guard = self.shared_lock.read();
        Some(rule.read_with(&guard).clone())
    }

    /// Return the media attribute text stored for author stylesheet `index`.
    pub fn author_stylesheet_media(&self, index: usize) -> Option<&str> {
        self.author_stylesheets
            .get(index)
            .and_then(|entry| entry.media.as_deref())
    }

    /// Return the URL a `<link rel=stylesheet>` was last requested with.
    pub fn linked_stylesheet_url(&self, node: NodeId) -> Option<&str> {
        self.rare_doc
            .as_deref()
            .and_then(|rare| rare.linked_stylesheet_urls.get(&node))
            .map(String::as_str)
    }

    /// Record the URL a `<link rel=stylesheet>` was requested with.
    pub fn set_linked_stylesheet_url(&mut self, node: NodeId, url: &str) {
        if url.is_empty() {
            if let Some(rare) = self.rare_doc.as_mut() {
                rare.linked_stylesheet_urls.remove(&node);
            }
            return;
        }
        self.rare_doc_mut()
            .linked_stylesheet_urls
            .insert(node, url.to_owned());
    }

    /// Natural size of the `list-style-image` at `url`, `None` until it has loaded. Box
    /// construction needs it to choose between the image and the `list-style-type` marker.
    pub fn marker_image_size(&self, url: &str) -> Option<NaturalSize> {
        self.rare_doc.as_ref()?.marker_image_sizes.get(url).copied()
    }

    /// Record a loaded `list-style-image`. Returns whether that is news, in which case the
    /// damage rebuilds the list items, since no node is dirty when an image arrives.
    pub fn set_marker_image_size(&mut self, url: &str, size: NaturalSize) -> bool {
        if self.marker_image_size(url) == Some(size) {
            return false;
        }
        self.rare_doc_mut()
            .marker_image_sizes
            .insert(url.to_owned(), size);
        self.mark_preserve_damage();
        self.mark_damage(Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
        true
    }

    /// Natural size of a `content: url()` image at `url`, `None` until it has loaded. Box
    /// construction makes a replaced box for each loaded piece and none for the others.
    pub fn content_image_size(&self, url: &str) -> Option<NaturalSize> {
        self.rare_doc
            .as_ref()?
            .content_image_sizes
            .get(url)
            .copied()
    }

    /// Record a loaded `content: url()` image. Returns whether that is news, in which case
    /// the damage rebuilds the boxes that the image belongs to.
    pub fn set_content_image_size(&mut self, url: &str, size: NaturalSize) -> bool {
        if self.content_image_size(url) == Some(size) {
            return false;
        }
        self.rare_doc_mut()
            .content_image_sizes
            .insert(url.to_owned(), size);
        self.mark_preserve_damage();
        self.mark_damage(Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
        true
    }

    /// Whether the stylesheet owned by `node` is disabled, `None` if it owns none. A changed
    /// `<style>` gets a new sheet with a state of its own, so that one is made first.
    pub fn stylesheet_disabled(&mut self, node: NodeId) -> Option<bool> {
        self.settle_style_elements();
        let mut entries = self.author_stylesheets.iter();
        let entry = entries.find(|entry| entry.owner == Some(node));
        entry
            .map(|entry| entry.disabled)
            .or_else(|| Some(self.shadow_sheet(node)?.1 .0.disabled()))
    }

    /// Enable or disable the stylesheet owned by `node` in the cascade.
    pub fn set_stylesheet_disabled(&mut self, node: NodeId, disabled: bool) -> bool {
        self.settle_style_elements();
        let Some(index) = self
            .author_stylesheets
            .iter()
            .position(|entry| entry.owner == Some(node))
        else {
            return self.set_shadow_sheet_disabled(node, disabled);
        };
        let is_local = self.is_local_sheet(&self.author_stylesheets[index]);
        let entry = &mut self.author_stylesheets[index];
        if entry.disabled == disabled {
            return true;
        }
        entry.disabled = disabled;
        entry.sheet.set_disabled(disabled);
        let origins = style::stylesheets::OriginSet::ORIGIN_AUTHOR
            | style::stylesheets::OriginSet::ORIGIN_USER
            | style::stylesheets::OriginSet::ORIGIN_USER_AGENT;
        self.stylist.force_stylesheet_origins_dirty(origins);
        self.full_restyle_needed = true;
        self.restyle_for_rules(is_local);
        true
    }

    fn insert_stylesheet_entry(
        &mut self,
        node: NodeId,
        css: &str,
        media: Option<&str>,
        index: usize,
        base_url: Option<&Url>,
        arrival: SheetArrival,
    ) -> bool {
        let (sheet, references) = self.build_stylesheet(css, media, base_url);
        self.note_attr_references(references);
        let features = self.selector_features(&sheet);
        self.note_end_reach(features);
        let rule_texts = KnownRules::hashed(css, &sheet);
        let entry = AuthorSheetEntry {
            sheet,
            owner: Some(node),
            media: media.map(str::to_owned),
            disabled: arrival.disabled,
            has_has_selector: features.has_relative,
            has_sibling_selector: features.has_sibling,
            rule_texts,
            load: 0,
        };
        let is_local = !arrival.disabled
            && !arrival.replaced
            && media.is_none()
            && self.is_local_sheet(&entry);
        if let Some(shadow) = self.containing_shadow_root_for(node) {
            entry.sheet.set_disabled(arrival.disabled);
            let sheet = entry.sheet;
            if self.insert_shadow_sheet_for_style(shadow, node, sheet, features) {
                self.set_element_has_stylesheet(node, true);
            }
            self.restyle_for_rules(is_local);
            return true;
        }
        self.insert_parsed_stylesheet(node, entry, index);
        self.restyle_for_rules(is_local);
        true
    }

    fn insert_parsed_stylesheet(&mut self, node: NodeId, entry: AuthorSheetEntry, index: usize) {
        let sheet = DocumentStyleSheet(entry.sheet.clone());
        let insert_at = index.min(self.author_stylesheets.len());
        let before = self
            .author_stylesheets
            .get(insert_at)
            .map(|entry| DocumentStyleSheet(entry.sheet.clone()));
        self.author_stylesheets.insert(insert_at, entry);
        self.recompute_selector_features();
        let guard = self.shared_lock.read();
        match before {
            Some(before) => self.stylist.insert_stylesheet_before(sheet, before, &guard),
            None => self.stylist.append_stylesheet(sheet, &guard),
        }
        drop(guard);
        self.set_element_has_stylesheet(node, true);
    }

    /// Insert a stylesheet owned by `node` at an explicit cascade index.
    pub fn insert_stylesheet_at(
        &mut self,
        node: NodeId,
        css: &str,
        media: Option<&str>,
        index: usize,
    ) -> bool {
        if self.element(node).is_none() {
            return false;
        }
        self.settle_style_elements();
        let replaced = self.remove_stylesheet_for_node(node);
        let arrival = SheetArrival {
            disabled: false,
            replaced,
        };
        self.insert_stylesheet_entry(node, css, media, index, None, arrival)
    }

    /// Collect every `@font-face` rule from the document's author stylesheets.
    pub fn collect_font_face_rules(&mut self) -> Vec<ServoArc<Locked<FontFaceRule>>> {
        self.settle_style_elements();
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
        self.settle_style_elements();
        let (sheet, references) = self.build_stylesheet(css, None, None);
        self.note_attr_references(references);
        let features = self.selector_features(&sheet);
        self.note_end_reach(features);
        let sheet = DocumentStyleSheet(sheet);
        let guard = self.shared_lock.read();
        if let Some(data) = self.shadows.get_mut(payload) {
            data.author_stylesheets
                .append_stylesheet(sheet.clone(), &guard);
            data.sheet_owners.push((None, sheet));
            data.author_styles_dirty = true;
        }
        drop(guard);
        self.note_shadow_features(shadow_root, None, features);
        self.note_new_rules();
    }

    /// Add an owner-tagged stylesheet (for a `<link>` element).
    pub fn add_linked_stylesheet(&mut self, node: NodeId, css: &str, media: Option<&str>) {
        if self.element(node).is_none() {
            return;
        }
        self.settle_style_elements();
        let replaced = self.remove_stylesheet_for_node(node);
        let base = self
            .linked_stylesheet_url(node)
            .and_then(|url| Url::parse(url).ok());
        let is_disabled = self.starts_disabled(node);
        let len = self.author_stylesheets.len();
        let insert_at =
            self.sheet_insert_index(node, len, |index| self.author_stylesheets[index].owner);
        let arrival = SheetArrival {
            disabled: is_disabled,
            replaced,
        };
        self.insert_stylesheet_entry(node, css, media, insert_at, base.as_ref(), arrival);
        let rare = self.rare_doc_mut();
        rare.linked_loads = rare.linked_loads.wrapping_add(1).max(1);
        let load = rare.linked_loads;
        let mut entries = self.author_stylesheets.iter_mut();
        if let Some(entry) = entries.find(|entry| entry.owner == Some(node)) {
            entry.load = load;
            entry.disabled = is_disabled;
            entry.sheet.set_disabled(is_disabled);
        }
    }

    /// Attach a stylesheet parsed earlier when its quirks mode and media list still match.
    pub fn attach_preparsed_stylesheet(
        &mut self,
        node: NodeId,
        preparsed: &PreparsedStylesheet,
        media: Option<&str>,
    ) -> bool {
        if self.element(node).is_none() {
            return false;
        }
        if self.quirks_mode != preparsed.quirks || preparsed.media.as_deref() != media {
            return false;
        }
        self.settle_style_elements();
        let replaced = self.remove_stylesheet_for_node(node);
        let sheet = preparsed.sheet.clone();
        self.share_media_lists(&sheet);
        self.note_attr_references(preparsed.references.clone());
        let features = self.selector_features(&sheet);
        self.note_end_reach(features);
        let is_disabled = self.starts_disabled(node);
        let entry = AuthorSheetEntry {
            sheet,
            owner: Some(node),
            media: media.map(str::to_owned),
            disabled: is_disabled,
            has_has_selector: features.has_relative,
            has_sibling_selector: features.has_sibling,
            rule_texts: preparsed.rule_texts.clone(),
            load: 0,
        };
        let is_local = !is_disabled && !replaced && media.is_none() && self.is_local_sheet(&entry);
        if let Some(shadow) = self.containing_shadow_root_for(node) {
            entry.sheet.set_disabled(is_disabled);
            let sheet = entry.sheet;
            if self.insert_shadow_sheet_for_style(shadow, node, sheet, features) {
                self.set_element_has_stylesheet(node, true);
            }
            self.restyle_for_rules(is_local);
            return true;
        }
        let len = self.author_stylesheets.len();
        let insert_at =
            self.sheet_insert_index(node, len, |index| self.author_stylesheets[index].owner);
        self.insert_parsed_stylesheet(node, entry, insert_at);
        self.restyle_for_rules(is_local);
        let rare = self.rare_doc_mut();
        rare.linked_loads = rare.linked_loads.wrapping_add(1).max(1);
        let load = rare.linked_loads;
        let mut entries = self.author_stylesheets.iter_mut();
        if let Some(entry) = entries.find(|entry| entry.owner == Some(node)) {
            entry.load = load;
            entry.disabled = is_disabled;
            entry.sheet.set_disabled(is_disabled);
        }
        true
    }

    /// Give the stylesheet owned by `node` another media list. The new sheet shares the parsed
    /// rules, so nobody has to keep the text for a `media` that changes after the load.
    pub fn set_linked_stylesheet_media(&mut self, node: NodeId, media: Option<&str>) -> bool {
        self.settle_style_elements();
        if let Some(shadow) = self.containing_shadow_root_for(node) {
            return self.set_shadow_linked_media(shadow, node, media);
        }
        let mut entries = self.author_stylesheets.iter();
        let Some(old) = entries.find(|entry| entry.owner == Some(node)) else {
            return false;
        };
        let guard = self.shared_lock.read();
        let contents = old.sheet.contents.read_with(&guard).clone();
        drop(guard);
        let entry = AuthorSheetEntry {
            sheet: ServoArc::new(Stylesheet {
                contents: self.shared_lock.wrap(contents),
                shared_lock: self.shared_lock.clone(),
                media: self.parse_media_list(media),
                disabled: AtomicBool::new(old.disabled),
            }),
            owner: Some(node),
            media: media.map(str::to_owned),
            disabled: old.disabled,
            has_has_selector: old.has_has_selector,
            has_sibling_selector: old.has_sibling_selector,
            rule_texts: None,
            load: old.load,
        };
        self.remove_stylesheet_for_node(node);
        let len = self.author_stylesheets.len();
        let insert_at =
            self.sheet_insert_index(node, len, |index| self.author_stylesheets[index].owner);
        self.insert_parsed_stylesheet(node, entry, insert_at);
        self.restyle_for_new_sheet();
        true
    }

    /// Give the sheet of a `<link>` in `shadow` another media list, keeping its parsed rules.
    fn set_shadow_linked_media(
        &mut self,
        shadow: NodeId,
        node: NodeId,
        media: Option<&str>,
    ) -> bool {
        let Some((_, old)) = self.shadow_sheet(node) else {
            return false;
        };
        let guard = self.shared_lock.read();
        let contents = old.0.contents.read_with(&guard).clone();
        drop(guard);
        let sheet = ServoArc::new(Stylesheet {
            contents: self.shared_lock.wrap(contents),
            shared_lock: self.shared_lock.clone(),
            media: self.parse_media_list(media),
            disabled: AtomicBool::new(old.0.disabled()),
        });
        let features = self.selector_features(&sheet);
        self.note_end_reach(features);
        self.remove_shadow_sheet_for_node(shadow, node);
        if self.insert_shadow_sheet_for_style(shadow, node, sheet, features) {
            self.set_element_has_stylesheet(node, true);
        }
        self.restyle_for_new_sheet();
        true
    }

    /// Call `visit` for every node that owns a stylesheet; stop early when it returns true.
    fn any_stylesheet_owner(&self, mut visit: impl FnMut(NodeId) -> bool) -> bool {
        for entry in &self.author_stylesheets {
            if let Some(owner) = entry.owner {
                if visit(owner) {
                    return true;
                }
            }
        }
        if let Some(rare) = self.rare_doc.as_deref() {
            for &owner in &rare.pending_style_elements {
                if visit(owner) {
                    return true;
                }
            }
        }
        if !self.has_shadow_roots() {
            return false;
        }
        for data in (0..self.shadows.len() as u32).filter_map(|index| self.shadows.get(index)) {
            for &(owner, _) in &data.sheet_owners {
                if let Some(owner) = owner {
                    if visit(owner) {
                        return true;
                    }
                }
            }
        }
        false
    }

    /// Whether an HTML `<style>` element under `root` owns a stylesheet.
    pub fn has_owned_style_under(&self, root: NodeId, include_root: bool) -> bool {
        self.any_stylesheet_owner(|owner| {
            is_style_element(self, owner) && self.is_descendant_of(owner, root, include_root)
        })
    }

    fn has_owned_stylesheet_under(&self, root: NodeId, include_root: bool) -> bool {
        self.any_stylesheet_owner(|owner| self.is_descendant_of(owner, root, include_root))
    }

    /// Whether `node` has a stylesheet in the document or a shadow root, or gets one as soon as
    /// something reads the sheets.
    pub fn owns_stylesheet(&self, node: NodeId) -> bool {
        self.is_style_pending(node)
            || self
                .element(node)
                .is_some_and(|el| el.flags & EL_HAS_STYLESHEET != 0)
    }

    /// Remove every stylesheet owned by `node` from the document or its shadow root.
    pub fn remove_stylesheet_for_node(&mut self, node: NodeId) -> bool {
        let was_pending = self.forget_pending_style(node);
        let was_deferred = self.forget_deferred_style(node);
        if let Some(rare) = self.rare_doc.as_mut() {
            rare.edited_links.remove(&node);
        }
        self.remove_parsed_stylesheet(node) || was_pending || was_deferred
    }

    fn remove_parsed_stylesheet(&mut self, node: NodeId) -> bool {
        let has_sheet = self
            .element(node)
            .is_some_and(|el| el.flags & EL_HAS_STYLESHEET != 0);
        if !has_sheet {
            return false;
        }
        let mut removed = false;
        let mut removed_shadow = false;
        let mut is_local = true;
        let guard = self.shared_lock.read();
        let mut index = 0;
        while index < self.author_stylesheets.len() {
            if self.author_stylesheets[index].owner == Some(node) {
                let entry = self.author_stylesheets.remove(index);
                is_local &= self.is_local_sheet(&entry);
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
                    removed_shadow = true;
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
            self.damage.insert(Damage::STYLE);
            if removed_shadow || !is_local {
                self.damage
                    .insert(Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
                self.bump_style_epoch();
            }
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

    fn collect_element_text(&self, node: NodeId) -> Cow<'_, str> {
        let is_text = |id: NodeId| {
            self.links(id)
                .is_some_and(|links| links.kind == NodeKind::Text)
        };
        let first = self.links(node).and_then(|links| links.first_child());
        if let Some(first) = first {
            let has_next = self
                .links(first)
                .and_then(|links| links.next_sibling)
                .is_some();
            if is_text(first) && !has_next {
                return Cow::Borrowed(self.text(first).unwrap_or(""));
            }
        }
        let mut css = String::new();
        let mut child = first;
        while let Some(id) = child {
            if is_text(id) {
                css.push_str(self.text(id).unwrap_or(""));
            }
            child = self.links(id).and_then(|links| links.next_sibling);
        }
        Cow::Owned(css)
    }

    fn is_connected_to_root(&self, node: NodeId) -> bool {
        let mut current = Some(node);
        while let Some(id) = current {
            if id == self.root {
                return true;
            }
            if self.is_template_contents(id) {
                return false;
            }
            if self
                .links(id)
                .is_some_and(|links| links.kind == NodeKind::ShadowRoot)
            {
                return false;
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
        let mut child = self.links(parent).and_then(|links| links.first_child());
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

    /// Share a parsed inline `<style>` cache with the documents that parse the same HTML.
    pub(crate) fn set_inline_style_cache(&mut self, cache: Rc<RefCell<InlineStyleCache>>) {
        self.rare_doc_mut().inline_style_cache = Some(cache);
    }

    fn inline_style_cache(&self) -> Option<Rc<RefCell<InlineStyleCache>>> {
        self.rare_doc.as_ref()?.inline_style_cache.clone()
    }

    /// Forget the cached inline `<style>` sheets, before one of them changes in place.
    fn clear_inline_style_cache(&self) {
        if let Some(cache) = self.inline_style_cache() {
            cache.borrow_mut().sheets.clear();
        }
    }

    /// Parse an inline `<style>` sheet through the shared cache when the document has one.
    fn cached_inline_stylesheet(
        &self,
        css: &str,
        media: Option<&str>,
        base: Option<&Url>,
    ) -> Option<PreparsedStylesheet> {
        let cache = self.inline_style_cache()?;
        let base_url = base.unwrap_or_else(|| self.base_url());
        let key = InlineStyleCache::key(css, media, base_url);
        if let Some(mut sheet) = cache.borrow().get(&key, self.quirks_mode) {
            // A hit gets its own sheet, so that disabling or editing one `<style>` leaves the
            // other alone.
            sheet.sheet = ServoArc::new(Stylesheet::clone(&sheet.sheet));
            return Some(sheet);
        }
        let sheet =
            Self::preparse_external_stylesheet(css, Some(base_url), media, self.quirks_mode);
        cache.borrow_mut().insert(key, sheet.clone());
        Some(sheet)
    }

    /// Parse a closed `<style>` element now when the document shares a stream cache, so that the
    /// end of the stream does not parse its CSS again.
    pub(crate) fn settle_streamed_style(&mut self, node: NodeId) {
        if self.inline_style_cache().is_none() || self.collect_element_text(node).is_empty() {
            return;
        }
        self.settle_style_elements();
    }

    /// Note that the text, media, type or place of a `<style>` element changed. Its sheet waits for
    /// the next reader: scripts write thousands of rules, one by one, between two reads.
    pub fn update_style_element(&mut self, node: NodeId) {
        if !is_style_element(self, node) {
            return;
        }
        self.bump_style_text_epoch();
        if !self.style_element_applies(node) {
            self.remove_stylesheet_for_node(node);
            return;
        }
        self.queue_sheet(node);
    }

    fn queue_sheet(&mut self, node: NodeId) {
        let pending = &mut self.rare_doc_mut().pending_style_elements;
        if !pending.contains(&node) {
            pending.push(node);
        }
        self.damage.insert(Damage::STYLE);
    }

    /// Parse the sheets of the `<style>` elements and links that changed. Every reader of the sheet
    /// lists goes through this first, and so does every change to what a parse depends on.
    pub fn settle_style_elements(&mut self) {
        if !self.has_pending_style_elements() {
            return;
        }
        // Taken from the end one at a time, so that a panic in a parse loses only that sheet. The
        // reversal keeps the order of the changes, in which a sheet mostly goes last in its list.
        self.rare_doc_mut().pending_style_elements.reverse();
        while let Some(node) = self.rare_doc_mut().pending_style_elements.pop() {
            if self.linked_sheet(node).is_some() || self.style_element_applies(node) {
                if self.style_media_is_deferred(node) {
                    self.defer_media_style_element(node);
                } else {
                    self.forget_deferred_style(node);
                    self.parse_owned_sheet(node, false);
                }
            }
        }
    }

    /// Whether a `<style>` has a static media type that cannot match the current device.
    fn style_media_is_deferred(&self, node: NodeId) -> bool {
        self.is_style_element(node)
            && self.linked_sheet(node).is_none()
            && self.containing_shadow_root_for(node).is_none()
            && self.media_attr_excludes_current_media(self.attr(node, &local_name!("media")))
    }

    /// Whether every media query of a static `media` attribute is a known media type that fails.
    fn media_attr_excludes_current_media(&self, media: Option<&str>) -> bool {
        let Some(media) = media else {
            return false;
        };
        let print = self.is_print_media();
        let mut any = false;
        for query in media.split(',') {
            let mut words = query.split_ascii_whitespace();
            let Some(first) = words.next() else {
                return false;
            };
            let (negated, kind) = if first.eq_ignore_ascii_case("not") {
                let Some(kind) = words.next() else {
                    return false;
                };
                (true, kind)
            } else if first.eq_ignore_ascii_case("only") {
                let Some(kind) = words.next() else {
                    return false;
                };
                (false, kind)
            } else {
                (false, first)
            };
            if words.next().is_some() {
                return false;
            }
            let matches = if kind.eq_ignore_ascii_case("all") {
                true
            } else if kind.eq_ignore_ascii_case("print") {
                print
            } else if kind.eq_ignore_ascii_case("screen") {
                !print
            } else if kind.eq_ignore_ascii_case("speech") {
                false
            } else {
                return false;
            };
            if matches != negated {
                return false;
            }
            any = true;
        }
        any
    }

    /// Give a deferred `<style>` an empty sheet at its place, keeping its media and state.
    fn defer_media_style_element(&mut self, node: NodeId) {
        let media = self.attr(node, &local_name!("media")).map(str::to_owned);
        let disabled = self.starts_disabled(node);
        let sheet = self.placeholder_media_sheet(media.as_deref(), disabled);
        self.remove_parsed_stylesheet(node);
        let entry = AuthorSheetEntry {
            sheet,
            owner: Some(node),
            media,
            disabled,
            has_has_selector: false,
            has_sibling_selector: false,
            rule_texts: None,
            load: 0,
        };
        let len = self.author_stylesheets.len();
        let insert_at =
            self.sheet_insert_index(node, len, |index| self.author_stylesheets[index].owner);
        self.insert_parsed_stylesheet(node, entry, insert_at);
        let deferred = &mut self.rare_doc_mut().deferred_media_style_elements;
        if !deferred.contains(&node) {
            deferred.push(node);
        }
        self.restyle_for_new_sheet();
    }

    fn placeholder_media_sheet(&self, media: Option<&str>, disabled: bool) -> ServoArc<Stylesheet> {
        let contents = style::stylesheets::StylesheetContents::from_str(
            "",
            self.url_extra_data.clone(),
            Origin::Author,
            &self.shared_lock,
            None,
            None,
            self.quirks_mode,
            AllowImportRules::No,
            None,
        );
        ServoArc::new(Stylesheet {
            contents: self.shared_lock.wrap(contents),
            shared_lock: self.shared_lock.clone(),
            media: self.parse_media_list(media),
            disabled: AtomicBool::new(disabled),
        })
    }

    /// Parse the deferred `<style>` sheets that the new media type now lets match.
    fn reparse_deferred_media_styles(&mut self) {
        let deferred = std::mem::take(&mut self.rare_doc_mut().deferred_media_style_elements);
        for node in deferred {
            if self.is_style_pending(node) {
                self.rare_doc_mut().deferred_media_style_elements.push(node);
                continue;
            }
            let excludes =
                self.media_attr_excludes_current_media(self.attr(node, &local_name!("media")));
            if excludes {
                self.rare_doc_mut().deferred_media_style_elements.push(node);
            } else if self.is_style_element(node) && self.style_element_applies(node) {
                self.parse_owned_sheet(node, true);
            }
        }
    }

    fn forget_deferred_style(&mut self, node: NodeId) -> bool {
        let Some(rare) = self.rare_doc.as_mut() else {
            return false;
        };
        let deferred = &mut rare.deferred_media_style_elements;
        let Some(index) = deferred.iter().position(|&id| id == node) else {
            return false;
        };
        deferred.remove(index);
        true
    }

    fn has_pending_style_elements(&self) -> bool {
        self.rare_doc
            .as_deref()
            .is_some_and(|rare| !rare.pending_style_elements.is_empty())
    }

    fn is_style_pending(&self, node: NodeId) -> bool {
        self.rare_doc
            .as_deref()
            .is_some_and(|rare| rare.pending_style_elements.contains(&node))
    }

    fn forget_pending_style(&mut self, node: NodeId) -> bool {
        let Some(rare) = self.rare_doc.as_mut() else {
            return false;
        };
        let pending = &mut rare.pending_style_elements;
        let index = pending.iter().position(|&id| id == node);
        index.map(|index| pending.remove(index)).is_some()
    }

    fn style_element_applies(&self, node: NodeId) -> bool {
        let is_css = self.attr(node, &local_name!("type")).is_none_or(|value| {
            let value = value.trim();
            value.is_empty() || value.eq_ignore_ascii_case("text/css")
        });
        is_css
            && (self.containing_shadow_root_for(node).is_some() || self.is_connected_to_root(node))
    }

    fn restyle_for_new_sheet(&mut self) {
        self.full_restyle_needed = true;
        self.note_new_rules();
    }

    /// All that changed rules of a shadow tree need. The next style resolution finds the tree by
    /// itself, and restyles only what they can match.
    pub(crate) fn note_new_rules(&mut self) {
        self.damage
            .insert(Damage::STYLE | Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
        self.bump_style_epoch();
    }

    /// Restyle for rules that came or went. A resolution without any damage counts as a tick of an
    /// animation, and those do not report which boxes the new styles need.
    fn restyle_for_rules(&mut self, is_local: bool) {
        if is_local {
            self.damage.insert(Damage::STYLE);
        } else {
            self.restyle_for_new_sheet();
        }
    }

    fn parse_owned_sheet(&mut self, node: NodeId, keep_disabled: bool) {
        let starts_disabled = if keep_disabled {
            self.author_stylesheets
                .iter()
                .find(|entry| entry.owner == Some(node))
                .is_some_and(|entry| entry.disabled)
        } else {
            self.linked_sheet(node).is_none() && self.starts_disabled(node)
        };
        self.buffer_style_text(node);
        let source = self.sheet_source(node);
        if let Some(change) = self.rule_change(node, &source) {
            drop(source);
            self.apply_rule_change(change);
            self.trim_style_text(node);
            return;
        }
        let linked_rules::SheetSource { css, media, base } = source;
        // An edit leaves a linked sheet what it was: disabled or not, and in the document's list
        // even if the link is in a shadow tree.
        let linked = self.linked_sheet(node);
        let linked = linked.map(|entry| (entry.load, entry.disabled));
        let (load, is_disabled) = linked.unwrap_or((0, starts_disabled));
        let shadow = match load {
            0 => self.containing_shadow_root_for(node),
            _ => None,
        };
        let inline = (load == 0)
            .then(|| self.cached_inline_stylesheet(&css, media.as_deref(), base.as_ref()))
            .flatten();
        let (sheet, references, hashed_rules, buffered, css) = match inline {
            Some(preparsed) => {
                let sheet = preparsed.sheet.clone();
                self.share_media_lists(&sheet);
                drop(css);
                (
                    sheet,
                    preparsed.references.clone(),
                    preparsed.rule_texts,
                    None,
                    Cow::Borrowed(""),
                )
            }
            None => match css {
                Cow::Borrowed(text) if text.len() >= 256 => {
                    let (sheet, references, source, range) =
                        self.parse_buffered_sheet(node, media.as_deref(), base.as_ref());
                    (
                        sheet,
                        references,
                        None,
                        Some((source, range)),
                        Cow::Borrowed(""),
                    )
                }
                css => {
                    let (sheet, references) =
                        self.build_stylesheet(&css, media.as_deref(), base.as_ref());
                    (sheet, references, None, None, css)
                }
            },
        };
        sheet.set_disabled(is_disabled);
        let features = self.selector_features(&sheet);
        let is_page_text = self.full_restyle_needed && load == 0;
        let rule_texts = if shadow.is_none() && is_page_text {
            Some(KnownRules::Written(self.style_text_spans(node)))
        } else {
            let sheet_text = match &buffered {
                Some((source, range)) => &source[range.clone()],
                None => css.as_ref(),
            };
            hashed_rules.or_else(|| KnownRules::hashed(sheet_text, &sheet))
        };
        drop(css);
        // The sheet reads these spans later, so an edit of the text must not change them.
        if let Some(KnownRules::Written(spans)) = &rule_texts {
            for &span in spans {
                self.text_buf.mark_shared(span);
            }
        }
        self.note_end_reach(features);
        self.note_attr_references(references);
        self.trim_style_text(node);
        if let Some(shadow) = shadow {
            let replaced = self.remove_shadow_sheet_for_node(shadow, node);
            let entry = AuthorSheetEntry {
                sheet: sheet.clone(),
                owner: Some(node),
                media: None,
                disabled: is_disabled,
                has_has_selector: features.has_relative,
                has_sibling_selector: features.has_sibling,
                rule_texts,
                load,
            };
            let is_local =
                !is_disabled && !replaced && media.is_none() && self.is_local_sheet(&entry);
            if self.insert_shadow_sheet_for_style(shadow, node, sheet, features) {
                self.set_element_has_stylesheet(node, true);
            }
            self.restyle_for_rules(is_local);
            return;
        }
        self.remove_parsed_stylesheet(node);
        let entry = AuthorSheetEntry {
            sheet,
            owner: Some(node),
            media,
            disabled: is_disabled,
            has_has_selector: features.has_relative,
            has_sibling_selector: features.has_sibling,
            rule_texts,
            load,
        };
        let is_local = !is_disabled && entry.media.is_none() && self.is_local_sheet(&entry);
        let len = self.author_stylesheets.len();
        let insert_at =
            self.sheet_insert_index(node, len, |index| self.author_stylesheets[index].owner);
        self.insert_parsed_stylesheet(node, entry, insert_at);
        self.restyle_for_rules(is_local);
    }

    // collect_element_text borrows only a single text child, buffered before parsing.
    fn parse_buffered_sheet(
        &mut self,
        node: NodeId,
        media: Option<&str>,
        base: Option<&Url>,
    ) -> (
        ServoArc<Stylesheet>,
        attr_references::AttrReferences,
        Arc<str>,
        std::ops::Range<usize>,
    ) {
        let [span] = self.style_text_spans(node)[..] else {
            unreachable!("borrowed sheet text has one span")
        };
        let css = self.text_buf.get(span);
        let scan = css_compat::SheetScan::of(css);
        let rewritten = css_compat::rewrite_legacy_widget_pseudo_rules(css, &scan.thumb_at);
        let (source, range) = self.text_buf.sheet_source(span, rewritten);
        let sheet = self.parse_sheet_source(source.clone(), range.clone(), media, base);
        (sheet, scan.attr_references, source, range)
    }

    /// Give back the space that the text of a `<style>` keeps for more rules. Each append may have
    /// doubled it, and the parse that just ran cost more than this copy.
    fn trim_style_text(&mut self, node: NodeId) {
        for span in self.style_text_spans(node) {
            self.text_buf.trim(span);
        }
    }

    /// Move short inline text children of a `<style>` into the text buffer before its sheet is
    /// built, because the rule hash needs their spans.
    fn buffer_style_text(&mut self, node: NodeId) {
        let mut child = self.links(node).and_then(|links| links.first_child());
        while let Some(id) = child {
            child = self.links(id).and_then(|links| links.next_sibling);
            let Some(links) = self.links(id).cloned() else {
                continue;
            };
            if links.kind != NodeKind::Text || !links.is_inline_text() {
                continue;
            }
            let text = links.inline_text().unwrap_or("").to_owned();
            let span = self.text_buf.push(&text);
            if let Some(slot) = self.links_mut(id) {
                slot.set_text_span(span);
            }
        }
    }

    /// Where the text of a `<style>` is, in the pieces that `collect_element_text` joins. A later
    /// change of the sheet needs the old text, and a copy would double what the sheet takes.
    fn style_text_spans(&self, node: NodeId) -> Vec<TextSpan> {
        let mut spans = Vec::new();
        let mut child = self.links(node).and_then(|links| links.first_child());
        while let Some(id) = child {
            child = self.links(id).and_then(|links| links.next_sibling);
            let Some(links) = self.links(id) else {
                continue;
            };
            if links.kind != NodeKind::Text {
                continue;
            }
            if let Some(span) = links.text_span() {
                spans.push(span);
            }
        }
        spans
    }

    fn insert_shadow_sheet_for_style(
        &mut self,
        shadow: NodeId,
        node: NodeId,
        arc: ServoArc<Stylesheet>,
        features: SelectorFeatures,
    ) -> bool {
        let Some(payload) = self.shadow_payload_idx(shadow) else {
            return false;
        };
        let sheet = DocumentStyleSheet(arc);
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
        self.note_shadow_features(shadow, Some(node), features);
        true
    }

    fn remove_all_stylesheets_in_subtree(&mut self, root: NodeId) {
        let mut owners = Vec::new();
        self.any_stylesheet_owner(|owner| {
            if self.is_descendant_of(owner, root, true) && !owners.contains(&owner) {
                owners.push(owner);
            }
            false
        });
        for owner in owners {
            self.remove_stylesheet_for_node(owner);
        }
    }

    fn update_style_elements_in_subtree(&mut self, root: NodeId) {
        if self.rare_doc.as_ref().map_or(0, |rare| rare.style_elements) == 0 {
            return;
        }
        if !is_style_element(self, root)
            && self
                .links(root)
                .and_then(|links| links.first_child())
                .is_none()
        {
            return;
        }
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            if is_style_element(self, id) {
                self.update_style_element(id);
            }
            self.push_children(id, &mut stack);
        }
    }

    fn containing_shadow_root_for(&self, node: NodeId) -> Option<NodeId> {
        flat_tree::containing_shadow_root(self, node)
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
            current = if let Some(&slot) = self.assigned_slot.get(&id) {
                Some(slot)
            } else if let Some(parent_id) = links.parent {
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
        self.insert_node(parent, child, InsertPos::Tail)
    }

    /// Insert `child` under `parent` at `pos`, detaching it from any prior parent.
    fn insert_node(&mut self, parent: NodeId, child: NodeId, pos: InsertPos) -> bool {
        if !self.can_link_child(parent, child) {
            return false;
        }
        let old_parent = self.links(child).and_then(|links| links.parent);
        let old_removed = old_parent.map(|_| self.removed_child(child));
        let old_neighbors = old_parent.map(|old| self.neighbors_before_removal(old, child));
        let leaves_field = old_parent.is_some_and(|old| self.is_text_of_field(old, child));
        let removed_boxes = old_parent.is_some() && !leaves_field && self.node_makes_boxes(child);
        if old_parent.is_some() {
            self.invalidate_relative_selectors_for_removal(child);
            self.drop_style_snapshots_in_subtree(child);
        }
        self.detach_links(child);
        self.purge_slot_maps_for_subtree(child);
        if old_parent.is_some() {
            self.remove_all_stylesheets_in_subtree(child);
        }
        match pos {
            InsertPos::Tail => self.link_child_at_tail(parent, child),
            InsertPos::Before(reference) => self.link_before(reference, child),
        }
        self.adjust_connected_styles_on_insert(old_parent, parent, child);
        self.mark_slots_dirty(parent, child);
        if let Some(old) = old_parent {
            self.mark_slots_dirty(old, child);
        }
        self.refresh_inserted_inherited_states(parent, child);
        self.note_form_validity_insert(parent, old_parent, child);
        let skip_option_refresh = old_parent.is_none()
            && self.is_html_tag(parent, &local_name!("select"))
            && self.is_html_tag(child, &local_name!("option"))
            && !self.node_in_disabled_form_context(parent);
        if !skip_option_refresh && self.element(child).is_some() {
            self.refresh_element_state(child);
        }
        self.mark_child_inserted(parent, child);
        if let Some(old) = old_parent {
            self.mark_child_removed(old, child, old_neighbors.unwrap_or_default());
        }
        self.invalidate_relative_selectors_for_insertion(child);
        self.after_child_list_change(parent, old_parent, child);
        self.update_control_after_child_insert(parent, child);
        if let Some(old) = old_parent {
            self.update_control_after_child_remove(old, child);
        }
        self.maybe_refresh_base_after_insert(child, matches!(pos, InsertPos::Tail));
        if let Some((old, removed)) = old_parent.zip(old_removed).filter(|_| !leaves_field) {
            self.note_removed_child(old, removed, removed_boxes);
        }
        if !self.is_text_of_field(parent, child) {
            match pos {
                InsertPos::Tail => self.mark_append_damage(parent, child, old_parent.is_none()),
                InsertPos::Before(_) => self.note_new_child(parent, child),
            }
        }
        self.sync_url_target_after_move(child);
        true
    }

    /// The text in `parent` if it is the only child and sure to have a box. The children of a
    /// shadow host do not count, because a slot has to take them before they show up.
    fn only_text(&self, parent: NodeId) -> Option<NodeId> {
        let is_host = self.element(parent)?.shadow_root().is_some();
        let child = self.links(parent)?.first_child()?;
        let links = self.links(child)?;
        let is_only_text = links.kind == NodeKind::Text && links.next_sibling.is_none();
        let has_box = self.text(child).is_some_and(always_makes_box);
        (is_only_text && has_box && !is_host).then_some(child)
    }

    fn emptied(&self) -> Option<Emptied> {
        self.rare_doc.as_deref()?.emptied
    }

    pub(crate) fn has_emptied_element(&self) -> bool {
        self.emptied().is_some()
    }

    /// `textContent` takes the only text out of an element to put another in, and then all boxes
    /// stay. Until that text is there, `damage` adds what taking out the first one does to them.
    fn mark_removal_damage(
        &mut self,
        parent: Option<NodeId>,
        removed: RemovedChild,
        emptied: Option<Emptied>,
        removed_boxes: bool,
    ) {
        if emptied.is_none() || self.emptied().is_some() {
            if let Some(parent) = parent {
                self.note_removed_child(parent, removed, removed_boxes);
            }
            return;
        }
        self.rare_doc_mut().emptied = emptied;
        self.keep_damage();
        self.damage.insert(Damage::TEXT);
    }

    fn mark_append_damage(&mut self, parent: NodeId, child: NodeId, was_detached: bool) {
        let is_only_text = was_detached && self.only_text(parent) == Some(child);
        let emptied = self.emptied().filter(|emptied| emptied.parent == parent);
        let Some(emptied) = emptied.filter(|_| is_only_text) else {
            self.note_new_child(parent, child);
            return;
        };
        self.rare_doc_mut().emptied = None;
        self.keep_damage();
        self.damage.insert(Damage::TEXT);
        if self.damage.contains(Damage::CONSTRUCT_BOX) {
            return;
        }
        let texts = &mut self.rare_doc_mut().replaced_texts;
        let laid_out = texts.remove(&emptied.text).unwrap_or(emptied.text);
        texts.insert(child, laid_out);
    }

    /// Texts that took the place of another since the last layout, as the node that layout saw and
    /// the node that is there now. Only meaningful while no damage asks for new boxes.
    pub fn replaced_texts(&self) -> impl Iterator<Item = (NodeId, NodeId)> + '_ {
        let rare = self.rare_doc.as_deref().into_iter();
        rare.flat_map(|rare| rare.replaced_texts.iter().map(|(&new, &old)| (old, new)))
    }

    /// Forget the replaced texts. The caller has given their boxes to the new ones, and the old
    /// nodes may be in use elsewhere by the next layout.
    pub fn clear_replaced_texts(&mut self) {
        if let Some(rare) = self.rare_doc.as_deref_mut() {
            rare.replaced_texts.clear();
        }
    }

    fn link_child_at_tail(&mut self, parent: NodeId, child: NodeId) {
        let first = self.links(parent).and_then(|links| links.first_child());
        if let Some(first) = first {
            let last = self
                .links(first)
                .and_then(|links| links.prev_sibling_raw)
                .unwrap_or(first);
            if last == first {
                if let Some(first_links) = self.links_mut(first) {
                    first_links.next_sibling = Some(child);
                    first_links.prev_sibling_raw = Some(child);
                }
            } else if let Some(last_links) = self.links_mut(last) {
                last_links.next_sibling = Some(child);
                if let Some(first_links) = self.links_mut(first) {
                    first_links.prev_sibling_raw = Some(child);
                }
            }
            if let Some(child_links) = self.links_mut(child) {
                child_links.parent = Some(parent);
                child_links.prev_sibling_raw = Some(last);
                child_links.next_sibling = None;
            }
            return;
        }
        if let Some(parent_links) = self.links_mut(parent) {
            parent_links.set_first_child(Some(child));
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
        self.insert_fresh_node(parent, child, InsertPos::Tail);
    }

    /// Insert a freshly created `child` under `parent` at `pos` without detach or damage.
    fn insert_fresh_node(&mut self, parent: NodeId, child: NodeId, pos: InsertPos) {
        if self.links(parent).is_none() || self.links(child).is_none() {
            return;
        }
        debug_assert!(self.links(child).is_some_and(|l| l.parent.is_none()));
        match pos {
            InsertPos::Tail => self.link_child_at_tail(parent, child),
            InsertPos::Before(reference) => {
                self.link_before(reference, child);
                self.forget_last_index(parent);
            }
        }
        self.mark_slots_dirty(parent, child);
        self.adjust_connected_styles_on_insert(None, parent, child);
        self.refresh_inserted_inherited_states(parent, child);
        self.note_form_validity_insert(parent, None, child);
        if self.element(child).is_some() {
            self.refresh_element_state(child);
        }
        self.mark_control_dirty_for_parent(parent);
        self.maybe_sync_inserted_selectedcontent(parent, child);
        self.maybe_refresh_base_after_insert(child, matches!(pos, InsertPos::Tail));
    }

    /// Insert `child` immediately before `reference` under `reference`'s parent.
    pub fn insert_before(&mut self, reference: NodeId, child: NodeId) -> bool {
        if reference == child {
            return false;
        }
        let Some(parent) = self.links(reference).and_then(|links| links.parent) else {
            return false;
        };
        self.insert_node(parent, child, InsertPos::Before(reference))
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
                parent_links.set_first_child(Some(child));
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
        if reference == child {
            return;
        }
        let Some(parent) = self.links(reference).and_then(|links| links.parent) else {
            return;
        };
        self.insert_fresh_node(parent, child, InsertPos::Before(reference));
    }

    /// Detach `node` from its parent without freeing it.
    pub fn detach_node(&mut self, node: NodeId) {
        let _ = self.remove_node_inner(node, None);
    }

    fn can_bulk_detach_children(&self, parent: NodeId) -> bool {
        if self.is_html_tag(parent, &local_name!("select"))
            || self.is_html_tag(parent, &local_name!("optgroup"))
            || self.is_html_tag(parent, &local_name!("textarea"))
            || self.is_html_tag(parent, &local_name!("input"))
            || self.is_html_tag(parent, &local_name!("style"))
        {
            return false;
        }
        if self.has_shadow_roots()
            || !self.assigned_slot.is_empty()
            || !self.slot_assignments.is_empty()
            || self.style_snapshots.is_some()
        {
            return false;
        }
        if let Some(rare) = self.rare_doc.as_deref() {
            if rare.has_has_selector
                || rare.contenteditable_attr_count != 0
                || rare.style_elements != 0
                || !rare.url_fragment_names.is_empty()
                || !rare.unparsed_styles.is_empty()
                || rare
                    .first_base_href
                    .is_some_and(|b| self.is_descendant_of(b, parent, false))
            {
                return false;
            }
        }
        !self.has_owned_stylesheet_under(parent, false)
    }

    /// Detach every child of `parent`, returning the detached direct children in order.
    pub fn detach_all_children(&mut self, parent: NodeId) -> Vec<NodeId> {
        let Some(first) = self.links(parent).and_then(|links| links.first_child()) else {
            return Vec::new();
        };
        let second = self.links(first).and_then(|links| links.next_sibling);
        if second.is_none() || !self.can_bulk_detach_children(parent) {
            let mut detached = Vec::new();
            while let Some(child) = self.links(parent).and_then(|links| links.first_child()) {
                self.detach_node(child);
                detached.push(child);
            }
            return detached;
        }
        let mut removed_boxes = false;
        let mut cur = Some(first);
        while let Some(child) = cur {
            if self.node_makes_boxes(child) {
                removed_boxes = true;
                break;
            }
            cur = self.links(child).and_then(|links| links.next_sibling);
        }
        let mut detached = Vec::new();
        if let Some(parent_links) = self.links_mut(parent) {
            parent_links.set_first_child(None);
        }
        let mut cur = Some(first);
        while let Some(child) = cur {
            detached.push(child);
            if let Some(links) = self.links_mut(child) {
                cur = links.next_sibling;
                links.parent = None;
                links.prev_sibling_raw = None;
                links.next_sibling = None;
            } else {
                break;
            }
        }
        for &child in &detached {
            self.mark_node_dirty(child, true, true);
        }
        self.mark_child_list_dirty(parent);
        self.restyle_for_emptied_parent(parent);
        self.note_child_change(parent, None, removed_boxes);
        detached
    }

    /// Mark what `child` changes in its new parent. The content of a text field has no boxes, so
    /// only selectors such as `:empty` can tell there.
    fn mark_child_inserted(&mut self, parent: NodeId, child: NodeId) {
        let change = ChildChange::Inserted;
        if self.is_text_of_field(parent, child) {
            self.restyle_for_child_list_change(parent, child, change);
            return;
        }
        self.mark_child_list_dirty(parent);
        self.mark_inserted_dirty(child);
        self.mark_child_list_change(parent, child, change);
    }

    /// Mark what `child` leaves behind in its old parent. A text field had no boxes for its
    /// content, so none have to go.
    fn mark_child_removed(&mut self, parent: NodeId, child: NodeId, neighbors: Neighbors) {
        let change = ChildChange::Removed(neighbors);
        if self.is_text_of_field(parent, child) {
            self.restyle_for_child_list_change(parent, child, change);
            return;
        }
        self.mark_child_list_dirty(parent);
        self.mark_child_list_change(parent, child, change);
    }

    fn emptied_by_removal(&self, text: NodeId) -> Option<Emptied> {
        let parent = self.links(text)?.parent?;
        (self.only_text(parent) == Some(text)).then_some(Emptied { parent, text })
    }

    /// Detach `node` and free its entire subtree from the arenas.
    pub fn remove_node(&mut self, node: NodeId) {
        let _ = self.remove_node_inner(node, Some(&mut |_| {}));
    }

    /// Detach and free `node`'s subtree, reporting every freed node to `on_drop`.
    pub fn remove_and_drop_node_with(
        &mut self,
        node: NodeId,
        on_drop: &mut dyn FnMut(NodeId),
    ) -> bool {
        self.remove_node_inner(node, Some(on_drop))
    }

    /// Remove `node` from its parent, freeing the subtree when `on_drop` is given.
    fn remove_node_inner(&mut self, node: NodeId, on_drop: Option<&mut dyn FnMut(NodeId)>) -> bool {
        if node == self.root || self.links(node).is_none() {
            return false;
        }
        self.flush_pending_inline_style(node);
        let old_parent = self.links(node).and_then(|links| links.parent);
        let leaves_field = old_parent.is_some_and(|old| self.is_text_of_field(old, node));
        let removed_boxes = !leaves_field && self.node_makes_boxes(node);
        let (removed, emptied) = (self.removed_child(node), self.emptied_by_removal(node));
        let old_neighbors = old_parent.map(|old| self.neighbors_before_removal(old, node));
        self.clear_states_under(node);
        self.invalidate_relative_selectors_for_removal(node);
        self.drop_style_snapshots_in_subtree(node);
        self.subtract_connected_styles(node);
        self.detach_links(node);
        self.purge_slot_maps_for_subtree(node);
        self.remove_all_stylesheets_in_subtree(node);
        self.propagate_contenteditable(node, false);
        self.note_form_validity_remove(node);
        if let Some(parent) = old_parent {
            self.mark_slots_dirty(parent, node);
        }
        self.mark_node_dirty(node, true, true);
        if let Some(parent) = old_parent {
            self.mark_child_removed(parent, node, old_neighbors.unwrap_or_default());
        }
        self.after_child_list_change(old_parent.unwrap_or(node), old_parent, node);
        if let Some(parent) = old_parent {
            self.update_control_after_child_remove(parent, node);
        }
        self.maybe_refresh_base_after_removal(node);
        let freeing = on_drop.is_some();
        if let Some(on_drop) = on_drop {
            self.free_subtree(node, on_drop);
            if old_parent == Some(self.root)
                && self
                    .links(self.root)
                    .and_then(|links| links.first_child())
                    .is_none()
            {
                self.clear_style_snapshots();
            }
        }
        if !leaves_field {
            self.mark_removal_damage(old_parent, removed, emptied, removed_boxes);
        }
        if freeing {
            self.sync_url_target_if_dirty();
        } else {
            self.sync_url_target_after_move(node);
        }
        true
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

    /// Release temporary scratch allocations retained between resolves.
    pub fn release_scratch(&mut self) {
        let live = self.live_node_count().max(1);
        let text_limit = live.saturating_mul(512).max(MIN_POOL_GROWTH);
        let text_heavy =
            self.text_buf.reserved_bytes() > text_limit && self.dead_text_exceeds_live();
        if text_heavy {
            self.compact_text_buffer();
        }
        let pool_slots = self
            .attr_pool
            .attrs
            .len()
            .saturating_add(self.attr_pool.classes.len());
        let pool_heavy = pool_slots > live.saturating_mul(16);
        if (pool_heavy || text_heavy) && self.dead_attrs_exceed_live() {
            self.compact_attr_and_string_pools();
        } else {
            self.compact_grown_attr_pools();
        }
    }

    /// Reclaim dead attributes once writes have doubled the attribute and string pools. Waiting
    /// for that much growth pays for the scan and the copy, so a write is constant on average.
    fn compact_grown_attr_pools(&mut self) {
        let due = self
            .attr_pool
            .kept_bytes
            .max(self.elements.len())
            .max(MIN_POOL_GROWTH);
        if self.attr_pool.added_bytes <= due {
            return;
        }
        if self.dead_attrs_exceed_live() {
            self.compact_attr_and_string_pools();
        } else {
            self.restart_attr_pool_growth();
        }
    }

    fn restart_attr_pool_growth(&mut self) {
        self.attr_pool.kept_bytes = self.attr_pool_bytes();
        self.attr_pool.added_bytes = 0;
    }

    fn attr_pool_bytes(&self) -> usize {
        self.strings.reserved_bytes()
            + size_of_val(self.attr_pool.attrs.as_slice())
            + size_of_val(self.attr_pool.classes.as_slice())
    }

    /// Whether most of the attribute and string pools belongs to no element. Compacting pools that
    /// are mostly live would need room for a second copy and free little.
    fn dead_attrs_exceed_live(&self) -> bool {
        let mut seen = vec![false; self.strings.len()];
        let mut seen_classes: FxHashSet<u64> = FxHashSet::default();
        let mut live = 0usize;
        let count = u32::try_from(self.elements.len()).unwrap_or(u32::MAX);
        for index in 0..count {
            let Some(el) = self.elements.get(index) else {
                continue;
            };
            let attrs = el.attrs(&self.attr_pool);
            live += size_of_val(attrs);
            let class_len = el.class_len();
            if class_len > 0 {
                let key = (u64::from(el.class_start) << 32) | u64::from(class_len);
                if seen_classes.insert(key) {
                    live += size_of_val(el.classes(&self.attr_pool));
                }
            }
            for attr in attrs {
                if !std::mem::replace(&mut seen[attr.value.index() as usize], true) {
                    live += self.strings.stored_bytes(attr.value) + size_of::<TextSpan>();
                }
            }
        }
        self.attr_pool_bytes().saturating_sub(live) > live
    }

    /// Whether the text arena reserves more for dead text and unused chunk space than for the
    /// text of live nodes.
    fn dead_text_exceeds_live(&self) -> bool {
        let mut seen: FxHashMap<u32, usize> = FxHashMap::default();
        let mut live = 0usize;
        let count = u32::try_from(self.nodes.len()).unwrap_or(u32::MAX);
        for index in 0..count {
            let Some(links) = self.nodes.get(index) else {
                continue;
            };
            if !matches!(links.kind, NodeKind::Text | NodeKind::Comment) || links.is_inline_text() {
                continue;
            }
            if let Some(span) = links.text_span() {
                let held = self.text_buf.held_bytes(span);
                let key = (u32::from(span.chunk) << 16) | u32::from(span.offset);
                let entry = seen.entry(key).or_insert(0);
                if held > *entry {
                    live = live.saturating_add(held - *entry);
                    *entry = held;
                }
            }
        }
        self.text_buf.reserved_bytes().saturating_sub(live) > live
    }

    /// Give back what the parse of a page left unused. All attributes and texts are in use then, so
    /// a copy only pays where texts that came in pieces reserve much more than they need.
    pub fn settle_parsed_pools(&mut self) {
        let mut live = 0usize;
        let count = u32::try_from(self.nodes.len()).unwrap_or(u32::MAX);
        for index in 0..count {
            let Some(links) = self.nodes.get(index) else {
                continue;
            };
            if !matches!(links.kind, NodeKind::Text | NodeKind::Comment) || links.is_inline_text() {
                continue;
            }
            if let Some(span) = links.text_span() {
                live = live.saturating_add(span.len as usize);
            }
        }
        if crate::text_buf::more_than_eighth_spare(self.text_buf.reserved_bytes(), live) {
            self.compact_text_buffer();
        }
        self.text_buf.shrink_to_fit();
        self.strings.shrink_to_fit();
        self.attr_pool.shrink_to_fit();
        self.restart_attr_pool_growth();
    }

    fn compact_text_buffer(&mut self) {
        let old_text = std::mem::take(&mut self.text_buf);
        let has_written = self
            .author_stylesheets
            .iter()
            .any(|entry| matches!(entry.rule_texts, Some(KnownRules::Written(_))));
        let mut moved: FxHashMap<TextSpan, TextSpan> = FxHashMap::default();
        let mut new_text = TextBuffer::new();
        let mut remapped: FxHashMap<u64, TextSpan> = FxHashMap::default();
        let count = u32::try_from(self.nodes.len()).unwrap_or(u32::MAX);
        for index in 0..count {
            let Some(links) = self.nodes.get(index).cloned() else {
                continue;
            };
            if !matches!(links.kind, NodeKind::Text | NodeKind::Comment) || links.is_inline_text() {
                continue;
            }
            let Some(span) = links.text_span() else {
                continue;
            };
            let key = (u64::from(span.chunk) << 48)
                | (u64::from(span.offset) << 32)
                | u64::from(span.len);
            let new_span = match remapped.entry(key) {
                std::collections::hash_map::Entry::Occupied(entry) => {
                    let shared = *entry.get();
                    new_text.mark_shared(shared);
                    shared
                }
                std::collections::hash_map::Entry::Vacant(entry) => {
                    *entry.insert(new_text.compact_from(&old_text, span))
                }
            };
            if has_written {
                moved.insert(span, new_span);
            }
            if let Some(slot) = self.nodes.get_mut(index) {
                slot.set_text_span(new_span);
            }
        }
        if has_written {
            self.remap_written_rules(&old_text, &moved, &mut new_text);
        }
        self.text_buf = new_text;
    }

    fn compact_attr_and_string_pools(&mut self) {
        let mut new_pool = AttrPool::new();
        let mut new_strings = StringInterner::new();
        let mut remapped_classes: FxHashMap<u64, u32> = FxHashMap::default();
        let old_pool = &self.attr_pool;
        let old_strings = &self.strings;
        let elements = &mut self.elements;
        let count = u32::try_from(elements.len()).unwrap_or(u32::MAX);
        for index in 0..count {
            let Some(el) = elements.get_mut(index) else {
                continue;
            };
            let attr_len = el.attr_len() as usize;
            if attr_len == 0 {
                el.attr_start = 0;
            } else {
                let old_start = el.attr_start as usize;
                let new_start =
                    u32::try_from(new_pool.attrs.len()).unwrap_or(element::ATTR_SLOT_OVERFLOW);
                for rel in 0..attr_len {
                    let old_slot = (old_start + rel) as u32;
                    let old_entry = &old_pool.attrs[old_start + rel];
                    let interned = new_strings.adopt_attr_value(old_strings, old_entry.value);
                    let new_slot = new_pool.attrs.len() as u32;
                    new_pool.attrs.push(element::AttrEntry {
                        name: old_entry.name,
                        value: interned,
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
            let class_len = el.class_len() as usize;
            if class_len == 0 {
                el.class_start = 0;
            } else {
                let old_start = el.class_start as usize;
                let key = (u64::from(el.class_start) << 32) | u64::from(el.class_len());
                let new_start = *remapped_classes.entry(key).or_insert_with(|| {
                    let start =
                        u32::try_from(new_pool.classes.len()).expect("class pool exceeded u32");
                    new_pool.classes.extend(
                        old_pool.classes[old_start..old_start + class_len]
                            .iter()
                            .cloned(),
                    );
                    start
                });
                el.class_start = new_start;
            }
        }
        // The keys of the elements stay valid only with the table that gave them out.
        new_pool.names = std::mem::take(&mut self.attr_pool.names);
        *self.attr_pool = new_pool;
        self.strings = new_strings;
        self.restart_attr_pool_growth();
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

    /// Request a full restyle on the next style resolution.
    pub fn request_full_restyle(&mut self) {
        self.full_restyle_needed = true;
        self.bump_style_epoch();
    }

    /// Run Stylo 0.25 cascade and style resolution on the document.
    pub fn resolve_styles(&mut self) {
        self.resolve_styles_at(0.0);
    }

    /// Style the subtrees layout just unlocked from `content-visibility: auto`, leaving the
    /// animation timeline where the last full style pass left it.
    pub fn resolve_unlocked_styles(&mut self) {
        self.prepare_style_pass();
        stylo_bridge::resolve_unlocked_styles(self);
    }

    fn prepare_style_pass(&mut self) {
        self.settle_child_lists();
        self.settle_style_elements();
        self.flush_dirty_controls();
        if self
            .rare_doc
            .as_deref()
            .is_some_and(|rare| rare.url_target_dirty)
        {
            self.sync_url_target();
        }
        if self.has_shadow_roots() {
            self.rebuild_dirty_shadow_styles();
            flat_tree::assign_all_dirty_slots(self);
        }
    }

    /// Run Stylo 0.25 cascade and style resolution at timeline time `now`.
    pub fn resolve_styles_at(&mut self, now: f64) {
        self.prepare_style_pass();
        let mut animated_nodes: Vec<(NodeId, Option<ServoArc<style::properties::ComputedValues>>)> =
            self.active_animation_nodes()
                .into_iter()
                .map(|node| (node, self.computed_style(node)))
                .collect();
        let _live_value_guard = LiveInputValueGuard::enter();
        stylo_bridge::resolve_styles_at(self, now);
        // Animation-only restyles skip layout damage, so sync box styles here.
        for node in self.active_animation_nodes() {
            if !animated_nodes.iter().any(|(id, _)| *id == node) {
                animated_nodes.push((node, None));
            }
        }
        for (node, old) in animated_nodes {
            if !self.is_in_document(node) {
                continue;
            }
            let new = self.computed_style(node);
            let unchanged = old.as_ref().is_some_and(|o| {
                new.as_ref().is_some_and(|n| {
                    std::ptr::eq(&**o, &**n)
                        || (o.get_box() == n.get_box()
                            && o.get_position() == n.get_position()
                            && o.get_margin() == n.get_margin()
                            && o.get_padding() == n.get_padding()
                            && o.get_border() == n.get_border())
                })
            });
            if !unchanged {
                self.mark_layout_dirty(node);
            }
        }
        self.stylist.remove_unique_author_data_cache_entries();
    }

    fn active_animation_nodes(&self) -> Vec<NodeId> {
        let sets = self.animations.sets.read();
        let mut nodes = Vec::new();
        for (key, set) in sets.iter() {
            let active = set.needs_animation_ticks() || set.has_active_animation();
            if !active {
                continue;
            }
            let raw = key.node.id();
            let Some(node) = u32::try_from(raw).ok().and_then(NodeId::from_raw) else {
                continue;
            };
            if self.is_in_document(node) && !nodes.contains(&node) {
                nodes.push(node);
            }
        }
        nodes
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

    /// Resolve the `::first-line` pseudo style of `node`, when a rule matches it.
    pub fn first_line_style(
        &self,
        node: NodeId,
    ) -> Option<ServoArc<style::properties::ComputedValues>> {
        self.probe_pseudo_style(node, PseudoElement::FirstLine)
    }

    /// Resolve `node` with a different inheritance parent for `::first-line` reparenting.
    pub fn style_with_parent(
        &self,
        node: NodeId,
        parent: &ServoArc<style::properties::ComputedValues>,
        layout_parent: Option<&ServoArc<style::properties::ComputedValues>>,
    ) -> Option<ServoArc<style::properties::ComputedValues>> {
        stylo_bridge::style_with_parent(self, node, parent, layout_parent)
    }

    /// Resolve a lazy pseudo-element style for `node` against current DOM state.
    pub fn pseudo_style(
        &self,
        node: NodeId,
        pseudo: PseudoElement,
    ) -> Option<ServoArc<style::properties::ComputedValues>> {
        self.lazy_pseudo_style(node, pseudo, false)
    }

    /// Like `pseudo_style`, but `None` when no rule matches the pseudo. A `::marker` comes from
    /// the last restyle of its list item, so that boxes and paint agree on it and cascade nothing.
    pub fn probe_pseudo_style(
        &self,
        node: NodeId,
        pseudo: PseudoElement,
    ) -> Option<ServoArc<style::properties::ComputedValues>> {
        if pseudo.is_eager() {
            let data = self.stylo_data(node)?.borrow();
            return data.styles.pseudos.get(&pseudo).cloned();
        }
        if pseudo.is_marker() {
            let rare = self.rare_doc.as_deref()?;
            return rare.marker_styles.get(&node).cloned();
        }
        if !self.may_have_pseudo_rules(&pseudo) {
            return None;
        }
        self.lazy_pseudo_style(node, pseudo, true)
    }

    /// Whether the size of `node` follows from a pseudo-element whose style is not stored: the
    /// button of a file input or the icon of a select.
    pub fn has_unstored_part(&self, node: NodeId) -> bool {
        let Some(el) = self.element(node).filter(|el| el.ns().is_html()) else {
            return false;
        };
        if *self.tag_name(el) == local_name!("select") {
            use style::values::computed::Appearance;
            let appearance = self.with_computed_style(node, |cv| cv.get_box().appearance);
            return matches!(appearance, Some(Appearance::Base | Appearance::BaseSelect));
        }
        *self.tag_name(el) == local_name!("input")
            && input_type_matches(self.attr(node, &local_name!("type")), "file")
            && input_type_matches(self.attr(node, &local_name!("type")), "file")
    }

    /// Whether any rule may target `pseudo`, so that a pass over the document can ask once and
    /// skip an unused pseudo-element. Shadow trees bring rules of their own, so they count.
    pub fn may_have_pseudo_rules(&self, pseudo: &PseudoElement) -> bool {
        let mut origins = self.stylist.iter_origins();
        origins.any(|(data, _)| has_pseudo_rules(data, pseudo))
            || (0..self.shadows.len() as u32)
                .filter_map(|index| self.shadows.get(index))
                .any(|shadow| has_pseudo_rules(&shadow.cascade_data, pseudo))
    }

    /// Whether any list item has a stored `::marker` style. A page that just lost its last rule
    /// still has some, and has to restyle those markers.
    pub(crate) fn has_marker_styles(&self) -> bool {
        self.rare_doc
            .as_deref()
            .is_some_and(|rare| !rare.marker_styles.is_empty())
    }

    /// Store the `::marker` style of a list item, `None` when no rule matches, and return the
    /// style that its boxes were built with.
    pub(crate) fn replace_marker_style(
        &mut self,
        item: NodeId,
        style: Option<ServoArc<style::properties::ComputedValues>>,
    ) -> Option<ServoArc<style::properties::ComputedValues>> {
        let styles = &mut self.rare_doc_mut().marker_styles;
        match style {
            Some(style) => styles.insert(item, style),
            None => styles.remove(&item),
        }
    }

    pub(crate) fn note_restyled_markers(&mut self, markers: Vec<(NodeId, Damage)>) {
        self.rare_doc_mut().restyled_markers = markers;
    }

    /// The list items whose `::marker` style changed in the last style resolution, with the
    /// damage of that change alone. Comparing the styles of the items does not show it.
    pub fn restyled_markers(&self) -> &[(NodeId, Damage)] {
        let Some(rare) = self.rare_doc.as_deref() else {
            return &[];
        };
        &rare.restyled_markers
    }

    pub(crate) fn note_replaced_styles(
        &mut self,
        styles: Vec<(NodeId, style::data::ElementStyles)>,
        all_new: bool,
    ) {
        let rare = self.rare_doc_mut();
        if !rare.keeps_replaced_styles {
            return;
        }
        rare.replaced_all_new = all_new;
        if rare.replaced_styles.is_empty() {
            rare.replaced_styles = styles;
        } else {
            rare.replaced_styles.extend(styles);
        }
    }

    /// Whether a style pass has run, which the first one is not.
    pub(crate) fn styled_once(&self) -> bool {
        self.rare_doc
            .as_deref()
            .is_some_and(|rare| rare.styled_once)
    }

    pub(crate) fn set_styled_once(&mut self) {
        self.rare_doc_mut().styled_once = true;
    }

    /// Keep replaced styles for `take_replaced_styles`, which the caller then has to call after
    /// each style resolution. A document that nobody asks would pile them up.
    pub fn keep_replaced_styles(&mut self) {
        self.rare_doc_mut().keeps_replaced_styles = true;
    }

    /// The elements that got new styles since the last call, each with the styles it had before.
    /// An element can be in it more than once, and its first entry is then the oldest. The second
    /// value says that every element had no style before the last pass, which lists none of them.
    pub fn take_replaced_styles(&mut self) -> (Vec<(NodeId, style::data::ElementStyles)>, bool) {
        let Some(rare) = self.rare_doc.as_deref_mut() else {
            return (Vec::new(), false);
        };
        let styles = std::mem::take(&mut rare.replaced_styles);
        let all_new = std::mem::take(&mut rare.replaced_all_new);
        (styles, all_new)
    }

    /// Like `probe_pseudo_style`, for an eager pseudo-element whose box is not directly inside
    /// that of `node`. Its rules stay those of `node`, but it inherits from `parent` instead.
    pub fn nested_pseudo_style(
        &self,
        node: NodeId,
        pseudo: PseudoElement,
        parent: &style::properties::ComputedValues,
    ) -> Option<ServoArc<style::properties::ComputedValues>> {
        let own = self.probe_pseudo_style(node, pseudo)?;
        let inputs = style::context::CascadeInputs::new_from_style(&own);
        Some(self.cascade_pseudo_style(node, &pseudo, inputs, parent))
    }

    /// The style of a `::marker` that no rule matches, when its item has the style `parent`. The
    /// marker boxes use the item's own style then, which has the same inherited values.
    pub(crate) fn unmatched_marker_style(
        &self,
        item: NodeId,
        parent: &style::properties::ComputedValues,
    ) -> ServoArc<style::properties::ComputedValues> {
        let inputs = style::context::CascadeInputs::default();
        self.cascade_pseudo_style(item, &PseudoElement::Marker, inputs, parent)
    }

    fn cascade_pseudo_style(
        &self,
        node: NodeId,
        pseudo: &PseudoElement,
        inputs: style::context::CascadeInputs,
        parent: &style::properties::ComputedValues,
    ) -> ServoArc<style::properties::ComputedValues> {
        let guard = self.shared_lock.read();
        let guards = style::shared_lock::StylesheetGuards::same(&guard);
        stylo_bridge::with_doc(self, |scope| {
            self.stylist.compute_pseudo_element_style_with_inputs(
                inputs,
                pseudo,
                &guards,
                Some(parent),
                Some(scope.node(node)),
            )
        })
    }

    fn lazy_pseudo_style(
        &self,
        node: NodeId,
        pseudo: PseudoElement,
        is_probe: bool,
    ) -> Option<ServoArc<style::properties::ComputedValues>> {
        #[cfg(test)]
        if pseudo.is_marker() {
            stylo_bridge::MARKER_PROBES.with(|count| count.set(count.get() + 1));
        }
        let primary = stylo_bridge::computed_style(self, node)?;
        let guard = self.shared_lock.read();
        let guards = style::shared_lock::StylesheetGuards::same(&guard);
        stylo_bridge::with_doc(self, |scope| {
            self.stylist.lazily_compute_pseudo_element_style(
                &guards,
                scope.node(node),
                &pseudo,
                style::stylist::RuleInclusion::All,
                &primary,
                is_probe,
                None,
            )
        })
    }

    /// Parse a selector list for DOM queries.
    pub fn try_parse_selector_list(&self, selector: &str) -> Result<SelectorList, String> {
        stylo_bridge::try_parse_selector_list(self, selector)
    }

    /// Parse a selector list against an explicit namespace map.
    pub fn try_parse_selector_list_with_namespaces(
        &self,
        selector: &str,
        default_ns: Option<&str>,
        prefixes: &[(String, String)],
    ) -> Result<SelectorList, String> {
        stylo_bridge::try_parse_selector_list_with_namespaces(self, selector, default_ns, prefixes)
    }

    /// Query the first descendant of `scope` matching a parsed selector list.
    pub fn query_selector_in_raw(
        &self,
        scope: NodeId,
        selector_list: &SelectorList,
    ) -> Option<NodeId> {
        stylo_bridge::query_selector_in_raw(self, scope, selector_list)
    }

    /// Query every descendant of `scope` matching a parsed selector list.
    pub fn query_selector_all_in_raw(
        &self,
        scope: NodeId,
        selector_list: &SelectorList,
    ) -> Vec<NodeId> {
        stylo_bridge::query_selector_all_in_raw(self, scope, selector_list)
    }

    /// Whether `node` matches a parsed selector list.
    pub fn matches_selector_raw(&self, node: NodeId, selector_list: &SelectorList) -> bool {
        stylo_bridge::matches_selector_raw(self, node, selector_list)
    }

    /// Find the closest matching element at or above `node`.
    pub fn closest_raw(&self, node: NodeId, selector_list: &SelectorList) -> Option<NodeId> {
        stylo_bridge::closest_raw(self, node, selector_list)
    }

    /// Find the first element matching a CSS selector list under `scope`.
    pub fn query_selector(&self, scope: NodeId, selector: &str) -> Result<Option<NodeId>, String> {
        stylo_bridge::query_selector(self, scope, selector)
    }

    /// Find all elements matching a CSS selector list under `scope`.
    pub fn query_selector_all(&self, scope: NodeId, selector: &str) -> Result<Vec<NodeId>, String> {
        stylo_bridge::query_selector_all(self, scope, selector)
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

    fn can_fast_clone_element(&self, el: &ElementData) -> bool {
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

    fn clone_element_slow(&mut self, node: NodeId, options: CloneOptions) -> Option<NodeId> {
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

    /// Parse `html` into `node`, using the document's scripting flag.
    pub fn set_inner_html(&mut self, node: NodeId, html: &str) -> bool {
        let scripting = self.scripting();
        self.set_inner_html_with_scripting(node, html, scripting)
    }

    /// Parse `html` into `node` with an explicit scripting flag.
    pub fn set_inner_html_with_scripting(
        &mut self,
        node: NodeId,
        html: &str,
        scripting: bool,
    ) -> bool {
        let Some((context_local, context_ns, target)) = self.inner_html_context(node) else {
            return false;
        };
        while let Some(child) = self.links(target).and_then(|links| links.first_child()) {
            self.remove_node(child);
        }
        parse::parse_fragment_into(self, target, html, context_local, context_ns, scripting);
        self.mark_node_dirty(target, true, true);
        self.mark_style_change_at(target);
        if self.is_in_document(target) {
            self.mark_preserve_damage();
            self.damage.insert(Damage::ALL);
        } else {
            self.damage.insert(Damage::TEXT);
        }
        true
    }

    fn inner_html_context(&self, node: NodeId) -> Option<(LocalName, NamespaceId, NodeId)> {
        let links = self.links(node)?;
        match links.kind {
            NodeKind::Element => {
                let el = self.element(node)?;
                let local = self.tag_name(el).clone();
                let ns = el.ns();
                let target = if el.ns().is_html() && *self.tag_name(el) == local_name!("template") {
                    el.template_contents().unwrap_or(node)
                } else {
                    node
                };
                Some((local, ns, target))
            }
            NodeKind::ShadowRoot => {
                let host = self.shadow_root_data(node)?.host;
                let el = self.element(host)?;
                Some((self.tag_name(el).clone(), el.ns(), node))
            }
            NodeKind::Document => Some((LocalName::from("body"), NamespaceId::Html, node)),
            _ => None,
        }
    }

    /// Serialize `node` and its descendants as HTML.
    pub fn outer_html(&self, node: NodeId) -> String {
        serialize::serialize_outer_html(self, node)
    }

    /// Serialize `node`'s children as HTML.
    pub fn inner_html(&self, node: NodeId) -> String {
        serialize::serialize_inner_html(self, node)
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
                self.slots_dirty = true;
            }
        }
    }

    fn purge_slot_maps_for_node(&mut self, node: NodeId) {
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
    fn purge_slot_maps_for_subtree(&mut self, root: NodeId) {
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

    /// The state that selectors have to see, which the element may not have yet.
    /// This is `None` for a node that is no element.
    fn state_now(&self, node: NodeId) -> Option<ElementState> {
        let el = self.element(node)?;
        let (static_state, old_state) = (static_element_state(self, node, el), el.state());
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
        Some(new_state)
    }

    fn refresh_element_state(&mut self, node: NodeId) -> bool {
        let new_state = self.state_now(node);
        let is_control = self.element(node).is_some_and(|el| {
            el.ns().is_html()
                && matches!(
                    &**self.tag_name(el),
                    "input" | "select" | "textarea" | "button"
                )
        });
        let Some((el, new_state)) = self.element_mut(node).zip(new_state) else {
            return false;
        };
        let old_state = el.state();
        let invalid = new_state.contains(ElementState::INVALID);
        el.set_state(new_state);
        if is_control && self.set_control_invalid(node, invalid) {
            self.rare_doc_mut().form_validity_dirty = true;
        }
        old_state != new_state
    }

    fn refresh_state_and_mark(&mut self, node: NodeId) {
        let mark = self.links(node).is_some_and(|links| links.parent.is_some());
        let precise = mark && self.snapshot_before_change(node, None);
        if self.refresh_element_state(node) && mark {
            if precise {
                self.mark_node_dirty(node, true, true);
            } else {
                self.mark_style_change_at(node);
            }
        }
    }

    fn detach_links(&mut self, node: NodeId) {
        let Some(links) = self.links(node).cloned() else {
            return;
        };
        if let Some(parent) = links.parent {
            let is_first = self
                .links(parent)
                .is_some_and(|parent_links| parent_links.first_child() == Some(node));
            if is_first {
                if let Some(parent_links) = self.links_mut(parent) {
                    parent_links.set_first_child(links.next_sibling);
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
                        .and_then(|parent_links| parent_links.first_child());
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

    fn free_subtree(&mut self, root: NodeId, on_drop: &mut dyn FnMut(NodeId)) {
        let mut stack = vec![root];
        let mut freed_raws: FxHashSet<usize> = FxHashSet::default();
        while let Some(node) = stack.pop() {
            let Some(links) = self.links(node).cloned() else {
                continue;
            };
            if links.kind == NodeKind::Element {
                self.remove_stylesheet_for_node(node);
            }
            if self
                .element(node)
                .is_some_and(ElementData::may_have_animations)
            {
                freed_raws.insert(node.raw() as usize);
            }
            self.purge_slot_maps_for_node(node);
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
            self.push_children(node, &mut stack);
            self.drop_style_snapshot(node);
            let index = node.index();
            let Some(freed) = self.nodes.free(index) else {
                continue;
            };
            self.free_payload(node, freed, &mut stack);
            on_drop(node);
        }
        if !freed_raws.is_empty() {
            let sets = self.animations.sets.clone();
            let mut sets = sets.write();
            sets.retain(|key, _| !freed_raws.contains(&key.node.id()));
        }
    }

    /// Free the payload of `node`. Its shadow root and template contents go on `stack`: freeing
    /// them here would recurse once per nested host or template, as deep as a page makes them.
    fn free_payload(&mut self, node: NodeId, links: TreeLinks, stack: &mut Vec<NodeId>) {
        if links.payload_idx() == NO_PAYLOAD
            && !matches!(links.kind, NodeKind::Text | NodeKind::Comment)
        {
            return;
        }
        if let Some(rare) = self.rare_doc.as_mut() {
            rare.child_list_changes.remove(&node);
            rare.last_indexes.remove(&node);
        }
        match links.kind {
            NodeKind::Element => {
                if let Some(el) = self.elements.free(links.payload_idx()) {
                    let _ = self.element_styles.free(links.payload_idx());
                    for attr in el.attrs(&self.attr_pool) {
                        self.strings.forget_deferred(attr.value);
                    }
                    let html = el.ns().is_html();
                    let id_value = el.id_value(&self.attr_pool);
                    let anchor_name = (html && &**self.tag_name(&el) == "a")
                        .then(|| {
                            el.attr_interned(
                                &self.attr_pool,
                                &local_name!("name"),
                                NamespaceId::None,
                            )
                        })
                        .flatten();
                    let had_contenteditable =
                        html && el.has_attr(&self.attr_pool, &local_name!("contenteditable"));
                    let was_base = html && &**self.tag_name(&el) == "base";
                    let was_style = html && &**self.tag_name(&el) == "style";
                    let was_selectedcontent = html && &**self.tag_name(&el) == "selectedcontent";
                    let was_disabled_container = html
                        && matches!(&**self.tag_name(&el), "fieldset" | "optgroup")
                        && el.has_attr(&self.attr_pool, &local_name!("disabled"));
                    if let Some(rare) = self.rare_doc.as_mut() {
                        rare.dynamic_state.remove(&node);
                        rare.dirty_controls.remove(&node);
                        rare.form_invalid.remove(&node);
                        rare.invalid_controls.remove(&node);
                        rare.linked_stylesheet_urls.remove(&node);
                        rare.enabled_links.remove(&node);
                        rare.style_skipped.remove(&node);
                        rare.marker_styles.remove(&node);
                        if rare.focus_node == Some(node) {
                            rare.focus_node = None;
                        }
                        if rare.hover_node == Some(node) {
                            rare.hover_node = None;
                        }
                        if rare.active_node == Some(node) {
                            rare.active_node = None;
                        }
                        if rare.url_target_node_id == Some(node) {
                            rare.url_target_node_id = None;
                        }
                        if rare.text_selection.is_some_and(|selection| {
                            selection.anchor == node || selection.focus == node
                        }) {
                            rare.text_selection = None;
                        }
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
                    if let Some(id) = id_value {
                        self.index_remove_interned_name(FragmentKey::Id, node, id);
                    }
                    if let Some(name) = anchor_name {
                        self.index_remove_interned_name(FragmentKey::AnchorName, node, name);
                    }
                    if was_style {
                        self.bump_style_text_epoch();
                    }
                    if let Some(shadow) = el.shadow_root() {
                        stack.push(shadow);
                    }
                    if let Some(tpl) = el.template_contents() {
                        if let Some(rare) = self.rare_doc.as_mut() {
                            rare.template_owners.remove(&tpl);
                        }
                        stack.push(tpl);
                    }
                }
            }
            NodeKind::Text | NodeKind::Comment => {}
            NodeKind::ShadowRoot => {
                let host = self.shadows.get(links.payload_idx()).map(|data| data.host);
                let _ = self.shadows.free(links.payload_idx());
                if let Some(rare) = self.rare_doc.as_mut() {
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
                    rare.doctypes.remove(&links.payload_idx());
                }
            }
            NodeKind::ProcessingInstruction => {
                if let Some(rare) = self.rare_doc.as_mut() {
                    rare.pis.remove(&links.payload_idx());
                }
            }
            NodeKind::Document => {}
        }
    }
}

fn is_slot_attr(local: &LocalName, ns: NamespaceId) -> bool {
    ns == NamespaceId::None && (local == &local_name!("slot") || local == &local_name!("name"))
}

/// Whether any rule in `data` ends in `pseudo`. Rules for hosts, slotted nodes and parts are kept
/// apart from the others, and can style the list items or letters of another tree.
fn has_pseudo_rules(data: &CascadeData, pseudo: &PseudoElement) -> bool {
    let pseudo = std::slice::from_ref(pseudo);
    data.normal_rules(pseudo).is_some()
        || data.featureless_host_rules(pseudo).is_some()
        || data.slotted_rules(pseudo).is_some()
        || data.part_rules(pseudo).is_some()
}

/// What a set or removed attribute can change, before the restyle narrows it down.
fn attr_damage(affects_slots: bool, affects_generated_content: bool) -> Damage {
    let mut damage = Damage::STYLE | Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT;
    if affects_slots {
        damage.insert(Damage::SLOTS);
    }
    if affects_generated_content {
        damage.insert(Damage::COUNTERS);
    }
    damage
}

fn is_style_element(doc: &Document, node: NodeId) -> bool {
    doc.element(node)
        .is_some_and(|el| el.ns().is_html() && &**doc.tag_name(el) == "style")
}

fn is_valid_shadow_host(pool: &AttrPool, el: &ElementData) -> bool {
    if !el.ns().is_html() {
        return false;
    }
    let name: &str = pool.tag_name(el);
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

/// HTML tags whose state depends on the children they get.
fn has_state_from_children(name: &LocalName) -> bool {
    matches!(&**name, "select" | "textarea" | "optgroup" | "datalist")
}

fn is_form_control_element(pool: &AttrPool, el: &ElementData) -> bool {
    el.ns().is_html()
        && matches!(
            &**pool.tag_name(el),
            "button" | "input" | "select" | "textarea" | "optgroup" | "option" | "fieldset"
        )
}

/// Whether an element's name can give it any state beyond defined, readonly and link.
#[inline]
fn tag_has_state_work(pool: &AttrPool, el: &ElementData) -> bool {
    if !el.ns().is_html() {
        return false;
    }
    !is_plain_state_tag(pool.tag_name(el))
}

fn is_plain_state_tag(name: &LocalName) -> bool {
    let name: &str = name;
    matches!(
        name,
        "div"
            | "span"
            | "a"
            | "p"
            | "td"
            | "th"
            | "tr"
            | "li"
            | "ul"
            | "ol"
            | "table"
            | "tbody"
            | "thead"
            | "img"
            | "br"
            | "b"
            | "i"
            | "em"
            | "strong"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "section"
            | "article"
            | "header"
            | "footer"
            | "nav"
            | "main"
            | "aside"
            | "label"
            | "script"
            | "meta"
            | "link"
            | "head"
            | "body"
            | "html"
            | "pre"
            | "code"
            | "blockquote"
            | "figure"
            | "figcaption"
            | "source"
            | "picture"
            | "iframe"
            | "canvas"
            | "video"
            | "audio"
            | "noscript"
    )
}

fn managed_static_state() -> ElementState {
    ElementState::DEFINED
        | ElementState::ENABLED
        | ElementState::DISABLED
        | ElementState::REQUIRED
        | ElementState::OPTIONAL_
        | ElementState::CHECKED
        | ElementState::INDETERMINATE
        | ElementState::READWRITE
        | ElementState::READONLY
        | ElementState::PLACEHOLDER_SHOWN
        | ElementState::VALID
        | ElementState::INVALID
        | ElementState::OPEN
        | ElementState::UNVISITED
}

fn is_text_field(state: &FormControlState) -> bool {
    matches!(
        state,
        FormControlState::TextInput { .. } | FormControlState::TextArea { .. }
    )
}

/// Take the value over from the old state of a text field if it was edited, and the selection as
/// far as it fits. An input that was no text field before has neither.
fn keep_edits(old: &mut FormControlState, new: &mut FormControlState) {
    use FormControlState::{TextArea, TextInput};
    let (TextInput {
        value: old_value,
        selection: old_selection,
        value_dirty: is_edited,
        ..
    }
    | TextArea {
        value: old_value,
        selection: old_selection,
        value_dirty: is_edited,
        ..
    }) = old
    else {
        return;
    };
    let (TextInput {
        value,
        selection,
        value_dirty,
        ..
    }
    | TextArea {
        value,
        selection,
        value_dirty,
        ..
    }) = new
    else {
        return;
    };
    if *is_edited {
        *value = std::mem::take(old_value);
        *value_dirty = true;
    }
    let fit = |end: usize| {
        if value.is_char_boundary(end) {
            end
        } else {
            value.len()
        }
    };
    *selection = (fit(old_selection.0), fit(old_selection.1));
}

fn element_value_is_empty(doc: &Document, node: NodeId, name: &str) -> bool {
    match doc.form_control_state(node) {
        Some(FormControlState::TextInput {
            value,
            value_dirty: true,
            ..
        })
        | Some(FormControlState::TextArea {
            value,
            value_dirty: true,
            ..
        }) => return value.is_empty(),
        _ => {}
    }
    if name == "textarea" {
        let mut child = doc.links(node).and_then(|links| links.first_child());
        while let Some(id) = child {
            let is_text = doc
                .links(id)
                .is_some_and(|links| links.kind == NodeKind::Text);
            if is_text && doc.text_len(id) > 0 {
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
        if !el.ns().is_html() {
            return None;
        }
        let name: &str = doc.tag_name(el);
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
        .and_then(|el| el.rare())
        .is_some_and(|rare| rare.selected_option == Some(option))
}

pub(crate) fn control_disabled_by_ancestor(doc: &Document, node: NodeId) -> bool {
    let is_option = doc
        .element(node)
        .is_some_and(|el| el.ns().is_html() && &**doc.tag_name(el) == "option");
    let mut current = doc.links(node).and_then(|links| links.parent);
    while let Some(id) = current {
        if let Some(el) = doc.element(id) {
            if el.ns().is_html() {
                let name: &str = doc.tag_name(el);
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
    if !tag_has_state_work(&doc.attr_pool, el) {
        let mut state = ElementState::DEFINED | ElementState::READONLY;
        if el.flags & EL_CONTENTEDITABLE != 0 {
            state.remove(ElementState::READONLY);
            state.insert(ElementState::READWRITE);
        }
        if el.flags & EL_IS_LINK != 0 {
            state.insert(ElementState::UNVISITED);
        }
        return state;
    }
    let mut state = ElementState::empty();
    let name: &str = doc.tag_name(el);
    let html = el.ns().is_html();
    if !html || !name.contains('-') {
        state.insert(ElementState::DEFINED);
    }
    let is_control = html
        && matches!(
            name,
            "button" | "input" | "select" | "textarea" | "optgroup" | "option" | "fieldset"
        );
    if is_control {
        let disabled_ancestor = doc
            .rare_doc
            .as_ref()
            .is_some_and(|rare| rare.disabled_container_attr_count > 0)
            && control_disabled_by_ancestor(doc, node);
        let disabled = doc.attr(node, &local_name!("disabled")).is_some() || disabled_ancestor;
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
    let live_state = doc.form_control_state(node);
    let live_checked = match live_state {
        Some(FormControlState::Checkbox { checked, .. }) => Some(*checked),
        Some(FormControlState::Radio { checked }) => Some(*checked),
        _ => None,
    };
    let checked = live_checked.unwrap_or(checked_attr);
    if checked {
        state.insert(ElementState::CHECKED);
    }
    if matches!(
        live_state,
        Some(FormControlState::Checkbox {
            indeterminate: true,
            ..
        })
    ) {
        state.insert(ElementState::INDETERMINATE);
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
    let barred = html
        && matches!(name, "input" | "select" | "textarea" | "button")
        && (disabled
            || (matches!(name, "input" | "textarea") && readonly_attr)
            || control_in_datalist(doc, node)
            || (name == "input"
                && ["hidden", "reset", "button", "image"]
                    .iter()
                    .any(|kind| input_type_matches(input_type, kind)))
            || (name == "button"
                && doc.attr(node, &local_name!("type")).is_some_and(|raw| {
                    let raw = raw.trim();
                    raw.eq_ignore_ascii_case("reset") || raw.eq_ignore_ascii_case("button")
                })));
    let text_like = html && name == "input" && is_text_like_input_type(input_type);
    let editable = ((text_like || (html && name == "textarea")) && !disabled && !readonly_attr)
        || is_contenteditable(doc, node);
    if editable {
        state.insert(ElementState::READWRITE);
    } else {
        state.insert(ElementState::READONLY);
    }
    let mut value_empty = false;
    if html && matches!(name, "input" | "textarea") {
        let placeholder = doc.attr(node, &local_name!("placeholder")).unwrap_or("");
        value_empty = element_value_is_empty(doc, node, name);
        if !placeholder.is_empty() && value_empty {
            state.insert(ElementState::PLACEHOLDER_SHOWN);
        }
    }
    if html && matches!(name, "form" | "fieldset") {
        let invalid = doc
            .rare_doc
            .as_deref()
            .is_some_and(|rare| rare.form_invalid.contains(&node));
        state.insert(if invalid {
            ElementState::INVALID
        } else {
            ElementState::VALID
        });
    } else if html && matches!(name, "input" | "textarea") && !barred {
        let required = state.contains(ElementState::REQUIRED);
        let is_submit = name == "input" && input_type_matches(input_type, "submit");
        let missing = required
            && !is_submit
            && if is_checkbox || is_radio {
                !checked
            } else {
                value_empty
            };
        let valid = !missing
            && (name != "input" || is_submit || input_value_is_valid(doc, node, input_type));
        state.insert(if valid {
            ElementState::VALID
        } else {
            ElementState::INVALID
        });
    } else if html && name == "select" && !barred {
        let required = state.contains(ElementState::REQUIRED);
        let valid = !required || !select_value_missing(doc, node);
        state.insert(if valid {
            ElementState::VALID
        } else {
            ElementState::INVALID
        });
    } else if html && name == "button" && !barred {
        state.insert(ElementState::VALID);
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

fn select_value_missing(doc: &Document, select: NodeId) -> bool {
    let has_selection = doc
        .element(select)
        .and_then(|el| el.rare())
        .is_some_and(|rare| rare.select_has_selection);
    if !has_selection {
        return true;
    }
    // A list that takes several options has no single selected one.
    let Some(selected) = doc.select_selected_option(select) else {
        return false;
    };
    let empty = match doc.attr(selected, &local_name!("value")) {
        Some(value) => value.is_empty(),
        None => flat_tree::text_content(doc, selected).trim().is_empty(),
    };
    if !empty
        || doc.links(selected).and_then(|links| links.parent) != Some(select)
        || doc.attr(select, &local_name!("multiple")).is_some()
        || doc
            .attr(select, &local_name!("size"))
            .and_then(|raw| raw.trim().parse::<u32>().ok())
            .is_some_and(|size| size > 1)
    {
        return false;
    }
    doc.collect_select_options(select)
        .first()
        .is_some_and(|&(first, ..)| first == selected)
}

fn control_in_datalist(doc: &Document, node: NodeId) -> bool {
    if !doc
        .rare_doc
        .as_deref()
        .is_some_and(|rare| rare.has_datalist)
    {
        return false;
    }
    let mut current = doc.links(node).and_then(|links| links.parent);
    for _ in 0..256 {
        let Some(id) = current else {
            return false;
        };
        if doc.is_html_tag(id, &local_name!("datalist")) {
            return true;
        }
        current = doc.links(id).and_then(|links| links.parent);
    }
    false
}

fn input_value_text<'a>(doc: &'a Document, node: NodeId) -> &'a str {
    match doc.form_control_state(node) {
        Some(FormControlState::TextInput {
            value,
            value_dirty: true,
            ..
        }) => value.as_str(),
        _ => doc.attr(node, &local_name!("value")).unwrap_or(""),
    }
}

fn parse_number_text(raw: &str) -> Option<f64> {
    raw.trim().parse::<f64>().ok().filter(|n| n.is_finite())
}

fn strip_ascii_whitespace(value: &str) -> String {
    value
        .replace('\r', "")
        .replace('\n', "")
        .trim_matches(|ch| matches!(ch, '\t' | '\n' | '\x0C' | '\r' | ' '))
        .to_owned()
}

fn is_valid_email(value: &str) -> bool {
    let Some((local, domain)) = value.rsplit_once('@') else {
        return false;
    };
    let local_ok = !local.is_empty()
        && local
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || "!#$%&'*+/=?^_`{|}~-.".contains(ch));
    let domain_ok = !domain.is_empty()
        && domain.split('.').all(|label| {
            let bytes = label.as_bytes();
            (1..=63).contains(&bytes.len())
                && bytes[0].is_ascii_alphanumeric()
                && bytes[bytes.len() - 1].is_ascii_alphanumeric()
                && bytes
                    .iter()
                    .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'-')
        });
    local_ok && domain_ok
}

fn input_numeric_valid(doc: &Document, node: NodeId) -> bool {
    let live = match doc.form_control_state(node) {
        Some(FormControlState::Range { value, .. }) => Some(*value),
        _ => None,
    };
    let Some(value) = live.or_else(|| parse_number_text(input_value_text(doc, node))) else {
        return true;
    };
    let attr = |name: &LocalName| doc.attr(node, name).and_then(parse_number_text);
    !attr(&local_name!("min")).is_some_and(|min| value < min)
        && !attr(&local_name!("max")).is_some_and(|max| value > max)
}

fn input_value_is_valid(doc: &Document, node: NodeId, input_type: Option<&str>) -> bool {
    let Some(kind) = input_type.map(str::trim) else {
        return true;
    };
    if kind.eq_ignore_ascii_case("number") || kind.eq_ignore_ascii_case("range") {
        return input_numeric_valid(doc, node);
    }
    let is_email = kind.eq_ignore_ascii_case("email");
    if !is_email && !kind.eq_ignore_ascii_case("url") {
        return true;
    }
    let value = strip_ascii_whitespace(input_value_text(doc, node));
    if value.is_empty() {
        return true;
    }
    if !is_email {
        return Url::parse(&value).is_ok();
    }
    if doc.attr(node, &local_name!("multiple")).is_none() {
        return is_valid_email(&value);
    }
    value
        .split(',')
        .all(|part| is_valid_email(&strip_ascii_whitespace(part)))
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

/// Install every Stylo pref the engine relies on, once per process. The canonical copy:
/// `wave-dom`'s documents, the bridge and the host all call this one.
pub fn init_style_prefs() {
    use std::sync::Once;
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        stylo_static_prefs::set_pref!("layout.css.basic-shape-shape.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.progress-function.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.text-indent-keywords.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.backdrop-filter.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.content.alt-text.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.corner-shape.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.contain.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.counters.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.nth-child-of.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.has-selector.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.color-mix-multi-color.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.container-queries.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.font-variations.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.font-size-adjust.enabled", true);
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
        stylo_static_prefs::set_pref!("layout.css.writing-mode.sideways.enabled", true);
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
        stylo_static_prefs::set_pref!("layout.css.text-underline-position.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.text-decoration-inset.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.ruby.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.display-ruby.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.text-box.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.scrollbar-styling.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.forced-color-adjust.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.math-properties.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.motion-path.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.view-transitions.enabled", true);
        stylo_static_prefs::set_pref!("layout.css.scroll-driven-animations.enabled", true);
    });
}

struct CachedUaSheets {
    lock: SharedRwLock,
    base: ServoArc<Stylesheet>,
    scripting: ServoArc<Stylesheet>,
    quirks: ServoArc<Stylesheet>,
}

thread_local! {
    // Every document takes the lock of these sheets, and a rule change writes under it. Tests run
    // side by side on threads, where one lock for all of them would make those writes panic.
    static UA_SHEETS: Rc<CachedUaSheets> = Rc::new(CachedUaSheets::parse());
}

fn cached_ua_sheets() -> Rc<CachedUaSheets> {
    UA_SHEETS.with(Rc::clone)
}

impl CachedUaSheets {
    fn parse() -> Self {
        let lock = SharedRwLock::new();
        let url = Url::parse("about:ua").expect("static URL must parse");
        let build = |css: &str| {
            let sheet = Stylesheet::from_str(
                css,
                UrlExtraData::from(url.clone()),
                Origin::UserAgent,
                ServoArc::new(lock.wrap(style::media_queries::MediaList::empty())),
                lock.clone(),
                None,
                None,
                QuirksMode::NoQuirks,
                AllowImportRules::No,
            );
            ServoArc::new(sheet)
        };
        let base = build(ua_css::HTML_UA_CSS);
        let scripting_css = format!(
            "@namespace url(http://www.w3.org/1999/xhtml);\n{}",
            ua_css::SCRIPTING_UA_CSS
        );
        let scripting = build(&scripting_css);
        let quirks = build(ua_css::QUIRKS_UA_CSS);
        Self {
            lock,
            base,
            scripting,
            quirks,
        }
    }
}

/// What the fragment of `url` can name: the fragment as written, then percent-decoded when that
/// differs. Kept per document, since each change to an id or a name compares with these.
fn fragment_names(url: &Url) -> Vec<String> {
    let Some(raw) = url.fragment().filter(|raw| !raw.is_empty()) else {
        return Vec::new();
    };
    let mut names = vec![raw.to_owned()];
    let decoded = percent_decode(raw);
    if decoded != raw {
        names.push(decoded);
    }
    names
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).ok();
            if let Some(value) = hex.and_then(|hex| u8::from_str_radix(hex, 16).ok()) {
                out.push(value);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn make_media_data(
    viewport: Viewport,
    quirks_mode: QuirksMode,
    print_media: bool,
    dark_scheme: bool,
) -> style::device::servo::MediaData {
    let media_type = if print_media {
        MediaType::print()
    } else {
        MediaType::screen()
    };
    let prefers_color_scheme = if dark_scheme {
        style::queries::values::PrefersColorScheme::Dark
    } else {
        style::queries::values::PrefersColorScheme::Light
    };
    style::device::servo::MediaData {
        media_type,
        viewport_size: euclid::Size2D::new(viewport.width, viewport.height),
        device_size: euclid::Size2D::new(
            viewport.width * viewport.hidpi_scale,
            viewport.height * viewport.hidpi_scale,
        ),
        device_pixel_ratio: euclid::Scale::new(viewport.hidpi_scale),
        quirks_mode,
        prefers_color_scheme,
        prefers_contrast: style::queries::values::PrefersContrast::NoPreference,
        prefers_reduced_motion: style::queries::values::PrefersReducedMotion::NoPreference,
        prefers_reduced_transparency:
            style::queries::values::PrefersReducedTransparency::NoPreference,
        primary_pointer_capabilities: style::servo::media_features::PointerCapabilities::FINE
            | style::servo::media_features::PointerCapabilities::HOVER,
        all_pointer_capabilities: style::servo::media_features::PointerCapabilities::FINE
            | style::servo::media_features::PointerCapabilities::HOVER,
    }
}

fn media_list_matches(
    list: &MediaList,
    device: &Device,
    quirks_mode: QuirksMode,
    guard: &SharedRwLockReadGuard,
) -> bool {
    let custom = style::stylesheets::CustomMediaMap::default();
    let mut evaluator = style::stylesheets::CustomMediaEvaluator::new(&custom, guard);
    list.evaluate(device, quirks_mode, &mut evaluator)
}

fn sheet_conditional_rules_need_epoch(
    sheet: &Stylesheet,
    guard: &SharedRwLockReadGuard,
    old_device: &Device,
    new_device: &Device,
    quirks_mode: QuirksMode,
) -> bool {
    let sheet_media = sheet.media.read_with(guard);
    let contents = sheet.contents.read_with(guard);
    let rules = contents.rules(guard);
    if !sheet_media.is_empty() {
        let old_matches = media_list_matches(sheet_media, old_device, quirks_mode, guard);
        let new_matches = media_list_matches(sheet_media, new_device, quirks_mode, guard);
        if old_matches != new_matches {
            return rules
                .iter()
                .any(|rule| !crate::rule_change::is_judged(rule, guard));
        }
        if !new_matches {
            return false;
        }
    }
    rules_media_changed_need_epoch(rules, guard, old_device, new_device, quirks_mode)
}

fn rules_media_changed_need_epoch(
    rules: &[CssRule],
    guard: &SharedRwLockReadGuard,
    old_device: &Device,
    new_device: &Device,
    quirks_mode: QuirksMode,
) -> bool {
    for rule in rules {
        if let CssRule::Media(media_rule) = rule {
            let media_queries = media_rule.media_queries.read_with(guard);
            let old_matches = media_list_matches(media_queries, old_device, quirks_mode, guard);
            let new_matches = media_list_matches(media_queries, new_device, quirks_mode, guard);
            let children = media_rule.rules.read_with(guard);
            if old_matches != new_matches {
                if children
                    .0
                    .iter()
                    .any(|child| !crate::rule_change::is_judged(child, guard))
                {
                    return true;
                }
            } else if new_matches
                && rules_media_changed_need_epoch(
                    &children.0,
                    guard,
                    old_device,
                    new_device,
                    quirks_mode,
                )
            {
                return true;
            }
        } else if rules_media_changed_need_epoch(
            rule.children(guard),
            guard,
            old_device,
            new_device,
            quirks_mode,
        ) {
            return true;
        }
    }
    false
}

fn make_stylo_device(
    viewport: Viewport,
    quirks_mode: QuirksMode,
    print_media: bool,
    dark_scheme: bool,
) -> Device {
    let media_data = make_media_data(viewport, quirks_mode, print_media, dark_scheme);
    let initial = style::properties::ComputedValues::initial_values_with_font_override(
        style::properties::style_structs::Font::initial_values(),
    );
    Device::new(
        initial,
        Box::new(stylo_bridge::WaveFontMetricsProvider),
        Box::from("Submit"),
        (0x9e37_79b9_7f4a_7c15, 0xbf58_476d_1ce4_e5b9),
        media_data,
    )
}

#[cfg(test)]
mod tests {
    use super::{
        Damage, Document, FormControlState, NodeId, NodeKind, SetAttrOutcome, TreeLinks, Viewport,
        NODE_STYLE_DIRTY,
    };
    use crate::element::{CaretHint, NamespaceId, ShadowRootMode, EL_CONTENTEDITABLE};
    use crate::text_buf::TEXT_CHUNK_BYTES;
    use markup5ever::{local_name, LocalName, Namespace, Prefix};
    use std::mem::size_of;
    use stylo_dom::ElementState;
    use url::Url;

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
        let mut cur = doc.links(parent).and_then(|links| links.first_child());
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
            assert_eq!(
                doc.links(parent).and_then(|links| links.first_child()),
                None
            );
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
    fn node_limit_degrades_to_overflow_without_panicking() {
        let mut doc = Document::new();
        doc.set_node_limit(4);
        let ids: Vec<NodeId> = (0..8).map(|_| doc.create_node(NodeKind::Element)).collect();
        assert_eq!(doc.nodes.len(), 4);
        assert!(ids.contains(&NodeId::OVERFLOW));
        assert!(!doc.append_child(doc.root(), NodeId::OVERFLOW));
        doc.append_fresh_child(doc.root(), NodeId::OVERFLOW);
        let frag = doc.parse_fragment(
            "<p><span>x</span></p>",
            markup5ever::LocalName::from("div"),
            crate::element::NamespaceId::Html,
            false,
        );
        assert_eq!(frag, NodeId::OVERFLOW);
        assert!(doc.links(doc.root()).is_some());
        assert!(doc.nodes.len() <= 4);
        assert!(super::MAX_NODES < 0x0100_0000);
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
    fn a_changed_child_list_flags_the_parent_without_making_it_dirty() {
        let mut doc = Document::new();
        let element = |doc: &mut Document, name: &str| {
            doc.create_element(LocalName::from(name), NamespaceId::Html, None)
        };
        let body = element(&mut doc, "body");
        let [old, new] = [(); 2].map(|()| element(&mut doc, "div"));
        let [first, last, child] = [(); 3].map(|()| element(&mut doc, "p"));
        doc.append_child(doc.root(), body);
        for (parent, node) in [(body, old), (body, new), (old, first), (new, last)] {
            doc.append_child(parent, node);
        }
        let mut change = |label: &str, parents: &[NodeId], run: &dyn Fn(&mut Document)| {
            doc.clear_all_layout_dirty();
            run(&mut doc);
            for node in [body, old, new] {
                let is_flagged = node == body || parents.contains(&node);
                assert_eq!(
                    doc.has_dirty_layout_descendants(node),
                    is_flagged,
                    "{label}"
                );
                assert!(!doc.is_layout_dirty(node), "{label}");
            }
            assert!(!doc.is_layout_dirty(first), "{label}");
            assert!(!doc.is_layout_dirty(last), "{label}");
        };
        change("append", &[old], &|doc| {
            doc.append_child(old, child);
        });
        change("move", &[old, new], &|doc| {
            doc.insert_before(last, child);
        });
        change("detach", &[new], &|doc| doc.detach_node(child));
        change("insert", &[old], &|doc| {
            doc.insert_before(first, child);
        });
        change("remove", &[old], &|doc| doc.remove_node(child));
    }

    #[test]
    fn a_changed_child_list_makes_a_shadow_host_dirty() {
        let mut doc = Document::new();
        let host = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
        doc.append_child(doc.root(), host);
        doc.attach_shadow(host, ShadowRootMode::Open)
            .expect("shadow root");
        let child = doc.create_element(LocalName::from("p"), NamespaceId::Html, None);
        doc.clear_all_layout_dirty();
        doc.append_child(host, child);
        assert!(doc.is_layout_dirty(host));
        doc.clear_all_layout_dirty();
        doc.remove_node(child);
        assert!(doc.is_layout_dirty(host));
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
            // Text that fits takes the place of the old one, so the old one has to go first.
            doc.set_text(text, "");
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

        doc.compact_text_buffer();
        doc.compact_attr_and_string_pools();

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
    fn a_parsed_page_is_copied_only_if_its_texts_reserve_far_more_than_they_need() {
        let row = "<p class='a b' title='a title of more than thirty-two bytes'>text</p>";
        let mut doc = Document::from_html(&row.repeat(3_000));
        let places = |doc: &Document| {
            let texts = doc
                .iter_nodes()
                .filter_map(|(_, links)| links.text_span())
                .map(|span| doc.text_buf.get(span).as_ptr())
                .collect::<Vec<_>>();
            (texts, doc.attr_pool.attrs.as_ptr())
        };
        let parsed = places(&doc);
        doc.settle_parsed_pools();
        assert!(places(&doc) == parsed, "nothing moved");
        assert_eq!(doc.attr_pool.added_bytes, 0);

        // The parser hands on a long text in pieces, and each may double what is reserved for it.
        // Large inline scripts are common, so this space is worth a copy.
        let script = "call(1);".repeat(150_000);
        let mut doc = Document::from_html(&format!("<script>{script}</script>{row}"));
        doc.settle_parsed_pools();
        let limit = script.len() + script.len() / 4 + 2 * super::TEXT_CHUNK_BYTES;
        let reserved = doc.text_buf.reserved_bytes();
        assert!(reserved <= limit, "{reserved} bytes for {}", script.len());
        let found = doc.query_selector(doc.root(), "script").expect("selector");
        let text = doc.last_child(found.expect("script")).expect("text");
        assert_eq!(doc.text(text), Some(script.as_str()));
    }

    /// What the pools of a small document may hold between compactions: the growth that is left
    /// alone, a chunk that is being filled, and the live data.
    const POOL_BOUND: usize = super::MIN_POOL_GROWTH + 2 * super::TEXT_CHUNK_BYTES;

    fn write_attr(doc: &mut Document, node: NodeId, name: &str, value: &str) {
        assert!(doc.set_attr(node, LocalName::from(name), NamespaceId::None, None, value));
    }

    fn two_paragraphs() -> (Document, NodeId, NodeId) {
        let doc = Document::from_html(
            "<!doctype html><body>\
             <p id=target class='a b' title='a title of more than thirty-two bytes'>x</p>\
             <p id=other style='color: rgb(1, 2, 3); width: 10px'>y</p></body>",
        );
        let target = doc.get_element_by_id("target").expect("target");
        let other = doc.get_element_by_id("other").expect("other");
        (doc, target, other)
    }

    fn assert_two_paragraphs(doc: &Document, target: NodeId, other: NodeId) {
        assert_eq!(doc.get_element_by_id("target"), Some(target));
        assert_eq!(doc.get_element_by_id("other"), Some(other));
        let read = |node, name: &str| doc.attr(node, &LocalName::from(name));
        assert_eq!(
            read(target, "title"),
            Some("a title of more than thirty-two bytes")
        );
        assert_eq!(
            read(other, "style"),
            Some("color: rgb(1, 2, 3); width: 10px")
        );
        let found = doc.query_selector(doc.root(), "#other[style]");
        assert_eq!(found, Ok(Some(other)));
    }

    #[test]
    fn style_writes_keep_the_string_pool_bounded() {
        let (mut doc, target, other) = two_paragraphs();
        let writes = 100_000;
        let (mut added, mut compactions) = (0, 0);
        for i in 0..writes {
            let value = format!("transform: translate({i}px, 0px); opacity: 0.5");
            let before = doc.strings.total_bytes();
            write_attr(&mut doc, target, "style", &value);
            added += value.len() + size_of::<super::TextSpan>();
            assert_eq!(
                doc.attr(target, &LocalName::from("style")),
                Some(value.as_str())
            );
            let reserved = doc.strings.reserved_bytes();
            assert!(reserved <= POOL_BOUND, "write {i}: {reserved} bytes");
            if doc.strings.total_bytes() < before {
                compactions += 1;
                assert_two_paragraphs(&doc, target, other);
                let classes = doc.query_selector(doc.root(), "#target.a.b");
                assert_eq!(classes, Ok(Some(target)));
            }
        }
        assert!(compactions > 0);
        let allowed = added / super::MIN_POOL_GROWTH + 1;
        assert!(compactions <= allowed, "{compactions} > {allowed}");
    }

    #[test]
    fn class_and_presence_writes_keep_the_attribute_pool_bounded() {
        let (mut doc, target, other) = two_paragraphs();
        let hidden = LocalName::from("hidden");
        for i in 0..50_000 {
            let class = if i % 2 == 0 { "c d e" } else { "f g h" };
            write_attr(&mut doc, target, "class", class);
            write_attr(&mut doc, target, "hidden", "");
            assert!(doc.remove_attr(target, &hidden, NamespaceId::None));
            let bytes = doc.attr_pool_bytes();
            assert!(bytes <= POOL_BOUND, "write {i}: {bytes} bytes");
        }
        assert_two_paragraphs(&doc, target, other);
        let classes = doc.query_selector(doc.root(), "#target.f.g.h:not(.a, .c)");
        assert_eq!(classes, Ok(Some(target)));
        assert_eq!(doc.attr(target, &hidden), None);
    }

    #[test]
    fn unchanged_writes_store_nothing_but_still_count_as_writes() {
        let (mut doc, target, other) = two_paragraphs();
        let style = "color: rgb(1, 2, 3); width: 10px";
        doc.resolve_styles();
        let bytes = doc.attr_pool_bytes();
        for _ in 0..1_000 {
            doc.take_damage();
            write_attr(&mut doc, other, "style", style);
            assert!(doc.damage().contains(Damage::STYLE));
            write_attr(&mut doc, target, "class", "a b");
            write_attr(&mut doc, target, "id", "target");
        }
        assert_eq!(doc.attr_pool_bytes(), bytes);
        doc.resolve_styles();
        assert_eq!(
            computed_color(&doc, other),
            style::color::AbsoluteColor::srgb_legacy(1, 2, 3, 1.0)
        );
        assert_two_paragraphs(&doc, target, other);
    }

    #[test]
    fn pools_that_are_mostly_live_are_not_copied() {
        let mut doc = Document::new();
        let mut nodes = Vec::new();
        let mut stored = 0;
        for i in 0..10_000 {
            let node = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
            write_attr(&mut doc, node, "title", &format!("{i:0100}"));
            let bytes = doc.strings.total_bytes();
            assert_eq!(bytes, stored + 100, "write {i}");
            stored = bytes;
            nodes.push(node);
        }
        for (i, &node) in nodes.iter().enumerate() {
            let title = doc.attr(node, &LocalName::from("title"));
            assert_eq!(title, Some(format!("{i:0100}").as_str()));
        }
    }

    #[test]
    fn joined_texts_do_not_keep_a_chunk_each() {
        let mut doc = Document::new();
        let div = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
        doc.append_child(doc.root(), div);
        let joins = 200;
        let mut nodes = Vec::new();
        for i in 0..joins {
            let text = doc.create_text(&i.to_string());
            doc.append_child(div, text);
            nodes.push(text);
        }
        let mut compactions = 0;
        for &node in &nodes {
            assert!(doc.append_text_in_place(node, " more"));
            let joined = doc.text_buf.reserved_bytes();
            doc.release_scratch();
            let reserved = doc.text_buf.reserved_bytes();
            assert!(reserved <= super::MIN_POOL_GROWTH, "{reserved} bytes");
            compactions += usize::from(reserved < joined);
        }
        assert!(compactions <= joins / 3, "{compactions} compactions");
        for (i, &node) in nodes.iter().enumerate() {
            assert_eq!(doc.text(node), Some(format!("{i} more").as_str()));
        }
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
        assert!(!damage.contains(Damage::COUNTERS));
        assert!(!damage.contains(Damage::SLOTS));
        let state = doc.element(input).expect("element").state();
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
    fn only_text_in_the_place_of_other_text_keeps_the_boxes() {
        let mut doc = Document::new();
        let div = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
        let [first, second, third] = ["one", "two", "three"].map(|text| doc.create_text(text));
        doc.append_child(doc.root(), div);
        doc.append_child(div, first);
        doc.take_damage();
        let builds_boxes = |doc: &Document| {
            let damage = doc.damage();
            assert!(damage.contains(Damage::STYLE | Damage::LAYOUT | Damage::PAINT));
            damage.contains(Damage::CONSTRUCT_BOX) || damage.contains(Damage::COUNTERS)
        };
        doc.detach_node(first);
        assert!(builds_boxes(&doc), "the text is gone");
        doc.append_child(div, second);
        assert!(!builds_boxes(&doc), "another text took its place");
        doc.remove_node(second);
        doc.append_child(div, third);
        assert!(!builds_boxes(&doc));
        assert!(doc.replaced_texts().eq([(first, third)]));

        doc.detach_node(third);
        assert_eq!(doc.take_damage(), Damage::ALL);
        doc.append_child(div, first);
        assert!(builds_boxes(&doc), "a layout may have run without any text");
        doc.take_damage();
        doc.append_child(div, third);
        doc.take_damage();
        doc.detach_node(third);
        assert!(builds_boxes(&doc), "it was not the only child");
    }

    #[test]
    fn dirty_nodes_are_found_once_and_only_in_the_document() {
        let mut doc = Document::from_html("<div><p>slotted</p></div>");
        let find = |doc: &Document, selector: &str| {
            let found = doc.query_selector(doc.root(), selector);
            found.expect("selector").expect("element")
        };
        let (host, slotted) = (find(&doc, "div"), find(&doc, "p"));
        let shadow = doc.attach_shadow(host, ShadowRootMode::Open);
        assert!(doc.set_inner_html(shadow.expect("shadow"), "<section><slot></slot></section>"));
        doc.resolve_styles();
        doc.clear_all_layout_dirty();
        assert!(doc.layout_dirty_nodes().is_empty());
        let outside = doc.create_element(LocalName::from("input"), NamespaceId::Html, None);
        doc.mark_layout_dirty(outside);
        doc.mark_layout_dirty(slotted);
        assert_eq!(doc.layout_dirty_nodes(), [slotted]);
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
            .and_then(|links| links.first_child())
            .expect("top div");
        doc.mark_style_subtree_dirty(top);
        let top_flags = doc.links(top).expect("top").flags();
        assert_ne!(top_flags & NODE_STYLE_SUBTREE_DIRTY, 0);
        assert_ne!(top_flags & NODE_STYLE_DIRTY, 0);
        assert_ne!(
            doc.links(doc.root()).expect("root").flags() & NODE_STYLE_DESCENDANT_DIRTY,
            0
        );
        let deepest = *children.last().expect("deepest");
        assert_eq!(
            doc.links(deepest).expect("deepest").flags() & NODE_STYLE_DIRTY,
            0
        );
        let dirty = doc.collect_style_dirty_elements();
        assert_eq!(dirty.len(), 65);
        assert_ne!(
            doc.links(deepest).expect("deepest").flags() & NODE_STYLE_DIRTY,
            0
        );
        assert_eq!(
            doc.links(deepest).expect("deepest").flags() & NODE_STYLE_SUBTREE_DIRTY,
            0
        );
        doc.clear_style_dirty();
        assert_eq!(
            doc.links(deepest).expect("deepest").flags() & NODE_STYLE_DIRTY,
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
            .state()
            .contains(ElementState::DISABLED));
        assert!(doc.remove_attr(fieldset, &LocalName::from("disabled"), NamespaceId::None));
        assert!(doc
            .element(input)
            .expect("input")
            .state()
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
            .state()
            .contains(ElementState::READWRITE));
        assert!(doc.remove_attr(
            editable,
            &LocalName::from("contenteditable"),
            NamespaceId::None
        ));
        assert!(doc
            .element(span)
            .expect("span")
            .state()
            .contains(ElementState::READONLY));
    }

    #[test]
    fn contenteditable_removed_last_attr_and_late_child_text_len() {
        let mut doc = Document::new();
        let body = doc.create_element(LocalName::from("body"), NamespaceId::Html, None);
        doc.append_child(doc.root(), body);
        let editable = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
        doc.append_child(body, editable);
        doc.set_attr(
            editable,
            LocalName::from("contenteditable"),
            NamespaceId::None,
            None,
            "true",
        );
        let late = doc.create_element(LocalName::from("span"), NamespaceId::Html, None);
        doc.append_child(editable, late);
        assert!(doc.element(late).expect("late").flags & EL_CONTENTEDITABLE != 0);
        assert!(doc.remove_attr(
            editable,
            &LocalName::from("contenteditable"),
            NamespaceId::None
        ));
        assert!(!doc.has_contenteditable_attr());
        let after = doc.create_element(LocalName::from("em"), NamespaceId::Html, None);
        doc.append_child(editable, after);
        assert_eq!(
            doc.element(after).expect("after").flags & EL_CONTENTEDITABLE,
            0
        );
        assert_eq!(
            doc.element(late).expect("late").flags & EL_CONTENTEDITABLE,
            0
        );
        let short = doc.create_text("hi");
        let long = doc.create_text("more than seven bytes");
        assert_eq!(doc.text_len(short), 2);
        assert_eq!(doc.text_len(long), 21);
        assert_eq!(doc.text_len(editable), 0);
    }

    #[test]
    fn fieldset_disabled_reaches_deep_descendant() {
        use stylo_dom::ElementState;
        let mut doc = Document::new();
        let fieldset = doc.create_element(LocalName::from("fieldset"), NamespaceId::Html, None);
        let input = doc.create_element(LocalName::from("input"), NamespaceId::Html, None);
        doc.append_child(doc.root(), fieldset);
        let mut parent = fieldset;
        for _ in 0..300 {
            let div = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
            doc.append_child(parent, div);
            parent = div;
        }
        doc.append_child(parent, input);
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
            .state()
            .contains(ElementState::DISABLED));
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
        assert!(doc.set_text(text, "@font-face { font-family: a; src: url(a) }"));
        doc.settle_style_elements();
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
        assert_eq!(doc.style_epoch(), epoch);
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
    fn subtree_style_count_counts_leaf_nested_and_shadow_styles() {
        let mut doc = Document::new();
        let connected = |doc: &Document| {
            doc.rare_doc
                .as_ref()
                .map_or(0, |rare| rare.connected_style_elements)
        };
        let style = doc.create_element(LocalName::from("style"), NamespaceId::Html, None);
        doc.append_child(doc.root(), style);
        assert_eq!(connected(&doc), 1);
        let outer = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
        let inner = doc.create_element(LocalName::from("section"), NamespaceId::Html, None);
        let nested = doc.create_element(LocalName::from("style"), NamespaceId::Html, None);
        doc.append_child(doc.root(), outer);
        doc.append_child(outer, inner);
        doc.append_child(inner, nested);
        assert_eq!(connected(&doc), 2);
        let host = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
        doc.append_child(doc.root(), host);
        let shadow = doc
            .attach_shadow(host, ShadowRootMode::Open)
            .expect("shadow root");
        let shadow_style = doc.create_element(LocalName::from("style"), NamespaceId::Html, None);
        doc.append_child(shadow, shadow_style);
        assert_eq!(connected(&doc), 3);
        doc.remove_node(host);
        assert_eq!(connected(&doc), 2);
    }

    #[test]
    fn style_with_two_text_children_joins_rules() {
        let mut doc = Document::from_html(
            "<!doctype html><html><body><div id='a'>a</div><div id='b'>b</div>\
             <div id='c'>c</div></body></html>",
        );
        let style = doc.create_element(LocalName::from("style"), NamespaceId::Html, None);
        doc.append_child(doc.root(), style);
        let pad = "a{}\n".repeat(60);
        let first = doc.create_text(&format!("{pad}#a {{ color: rgb(1, 2, 3); }} #c {{ color:"));
        let second = doc.create_text(&format!(
            " rgb(1, 2, 3); }}\n{pad}#b {{ color: rgb(1, 2, 3); }}"
        ));
        doc.append_child(style, first);
        doc.append_child(style, second);
        assert!(doc.text(first).expect("first").len() >= 256);
        assert!(doc.text(second).expect("second").len() >= 256);
        doc.settle_style_elements();
        doc.resolve_styles();
        let color = style::color::AbsoluteColor::srgb_legacy(1, 2, 3, 1.0);
        for id in ["a", "b", "c"] {
            let node = doc.get_element_by_id(id).expect("element");
            assert_eq!(computed_color(&doc, node), color);
        }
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
            .state()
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
            .state()
            .contains(ElementState::READWRITE));
        assert!(doc.remove_attr(
            editable,
            &LocalName::from("contenteditable"),
            NamespaceId::None
        ));
        assert!(doc
            .element(span)
            .expect("span")
            .state()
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
            .state()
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
            .state()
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
            .state()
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
            .state()
            .contains(ElementState::INVALID));
        let option = doc.create_element(LocalName::from("option"), NamespaceId::Html, None);
        let text = doc.create_text("a");
        doc.append_child(option, text);
        doc.append_child(select, option);
        let select_state = doc.element(select).expect("select").state();
        assert!(select_state.contains(ElementState::VALID));
        assert!(doc
            .element(option)
            .expect("option")
            .state()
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
            .state()
            .contains(ElementState::PLACEHOLDER_SHOWN));
        let content = doc.create_text("hello");
        doc.append_child(textarea, content);
        let textarea_state = doc.element(textarea).expect("textarea").state();
        assert!(textarea_state.contains(ElementState::VALID));
        assert!(!textarea_state.contains(ElementState::PLACEHOLDER_SHOWN));
    }

    fn node_validity(doc: &Document, node: NodeId) -> (bool, bool) {
        let matches = |selector: &str| {
            crate::stylo_bridge::matches_selector(doc, node, selector).expect("selector")
        };
        (matches(":valid"), matches(":invalid"))
    }

    fn validity_flags(doc: &Document, id: &str) -> (bool, bool) {
        node_validity(doc, doc.get_element_by_id(id).expect("element"))
    }

    fn assert_form_validity(doc: &Document, id: &str, fresh_html: &str, invalid: bool) {
        let fresh = Document::from_html(fresh_html);
        let got = validity_flags(doc, id);
        assert_eq!(got, validity_flags(&fresh, id), "{fresh_html} #{id}");
        assert_eq!(got, (!invalid, invalid), "{fresh_html} #{id}");
    }

    #[test]
    fn form_and_fieldset_validity_follow_their_controls() {
        let cases: &[(&str, &[(&str, bool)])] = &[
            (
                "<form id=f></form><fieldset id=s></fieldset>",
                &[("f", false), ("s", false)],
            ),
            ("<form id=f><input></form>", &[("f", false)]),
            ("<form id=f><input required></form>", &[("f", true)]),
            (
                "<form id=f><div><input required disabled></div></form>",
                &[("f", false)],
            ),
            (
                "<form id=f><fieldset id=s><input required></fieldset></form>",
                &[("f", true), ("s", true)],
            ),
            (
                "<form id=f><fieldset id=s disabled><input required></fieldset></form>",
                &[("f", false), ("s", false)],
            ),
            ("<form id=f></form><input required form=f>", &[("f", true)]),
            (
                "<form id=f><input type=hidden required></form>",
                &[("f", false)],
            ),
            (
                "<form id=f><input type=number value=3 max=2></form>",
                &[("f", true)],
            ),
            (
                "<form id=f><select required><option value></select></form>",
                &[("f", true)],
            ),
            (
                "<form id=f><select multiple required><option value selected></select></form>",
                &[("f", false)],
            ),
            (
                "<form id=f><select required size=4><option value selected></select></form>",
                &[("f", false)],
            ),
            (
                "<form id=f><select required><option>a<option value selected></select></form>",
                &[("f", false)],
            ),
            (
                "<form id=f><select required><optgroup><option value></optgroup></select></form>",
                &[("f", false)],
            ),
            (
                "<form id=f><textarea required></textarea></form>",
                &[("f", true)],
            ),
            (
                "<form id=f><input readonly required></form>",
                &[("f", false)],
            ),
            (
                "<fieldset id=s><fieldset id=s2><input required></fieldset></fieldset>",
                &[("s", true), ("s2", true)],
            ),
            (
                "<form id=f><input type=email value=x></form>",
                &[("f", true)],
            ),
        ];
        for (html, expected) in cases {
            let doc = Document::from_html(&format!("<!doctype html>{html}"));
            for &(id, invalid) in *expected {
                assert_eq!(
                    validity_flags(&doc, id),
                    (!invalid, invalid),
                    "{html} #{id}"
                );
            }
        }
    }

    #[test]
    fn form_validity_follows_control_edits_like_a_fresh_parse() {
        let mut doc = Document::from_html("<!doctype html><form id=f><input id=i required></form>");
        let input = doc.get_element_by_id("i").expect("input");
        assert!(doc.set_text_input_value(input, "x"));
        doc.resolve_styles();
        assert_form_validity(
            &doc,
            "f",
            "<!doctype html><form id=f><input id=i required value=x></form>",
            false,
        );

        let mut doc = Document::from_html("<!doctype html><form id=f><input id=i required></form>");
        let input = doc.get_element_by_id("i").expect("input");
        doc.remove_node(input);
        doc.resolve_styles();
        assert_form_validity(&doc, "f", "<!doctype html><form id=f></form>", false);

        let mut doc = Document::from_html(
            "<!doctype html><form id=a><input id=i required></form><form id=b></form>",
        );
        let input = doc.get_element_by_id("i").expect("input");
        let second = doc.get_element_by_id("b").expect("second form");
        assert!(doc.append_child(second, input));
        doc.resolve_styles();
        let fresh = "<!doctype html><form id=a></form><form id=b><input id=i required></form>";
        assert_form_validity(&doc, "a", fresh, false);
        assert_form_validity(&doc, "b", fresh, true);

        let mut doc = Document::from_html(
            "<!doctype html><form id=a><div id=d><input id=i required></div></form><form id=b></form>",
        );
        let div = doc.get_element_by_id("d").expect("div");
        let second = doc.get_element_by_id("b").expect("second form");
        assert!(doc.append_child(second, div));
        doc.resolve_styles();
        let fresh =
            "<!doctype html><form id=a></form><form id=b><div id=d><input id=i required></div></form>";
        assert_form_validity(&doc, "a", fresh, false);
        assert_form_validity(&doc, "b", fresh, true);

        let mut doc = Document::from_html("<!doctype html><form id=f><input id=i required></form>");
        let form = doc.get_element_by_id("f").expect("form");
        doc.detach_node(form);
        doc.resolve_styles();
        assert_eq!(node_validity(&doc, form), (false, true));

        let mut doc = Document::from_html("<!doctype html><form id=f><input required></form>");
        let form = doc.get_element_by_id("f").expect("form");
        let clone = doc.deep_clone_node(form);
        doc.resolve_styles();
        assert_eq!(node_validity(&doc, clone), (false, true));

        let mut doc =
            Document::from_html("<!doctype html><form id=g></form><input id=i required form=f>");
        let form = doc.get_element_by_id("g").expect("form");
        assert!(doc.set_attr(form, LocalName::from("id"), NamespaceId::None, None, "f"));
        doc.resolve_styles();
        let fresh = "<!doctype html><form id=f></form><input id=i required form=f>";
        assert_form_validity(&doc, "f", fresh, true);

        let mut doc = Document::from_html(
            "<!doctype html><form id=f><fieldset id=s><input id=i required></fieldset></form>",
        );
        let fieldset = doc.get_element_by_id("s").expect("fieldset");
        assert!(doc.set_attr(
            fieldset,
            LocalName::from("disabled"),
            NamespaceId::None,
            None,
            "",
        ));
        doc.resolve_styles();
        let fresh =
            "<!doctype html><form id=f><fieldset id=s disabled><input id=i required></fieldset></form>";
        assert_form_validity(&doc, "f", fresh, false);
        assert_form_validity(&doc, "s", fresh, false);
        assert!(doc.remove_attr(fieldset, &LocalName::from("disabled"), NamespaceId::None));
        doc.resolve_styles();
        let fresh =
            "<!doctype html><form id=f><fieldset id=s><input id=i required></fieldset></form>";
        assert_form_validity(&doc, "f", fresh, true);
        assert_form_validity(&doc, "s", fresh, true);
    }

    #[test]
    fn form_validity_pass_visits_each_ancestor_once() {
        let mut html = String::from("<!doctype html><body>");
        for _ in 0..2_000 {
            html.push_str("<div></div>");
        }
        html.push_str("<form><input required></form></body>");
        let mut doc = Document::from_html(&html);
        doc.resolve_styles();
        let body = doc
            .query_selector(doc.root(), "body")
            .expect("selector")
            .expect("body");
        crate::FORM_VALIDITY_VISITED_ANCESTORS.with(|count| count.set(0));
        for _ in 0..200 {
            let div = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
            assert!(doc.append_child(body, div));
            doc.refresh_form_validity();
        }
        let visited = crate::FORM_VALIDITY_VISITED_ANCESTORS.with(|count| count.get());
        assert!(visited < 2_000, "visited {visited} ancestors");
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
    fn static_prefs_are_enabled() {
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
            "layout.css.display-ruby.enabled",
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
            "layout.css.display-ruby.enabled" => {
                stylo_static_prefs::pref!("layout.css.display-ruby.enabled")
            }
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
        let clean_before = computed_color(&doc, clean);
        let clean_child_before = computed_color(&doc, clean_child);
        doc.clear_style_dirty();
        doc.set_attr(changed, LocalName::from("id"), NamespaceId::None, None, "a");
        doc.set_attr(
            changed,
            LocalName::from("class"),
            NamespaceId::None,
            None,
            "hot",
        );
        doc.resolve_styles();
        assert_eq!(computed_color(&doc, changed), red());
        assert_eq!(computed_color(&doc, changed_child), red());
        assert_eq!(computed_color(&doc, clean), clean_before);
        assert_eq!(computed_color(&doc, clean_child), clean_child_before);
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
                .and_then(|el| el.rare())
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
        let label = doc.create_text("a");
        doc.append_child(option, label);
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
                .and_then(|el| el.rare())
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
    fn unicode_bidi_ua_rules_isolate_the_expected_elements() {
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

    #[test]
    fn document_size_and_element_size_budgets_hold() {
        #[cfg(target_pointer_width = "32")]
        assert!(
            size_of::<Document>() <= 512,
            "Document is {} bytes",
            size_of::<Document>()
        );
        #[cfg(all(not(debug_assertions), target_pointer_width = "64"))]
        assert!(size_of::<crate::element::ElementData>() <= 48);
        #[cfg(all(not(debug_assertions), target_pointer_width = "32"))]
        assert!(size_of::<crate::element::ElementData>() <= 56);
    }

    #[test]
    fn animation_set_is_exposed_and_resolves_at_time() {
        let mut doc = Document::from_html("<html><body><div id='a'></div></body></html>");
        let div = doc.get_element_by_id("a").expect("div");
        assert!(!doc.has_active_animations());
        assert!(doc.animations().sets.read().is_empty());
        let key = style::animation::AnimationSetKey::new_for_non_pseudo(style::dom::OpaqueNode(
            div.raw() as usize,
        ));
        doc.animations().sets.write().insert(
            key.clone(),
            style::animation::ElementAnimationSet::default(),
        );
        assert!(doc.animations().sets.read().contains_key(&key));
        assert!(!doc.has_active_animations());
        doc.resolve_styles_at(1.25);
        assert!(doc.primary_styles(div).is_some());
        let el = doc.element_mut(div).expect("element");
        assert!(!el.may_have_animations());
        el.set_may_have_animations();
        assert!(el.may_have_animations());
        crate::stylo_bridge::with_doc(&doc, |scope| {
            assert_eq!(scope.node(div).node_id(), div);
        });
    }

    #[test]
    fn set_url_updates_target_pseudo_class() {
        let mut doc = Document::parse_html(
            "<!doctype html><html><body><div id='a'>a</div><div id='b'>b</div></body></html>",
            Url::parse("https://example.test/page").expect("url"),
            Viewport::default(),
        );
        let a = doc.get_element_by_id("a").expect("a");
        let b = doc.get_element_by_id("b").expect("b");
        let m = |doc: &Document, node, sel| crate::stylo_bridge::matches_selector(doc, node, sel);
        assert_eq!(m(&doc, a, ":target"), Ok(false));
        doc.set_url(Url::parse("https://example.test/page#a").expect("url"));
        assert_eq!(m(&doc, a, ":target"), Ok(true));
        assert_eq!(m(&doc, b, ":target"), Ok(false));
        doc.set_url(Url::parse("https://example.test/page#b").expect("url"));
        assert_eq!(m(&doc, a, ":target"), Ok(false));
        assert_eq!(m(&doc, b, ":target"), Ok(true));
        doc.set_url(Url::parse("https://example.test/page").expect("url"));
        assert_eq!(m(&doc, b, ":target"), Ok(false));
    }

    #[test]
    fn checkbox_toggle_reports_paint_damage_without_layout() {
        let mut doc = Document::from_html(
            "<!doctype html><html><body><input id='c' type='checkbox'></body></html>",
        );
        let c = doc.get_element_by_id("c").expect("checkbox");
        doc.resolve_styles();
        doc.take_damage();
        assert!(doc.set_checkbox_checked(c, true));
        let damage = doc.take_damage();
        assert!(damage.contains(Damage::PAINT));
        assert!(!damage.contains(Damage::LAYOUT));
        assert!(!damage.contains(Damage::CONSTRUCT_BOX));
        assert!(doc.set_checkbox_checked(c, true));
        assert!(!doc.take_damage().contains(Damage::PAINT));
    }

    #[test]
    fn set_checkbox_checked_overrides_checked_attribute() {
        let mut doc = Document::from_html(
            "<!doctype html><html><body><input id='c' type='checkbox'><label id='l'></label></body></html>",
        );
        let c = doc.get_element_by_id("c").expect("checkbox");
        let m = |doc: &Document, node, sel| crate::stylo_bridge::matches_selector(doc, node, sel);
        assert_eq!(m(&doc, c, ":checked"), Ok(false));
        assert!(doc.set_checkbox_checked(c, true));
        assert_eq!(m(&doc, c, ":checked"), Ok(true));
        assert!(doc
            .element(c)
            .expect("element")
            .state()
            .contains(ElementState::CHECKED));
        assert!(doc.set_checkbox_checked(c, false));
        assert_eq!(m(&doc, c, ":checked"), Ok(false));
        let state = doc.form_control_state_mut(c).expect("form state");
        if let FormControlState::Checkbox { indeterminate, .. } = state {
            *indeterminate = true;
        }
        doc.refresh_element_state(c);
        assert_eq!(m(&doc, c, ":indeterminate"), Ok(true));
        assert_eq!(m(&doc, c, ":checked"), Ok(false));
    }

    #[test]
    fn range_value_uses_bounds_set_after_control_creation() {
        let mut doc = Document::from_html("<input id='r' type='range'>");
        let r = doc.get_element_by_id("r").expect("range");
        assert!(doc.set_range_input_value(r, 50.0));
        for (attr, raw) in [("min", "1"), ("max", "10"), ("step", "0.5")] {
            doc.set_attr(r, LocalName::from(attr), NamespaceId::None, None, raw);
        }
        assert!(doc.set_range_input_value(r, 2.5));
        let Some(FormControlState::Range {
            value,
            min,
            max,
            step,
        }) = doc.form_control_state(r)
        else {
            panic!("expected range state");
        };
        assert_eq!((*value, *min, *max, *step), (2.5, 1.0, 10.0, 0.5));
    }

    #[test]
    fn set_text_input_value_updates_live_state_and_placeholder() {
        let mut doc = Document::from_html(
            "<!doctype html><html><body><input id='i' placeholder='hint'></body></html>",
        );
        let i = doc.get_element_by_id("i").expect("input");
        let m = |doc: &Document, node, sel| crate::stylo_bridge::matches_selector(doc, node, sel);
        assert_eq!(m(&doc, i, ":placeholder-shown"), Ok(true));
        assert!(doc.set_text_input_value(i, "hello"));
        match doc.form_control_state(i).expect("form state") {
            FormControlState::TextInput {
                value,
                value_dirty,
                selection,
                ..
            } => {
                assert_eq!(value, "hello");
                assert!(*value_dirty);
                assert_eq!(*selection, (5, 5));
            }
            _ => panic!("expected text input state"),
        }
        assert_eq!(m(&doc, i, ":placeholder-shown"), Ok(false));
        assert!(doc.set_text_input_value(i, ""));
        assert_eq!(m(&doc, i, ":placeholder-shown"), Ok(true));
        assert!(doc.set_text_input_selection(i, 1, 3));
        match doc.form_control_state(i).expect("form state") {
            FormControlState::TextInput { selection, .. } => assert_eq!(*selection, (0, 0)),
            _ => panic!("expected text input state"),
        }
    }

    #[test]
    fn text_input_selection_snaps_to_a_char_boundary() {
        let mut doc = Document::from_html("<!doctype html><input id='i'>");
        let i = doc.get_element_by_id("i").expect("input");
        assert!(doc.set_text_input_value(i, "aéb"));
        let selection = |doc: &Document| match doc.form_control_state(i).expect("state") {
            FormControlState::TextInput { selection, .. } => *selection,
            _ => panic!("expected text input state"),
        };
        assert!(doc.set_text_input_selection(i, 2, 3));
        assert_eq!(selection(&doc), (1, 3));
    }

    #[test]
    fn what_a_field_shows_leaves_the_boxes_alone() {
        let mut doc = Document::from_html(
            "<!doctype html><input id='a' placeholder='hint'><textarea id='b'>Will</textarea>\
             <input id='c' type='submit'>",
        );
        let [a, b, c] = ["a", "b", "c"].map(|id| doc.get_element_by_id(id).expect("control"));
        doc.resolve_styles();
        let settle = |doc: &mut Document| {
            doc.clear_all_layout_dirty();
            doc.clear_unstyled_change();
            let _ = doc.take_damage();
            doc.take_changed_fields()
        };
        let set = |doc: &mut Document, node: NodeId, name: &str, value: &str| {
            doc.set_attr(node, LocalName::from(name), NamespaceId::None, None, value);
        };
        settle(&mut doc);
        type Change<'a> = &'a dyn Fn(&mut Document);
        let changes: [(NodeId, Change<'_>); 7] = [
            (a, &|doc| set(doc, a, "value", "Will")),
            (a, &|doc| set(doc, a, "placeholder", "other")),
            (a, &|doc| assert!(doc.set_text_input_value(a, "Willi"))),
            (a, &|doc| assert!(doc.set_text_input_selection(a, 1, 1))),
            (b, &|doc| {
                let text = doc.children(b)[0];
                assert!(doc.set_text(text, "Will\niii"));
            }),
            (b, &|doc| {
                let text = doc.children(b)[0];
                assert!(doc.append_text_in_place(text, "\nmmm"));
            }),
            (b, &|doc| {
                let text = doc.children(b)[0];
                doc.remove_node(text);
                let text = doc.create_text("no");
                assert!(doc.append_child(b, text));
            }),
        ];
        for (index, (node, change)) in changes.into_iter().enumerate() {
            change(&mut doc);
            assert!(doc.layout_dirty_nodes().is_empty(), "change {index}");
            assert!(!doc.has_unstyled_change(), "change {index}");
            for damage in [Damage::CONSTRUCT_BOX, Damage::LAYOUT] {
                assert!(!doc.damage().contains(damage), "change {index}");
            }
            assert_eq!(settle(&mut doc), [node], "change {index}");
        }
        set(&mut doc, c, "value", "a button is as wide as its label");
        assert_eq!(doc.layout_dirty_nodes(), [c]);
        assert!(doc.has_unstyled_change());
    }

    #[test]
    fn a_caret_hint_lasts_until_something_else_moves_the_caret() {
        let mut doc = Document::from_html("<textarea id='a'>Will iii</textarea><input id='b'>");
        let [a, b] = ["a", "b"].map(|id| doc.get_element_by_id(id).expect("field"));
        let hint = CaretHint {
            ends_line: true,
            goal_x: Some(4.0),
        };
        let keep = |doc: &mut Document| {
            doc.keep_caret_hint(a, 5, hint);
            assert_eq!(doc.caret_hint(a), CaretHint::default(), "not there yet");
            assert!(doc.set_text_input_selection(a, 2, 5));
            assert_eq!(doc.caret_hint(a), hint);
            assert_eq!(doc.caret_hint(b), CaretHint::default());
        };
        keep(&mut doc);
        assert!(doc.set_text_input_selection(a, 5, 2));
        assert!(doc.set_text_input_selection(a, 5, 5));
        assert_eq!(doc.caret_hint(a), CaretHint::default(), "it was elsewhere");
        assert!(doc.set_text_input_selection(a, 0, 0));
        keep(&mut doc);
        assert!(doc.set_text_input_value(a, "Will ooo"));
        assert!(doc.set_text_input_selection(a, 5, 5));
        assert_eq!(doc.caret_hint(a), CaretHint::default(), "the text is new");
    }

    #[test]
    fn set_focus_to_tracks_focus_and_focus_within() {
        let mut doc = Document::from_html(
            "<html><body><div id='wrap'><input id='i'><button id='b'></button></div></body></html>",
        );
        let wrap = doc.get_element_by_id("wrap").expect("wrap");
        let i = doc.get_element_by_id("i").expect("input");
        let b = doc.get_element_by_id("b").expect("button");
        let m = |doc: &Document, node, sel| crate::stylo_bridge::matches_selector(doc, node, sel);
        assert_eq!(m(&doc, i, ":focus"), Ok(false));
        assert!(doc.set_focus_to(i));
        assert_eq!(doc.get_focussed_node_id(), Some(i));
        assert_eq!(m(&doc, i, ":focus"), Ok(true));
        assert_eq!(m(&doc, wrap, ":focus-within"), Ok(true));
        assert!(doc.set_focus_to(b));
        assert_eq!(m(&doc, i, ":focus"), Ok(false));
        assert_eq!(m(&doc, b, ":focus"), Ok(true));
        doc.clear_focus();
        assert_eq!(doc.get_focussed_node_id(), None);
        assert_eq!(m(&doc, b, ":focus"), Ok(false));
        assert_eq!(m(&doc, wrap, ":focus-within"), Ok(false));
    }

    #[test]
    fn set_stylesheet_disabled_removes_and_restores_cascade() {
        let mut doc = Document::from_html(
            "<!doctype html><html><head><style id='s'>div { color: rgb(255, 0, 0); }</style></head>\
             <body><div id='d'></div></body></html>",
        );
        let s = doc.get_element_by_id("s").expect("style");
        let d = doc.get_element_by_id("d").expect("div");
        doc.resolve_styles();
        assert_eq!(computed_color(&doc, d), red());
        assert_eq!(doc.stylesheet_disabled(s), Some(false));
        assert!(doc.set_stylesheet_disabled(s, true));
        assert_eq!(doc.stylesheet_disabled(s), Some(true));
        doc.resolve_styles();
        assert_ne!(computed_color(&doc, d), red());
        assert!(doc.set_stylesheet_disabled(s, false));
        doc.resolve_styles();
        assert_eq!(computed_color(&doc, d), red());
    }

    #[test]
    fn counter_style_rules_follow_sheet_media_and_disabled_state() {
        let mut doc = Document::from_html(
            "<!doctype html><html><head>\
             <style id='a'>@counter-style one { system: extends disc; }</style>\
             <style media='print'>@counter-style two { system: extends circle; }</style>\
             </head><body></body></html>",
        );
        doc.resolve_styles();
        let defines = |doc: &Document, name: &str| {
            let name = style::Atom::from(name);
            doc.counter_style_tree(&name, doc.root()).is_some()
        };
        assert!(defines(&doc, "one"));
        assert!(!defines(&doc, "two"));
        let a = doc.get_element_by_id("a").expect("style");
        assert!(doc.set_stylesheet_disabled(a, true));
        doc.resolve_styles();
        assert!(!doc.has_counter_style_rules());
        doc.set_media_type(true);
        doc.resolve_styles();
        assert!(defines(&doc, "two"));
    }

    #[test]
    fn deep_clone_copies_attrs_style_and_children_but_not_shadow_or_target() {
        let mut doc = Document::from_html(
            "<!doctype html><html><body>\
             <div id='host' style='color: rgb(0, 128, 0);' data-x='1'><span>hi</span></div>\
             </body></html>",
        );
        let host = doc.get_element_by_id("host").expect("host");
        let shadow = doc
            .attach_shadow(host, ShadowRootMode::Open)
            .expect("shadow");
        doc.set_url(Url::parse("https://example.test/#host").expect("url"));
        assert_eq!(
            crate::stylo_bridge::matches_selector(&doc, host, ":target"),
            Ok(true)
        );
        doc.resolve_styles();
        let clone = doc.deep_clone_node(host);
        assert_ne!(clone, host);
        assert!(doc.is_in_document(host));
        assert!(!doc.is_in_document(clone));
        assert_eq!(doc.attr(clone, &LocalName::from("data-x")), Some("1"));
        assert_eq!(
            doc.attr(clone, &LocalName::from("style")),
            Some("color: rgb(0, 128, 0);")
        );
        assert!(doc.element(clone).expect("clone").inline_style().is_some());
        assert!(doc.attached_shadow_root_id(clone).is_none());
        assert_eq!(doc.attached_shadow_root_id(host), Some(shadow));
        assert_eq!(doc.child_count(clone), 1);
        let span = doc.child_at(clone, 0).expect("span clone");
        let text = doc.child_at(span, 0).expect("text clone");
        assert_eq!(doc.text(text), Some("hi"));
        assert!(!doc
            .element(clone)
            .expect("clone")
            .state()
            .contains(ElementState::URLTARGET));
        assert_eq!(
            crate::stylo_bridge::matches_selector(&doc, clone, ":target"),
            Ok(false)
        );
    }

    #[test]
    fn remove_and_drop_node_with_reports_every_freed_node() {
        let mut doc = Document::from_html(
            "<html><body><div id='r'><p><span>x</span></p></div><div id='keep'></div></body></html>",
        );
        let r = doc.get_element_by_id("r").expect("r");
        let keep = doc.get_element_by_id("keep").expect("keep");
        let before = doc.node_count();
        let mut dropped = Vec::new();
        assert!(doc.remove_and_drop_node_with(r, &mut |id| dropped.push(id)));
        assert!(!dropped.is_empty());
        assert!(dropped.contains(&r));
        assert_eq!(dropped.len(), before - doc.node_count());
        for id in &dropped {
            assert!(doc.links(*id).is_none());
        }
        assert!(doc.get_element_by_id("r").is_none());
        assert!(doc.links(keep).is_some());
    }

    #[test]
    fn get_element_by_id_returns_first_connected_in_tree_order() {
        let mut doc = Document::from_html(
            "<!doctype html><html><body><p id='dup'>first</p><div id='dup'>second</div></body></html>",
        );
        let first = doc.get_element_by_id("dup").expect("first");
        assert!(doc.is_html_tag(first, &local_name!("p")));
        let all = doc.query_selector_all(doc.root(), "#dup").expect("query");
        assert_eq!(all.len(), 2);
        let second = all[1];
        let detached = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
        doc.set_attr(
            detached,
            LocalName::from("id"),
            NamespaceId::None,
            None,
            "dup",
        );
        assert_eq!(doc.get_element_by_id("dup"), Some(first));
        doc.remove_node(first);
        assert_eq!(doc.get_element_by_id("dup"), Some(second));
    }

    #[test]
    fn many_duplicate_ids_use_the_first_in_tree_order() {
        let mut doc = Document::from_html("<!doctype html><body><div id=host></div></body>");
        doc.set_url(Url::parse("https://example.test/page#dup").expect("url"));
        let host = doc.get_element_by_id("host").expect("host");
        let mut nodes = Vec::new();
        for _ in 0..40 {
            let node = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
            assert!(doc.set_attr(node, local_name!("id"), NamespaceId::None, None, "dup"));
            nodes.push(node);
        }
        for &node in nodes.iter().rev() {
            assert!(doc.append_child(host, node));
        }
        assert_eq!(doc.get_element_by_id("dup"), Some(nodes[39]));
        doc.resolve_styles();
        assert_eq!(
            crate::stylo_bridge::matches_selector(&doc, nodes[39], ":target"),
            Ok(true)
        );
        assert!(!doc
            .element(nodes[0])
            .expect("last")
            .state()
            .contains(ElementState::URLTARGET));
    }

    #[test]
    fn set_media_type_and_color_scheme_rebuild_device() {
        let mut doc = Document::from_html(
            "<!doctype html><html><head><style>\
             @media print { #x { color: rgb(255, 0, 0); } }\
             @media screen { #x { color: rgb(0, 0, 255); } }\
             @media (prefers-color-scheme: dark) { #x { color: rgb(0, 128, 0); } }\
             </style></head><body><div id='x'></div></body></html>",
        );
        let x = doc.get_element_by_id("x").expect("x");
        let blue = style::color::AbsoluteColor::srgb_legacy(0, 0, 255, 1.0);
        let green = style::color::AbsoluteColor::srgb_legacy(0, 128, 0, 1.0);
        doc.resolve_styles();
        assert_eq!(computed_color(&doc, x), blue);
        assert!(!doc.is_print_media());
        doc.set_media_type(true);
        assert!(doc.is_print_media());
        doc.resolve_styles();
        assert_eq!(computed_color(&doc, x), red());
        doc.set_media_type(false);
        doc.resolve_styles();
        assert_eq!(computed_color(&doc, x), blue);
        doc.set_color_scheme(true);
        assert!(doc.is_dark_color_scheme());
        doc.resolve_styles();
        assert_eq!(computed_color(&doc, x), green);
    }

    #[test]
    fn equal_attr_write_returns_unchanged_and_skips_dirty() {
        let mut doc = Document::from_html(
            "<!doctype html><style>.a { color: red; }</style>\
             <div id=\"x\" class=\"a\" title=\"t\"></div>",
        );
        doc.resolve_styles();
        doc.clear_all_layout_dirty();
        let div = doc.get_element_by_id("x").expect("div");
        for (name, value) in [
            (local_name!("id"), "x"),
            (local_name!("class"), "a"),
            (local_name!("title"), "t"),
        ] {
            assert_eq!(
                doc.set_attr_outcome(div, name, NamespaceId::None, None, None, value),
                SetAttrOutcome::Unchanged
            );
            assert_eq!(
                doc.links(div).expect("links").flags.get() & NODE_STYLE_DIRTY,
                0
            );
            assert!(!doc.is_layout_dirty(div));
        }
        assert_eq!(
            doc.set_attr_outcome(
                div,
                local_name!("class"),
                NamespaceId::None,
                None,
                None,
                "b"
            ),
            SetAttrOutcome::Changed
        );
        assert_ne!(
            doc.links(div).expect("links").flags.get() & NODE_STYLE_DIRTY,
            0
        );

        let blue = style::color::AbsoluteColor::srgb_legacy(0, 0, 255, 1.0);
        for _ in 0..2 {
            assert_eq!(
                doc.set_attr_outcome(
                    div,
                    local_name!("style"),
                    NamespaceId::None,
                    None,
                    None,
                    "color: blue"
                ),
                SetAttrOutcome::Changed
            );
            doc.resolve_styles();
            assert_eq!(computed_color(&doc, div), blue);
        }

        let custom = Namespace::from("urn:test:a");
        let local = LocalName::from("custom");
        assert_eq!(
            doc.set_attr_outcome(
                div,
                local.clone(),
                NamespaceId::Custom,
                Some(Prefix::from("a")),
                Some(&custom),
                "v"
            ),
            SetAttrOutcome::Changed
        );
        assert_eq!(
            doc.set_attr_outcome(
                div,
                local.clone(),
                NamespaceId::Custom,
                Some(Prefix::from("a")),
                Some(&custom),
                "v"
            ),
            SetAttrOutcome::Unchanged
        );
        assert_eq!(
            doc.set_attr_outcome(
                div,
                local.clone(),
                NamespaceId::Custom,
                Some(Prefix::from("b")),
                Some(&custom),
                "v"
            ),
            SetAttrOutcome::Changed
        );
        let index = doc
            .element(div)
            .expect("element")
            .attrs(&doc.attr_pool)
            .iter()
            .position(|attr| doc.attr_pool.names.name(attr.name) == &local)
            .expect("custom attr");
        assert_eq!(doc.attr_prefix(div, index), Some(&Prefix::from("b")));
    }

    #[test]
    fn id_change_updates_fragment_index_without_losing_duplicates() {
        let mut doc = Document::from_html("<div id=\"dup\"></div><span id=\"dup\"></span>");
        let div = doc
            .query_selector(doc.root(), "div")
            .expect("selector")
            .expect("div");
        let span = doc
            .query_selector(doc.root(), "span")
            .expect("selector")
            .expect("span");
        assert_eq!(
            doc.set_attr_outcome(
                div,
                local_name!("id"),
                NamespaceId::None,
                None,
                None,
                "moved"
            ),
            SetAttrOutcome::Changed
        );
        assert_eq!(doc.get_element_by_id("moved"), Some(div));
        assert_eq!(doc.get_element_by_id("dup"), Some(span));

        let long_a = "a".repeat(80);
        let long_b = "b".repeat(80);
        assert_eq!(
            doc.set_attr_outcome(
                div,
                local_name!("id"),
                NamespaceId::None,
                None,
                None,
                &long_a
            ),
            SetAttrOutcome::Changed
        );
        assert_eq!(doc.get_element_by_id(&long_a), Some(div));
        assert_eq!(
            doc.set_attr_outcome(
                div,
                local_name!("id"),
                NamespaceId::None,
                None,
                None,
                &long_b
            ),
            SetAttrOutcome::Changed
        );
        assert_eq!(doc.get_element_by_id(&long_b), Some(div));
        assert_eq!(doc.get_element_by_id("dup"), Some(span));
    }

    #[test]
    fn styled_element_detached_changed_and_reinserted_restyles() {
        let mut doc = Document::from_html(
            "<!doctype html><style>.hot { color: rgb(1, 2, 3); } \
             .warm { color: rgb(4, 5, 6); }</style>\
             <body><div id=\"p\"><span id=\"c\">x</span></div></body>",
        );
        doc.resolve_styles();
        doc.clear_all_layout_dirty();
        let p = doc.get_element_by_id("p").expect("p");
        let c = doc.get_element_by_id("c").expect("c");
        let body = doc
            .query_selector(doc.root(), "body")
            .expect("selector")
            .expect("body");
        doc.detach_node(p);
        assert_eq!(
            doc.set_attr_outcome(
                c,
                local_name!("class"),
                NamespaceId::None,
                None,
                None,
                "hot"
            ),
            SetAttrOutcome::Changed
        );
        assert_eq!(
            doc.set_attr_outcome(
                p,
                local_name!("class"),
                NamespaceId::None,
                None,
                None,
                "warm"
            ),
            SetAttrOutcome::Changed
        );
        assert_eq!(
            doc.set_attr_outcome(
                p,
                local_name!("align"),
                NamespaceId::None,
                None,
                None,
                "center"
            ),
            SetAttrOutcome::Changed
        );
        assert!(doc.append_child(body, p));
        assert!(doc.is_layout_dirty(p));
        assert!(doc.has_dirty_layout_descendants(doc.root()));
        doc.resolve_styles();
        assert_eq!(
            computed_color(&doc, c),
            style::color::AbsoluteColor::srgb_legacy(1, 2, 3, 1.0)
        );
        assert_eq!(
            computed_color(&doc, p),
            style::color::AbsoluteColor::srgb_legacy(4, 5, 6, 1.0)
        );
    }

    #[test]
    fn attr_change_between_style_pass_and_layout_pass_keeps_marks() {
        let run = |clear_layout: bool| {
            let mut doc = Document::from_html(
                "<!doctype html><style>.a { color: rgb(10, 20, 30); }</style>\
                 <div id=\"d\" title=\"t1\">x</div>",
            );
            doc.resolve_styles();
            let d = doc.get_element_by_id("d").expect("d");
            assert_eq!(
                doc.links(d).expect("links").flags.get() & NODE_STYLE_DIRTY,
                0
            );
            if clear_layout {
                doc.clear_all_layout_dirty();
                doc.resolve_styles();
            }
            assert_eq!(
                doc.set_attr_outcome(d, local_name!("class"), NamespaceId::None, None, None, "a"),
                SetAttrOutcome::Changed
            );
            assert_eq!(
                doc.set_attr_outcome(d, local_name!("title"), NamespaceId::None, None, None, "t2"),
                SetAttrOutcome::Changed
            );
            assert_ne!(
                doc.links(d).expect("links").flags.get() & NODE_STYLE_DIRTY,
                0
            );
            assert!(doc.is_layout_dirty(d));
            assert!(doc.has_dirty_layout_descendants(doc.root()));
            doc.resolve_styles();
            assert_eq!(
                computed_color(&doc, d),
                style::color::AbsoluteColor::srgb_legacy(10, 20, 30, 1.0)
            );
        };
        run(false);
        run(true);

        let mut doc = Document::from_html(
            "<!doctype html><html><body>\
             <div id=\"connected\" title=\"old\">x</div>\
             <div id=\"host\"><span id=\"slotted\" title=\"old\">s</span></div>\
             </body></html>",
        );
        let connected = doc.get_element_by_id("connected").expect("connected");
        let host = doc.get_element_by_id("host").expect("host");
        let slotted = doc.get_element_by_id("slotted").expect("slotted");
        let shadow = doc
            .attach_shadow(host, ShadowRootMode::Open)
            .expect("shadow");
        let in_shadow = doc.create_element(LocalName::from("span"), NamespaceId::Html, None);
        doc.set_attr(
            in_shadow,
            LocalName::from("id"),
            NamespaceId::None,
            None,
            "in-shadow",
        );
        doc.set_attr(
            in_shadow,
            LocalName::from("title"),
            NamespaceId::None,
            None,
            "old",
        );
        let slot = doc.create_element(LocalName::from("slot"), NamespaceId::Html, None);
        doc.append_child(shadow, slot);
        doc.append_child(shadow, in_shadow);
        doc.add_author_stylesheet(
            "#connected[title=\"new\"] { color: rgb(1, 2, 3); } \
             #slotted[title=\"new\"] { color: rgb(4, 5, 6); }",
        );
        doc.add_shadow_stylesheet(shadow, "#in-shadow[title=\"new\"] { color: rgb(7, 8, 9); }");
        doc.resolve_styles();
        assert_eq!(doc.assigned_slot.get(&slotted), Some(&slot));
        doc.clear_all_layout_dirty();
        doc.request_full_restyle();
        for node in [connected, in_shadow, slotted] {
            assert_eq!(
                doc.set_attr_outcome(
                    node,
                    local_name!("title"),
                    NamespaceId::None,
                    None,
                    None,
                    "new"
                ),
                SetAttrOutcome::Changed
            );
            assert!(doc.is_layout_dirty(node));
            assert!(doc.has_dirty_layout_descendants(doc.root()));
        }
        doc.resolve_styles();
        assert_eq!(
            computed_color(&doc, connected),
            style::color::AbsoluteColor::srgb_legacy(1, 2, 3, 1.0)
        );
        assert_eq!(
            computed_color(&doc, in_shadow),
            style::color::AbsoluteColor::srgb_legacy(7, 8, 9, 1.0)
        );
        assert_eq!(
            computed_color(&doc, slotted),
            style::color::AbsoluteColor::srgb_legacy(4, 5, 6, 1.0)
        );
    }

    fn preorder_nodes(doc: &Document, root: NodeId) -> Vec<NodeId> {
        let mut out = Vec::new();
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            out.push(id);
            let children = doc.children(id);
            for child in children.into_iter().rev() {
                stack.push(child);
            }
        }
        out
    }

    fn deep_clone_slow(doc: &mut Document, node: NodeId) -> NodeId {
        let kind = doc.links(node).expect("node").kind;
        let clone = match kind {
            NodeKind::Text => {
                let text = doc.text(node).unwrap_or("").to_owned();
                doc.create_text(&text)
            }
            NodeKind::Comment => {
                let text = doc.text(node).unwrap_or("").to_owned();
                doc.create_comment(&text)
            }
            NodeKind::Element => doc
                .clone_element_slow(node, crate::CloneOptions::DOM)
                .expect("element clone"),
            NodeKind::DocumentType => {
                let info = doc.doctype_info(node).expect("doctype").clone();
                doc.create_document_type(&info.name, &info.public_id, &info.system_id)
            }
            NodeKind::ProcessingInstruction => {
                let info = doc.pi_info(node).expect("pi").clone();
                doc.create_processing_instruction(&info.target, &info.data)
            }
            NodeKind::Document => doc.create_node(NodeKind::Document),
            NodeKind::ShadowRoot => return node,
        };
        let template_contents = doc.element(node).and_then(|el| {
            (el.ns().is_html() && &**doc.tag_name(el) == "template")
                .then(|| el.template_contents())
                .flatten()
        });
        if let Some(src_contents) = template_contents {
            let dst_contents = doc.create_node(NodeKind::Document);
            doc.set_template_contents(clone, Some(dst_contents));
            for child in doc.children(src_contents) {
                let child_clone = deep_clone_slow(doc, child);
                doc.append_fresh_child(dst_contents, child_clone);
            }
        }
        for child in doc.children(node) {
            let child_clone = deep_clone_slow(doc, child);
            doc.append_fresh_child(clone, child_clone);
        }
        clone
    }

    fn remove_style_property(doc: &mut Document, node: NodeId, name: &str) -> bool {
        let id =
            style::properties::PropertyId::parse_enabled_for_all_content(name).expect("property");
        doc.change_inline_style(node, |block, _| {
            let first = block.first_declaration_to_remove(&id)?;
            let mut changed = block.clone();
            changed.remove_property(&id, first);
            Some(changed)
        })
    }

    fn assert_same_computed_style(doc: &Document, a: NodeId, b: NodeId) {
        match (doc.computed_style(a), doc.computed_style(b)) {
            (Some(a), Some(b)) => {
                assert_eq!(a.get_color(), b.get_color());
                assert_eq!(a.get_background(), b.get_background());
                assert_eq!(a.get_box(), b.get_box());
                assert_eq!(a.get_position(), b.get_position());
                assert_eq!(a.get_margin(), b.get_margin());
                assert_eq!(a.get_padding(), b.get_padding());
                assert_eq!(a.get_inherited_text(), b.get_inherited_text());
            }
            (None, None) => {}
            _ => panic!("one node has computed style and the other does not"),
        }
    }

    #[test]
    fn fast_clone_matches_slow_set_attr_clone_parity() {
        let html = r##"<!doctype html>
<html><head><style>
.col-md-1 { width: 11px; }
.glyphicon.glyphicon-remove { width: 12px; }
#row-id { width: 13px; }
[aria-hidden="true"] { width: 14px; }
a:link { color: rgb(2, 3, 4); }
[width="12"] { width: 15px; }
</style></head><body>
<div id="row-id" class="row" style="color: rgb(10, 20, 30)" data-long="012345678901234567890123456789012345">
  <div class="col-md-1">1</div>
  <div class="col-md-4"><a class="lbl" href="#x" name="anc">Label</a></div>
  <div class="col-md-1"><a class="glyphicon glyphicon-remove" aria-hidden="true"></a></div>
  <div class="col-md-6" width="12"><span>more text here</span></div>
  <svg class="icon"><use xlink:href="#icon"></use></svg>
  <!--a long comment-->
</div>
</body></html>"##;
        let mut doc = Document::from_html(html);
        let row = doc.get_element_by_id("row-id").expect("row");
        let body = doc
            .query_selector(doc.root(), "body")
            .expect("query")
            .expect("body");
        let svg_use = doc
            .query_selector(doc.root(), "use")
            .expect("query")
            .expect("use");
        let custom_ns = Namespace::from("urn:custom");
        assert!(doc.set_attr_with_custom_ns(
            svg_use,
            LocalName::from("mark"),
            NamespaceId::Custom,
            Some(Prefix::from("c")),
            Some(&custom_ns),
            "custom-value",
        ));
        let deferred_el = doc
            .query_selector(row, ".col-md-1")
            .expect("query")
            .expect("col-md-1");
        assert!(doc.set_attr(
            deferred_el,
            local_name!("style"),
            NamespaceId::None,
            None,
            "color: rgb(5, 6, 7); margin-top: 1px;",
        ));
        doc.resolve_styles();
        assert!(doc.change_inline_style(deferred_el, |block, _| Some(block.clone())));
        let unparsed_el = doc
            .query_selector(row, "[width=\"12\"]")
            .expect("query")
            .expect("width");
        assert!(doc.set_attr(
            unparsed_el,
            local_name!("style"),
            NamespaceId::None,
            None,
            "margin-top: 4px",
        ));
        let huge_text = doc.create_text(&"z".repeat(TEXT_CHUNK_BYTES * 4 + 16));
        assert!(doc.append_child(row, huge_text));
        doc.set_url(Url::parse("https://example.test/page#row-id").expect("url"));
        // No rule reads `:hover`, so this reports that no restyle is needed.
        assert!(!doc.set_hover_node(deferred_el));
        assert!(doc
            .element(row)
            .expect("row")
            .state()
            .contains(ElementState::URLTARGET));
        assert!(doc
            .element(deferred_el)
            .expect("deferred")
            .state()
            .contains(ElementState::HOVER));

        let baseline_live = doc.live_node_count();
        let baseline_attrs = doc.attr_pool.attrs.len();
        let baseline_classes = doc.attr_pool.classes.len();
        let baseline_deferred = doc.strings.deferred_count();
        let baseline_text = doc.text_buf.total_bytes();

        let classes_before = doc.attr_pool.classes.len();
        let text_before = doc.text_buf.total_bytes();
        let fast = doc.deep_clone_node(row);
        assert_eq!(
            doc.attr_pool.classes.len(),
            classes_before,
            "fast clone adds no class tokens"
        );
        assert_eq!(
            doc.text_buf.total_bytes(),
            text_before,
            "fast clone copies no text bytes"
        );
        let slow = deep_clone_slow(&mut doc, row);

        let fast_wrap = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
        let slow_wrap = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
        assert!(doc.append_child(body, fast_wrap));
        assert!(doc.append_child(body, slow_wrap));
        assert!(doc.append_child(fast_wrap, fast));
        assert!(doc.append_child(slow_wrap, slow));

        assert_eq!(doc.outer_html(fast), doc.outer_html(slow));

        let selectors = [
            ".col-md-1",
            ".glyphicon.glyphicon-remove",
            "#row-id",
            "[aria-hidden=\"true\"]",
            "a[href=\"#x\"]",
        ];
        let fast_order = preorder_nodes(&doc, fast_wrap);
        let slow_order = preorder_nodes(&doc, slow_wrap);
        assert_eq!(fast_order.len(), slow_order.len());
        let fast_pos = |nodes: &[NodeId], id: NodeId| {
            nodes
                .iter()
                .position(|&node| node == id)
                .expect("in preorder")
        };
        for selector in selectors {
            let fast_all = doc.query_selector_all(fast_wrap, selector).expect("query");
            let slow_all = doc.query_selector_all(slow_wrap, selector).expect("query");
            let fast_positions: Vec<usize> = fast_all
                .iter()
                .map(|&id| fast_pos(&fast_order, id))
                .collect();
            let slow_positions: Vec<usize> = slow_all
                .iter()
                .map(|&id| fast_pos(&slow_order, id))
                .collect();
            assert_eq!(
                fast_positions, slow_positions,
                "selector {selector} matches identically"
            );
            let fast_one = doc
                .query_selector(fast_wrap, selector)
                .expect("query")
                .map(|id| fast_pos(&fast_order, id));
            let slow_one = doc
                .query_selector(slow_wrap, selector)
                .expect("query")
                .map(|id| fast_pos(&slow_order, id));
            assert_eq!(
                fast_one, slow_one,
                "first match for {selector} matches identically"
            );
        }

        doc.resolve_styles();
        let fast_nodes = preorder_nodes(&doc, fast);
        let slow_nodes = preorder_nodes(&doc, slow);
        assert_eq!(fast_nodes.len(), slow_nodes.len());
        for (&a, &b) in fast_nodes.iter().zip(slow_nodes.iter()) {
            assert_same_computed_style(&doc, a, b);
        }
        for &node in fast_nodes.iter().chain(slow_nodes.iter()) {
            let state = doc
                .element(node)
                .map_or(ElementState::empty(), |el| el.state());
            assert!(!state.intersects(
                ElementState::HOVER
                    | ElementState::ACTIVE
                    | ElementState::FOCUS
                    | ElementState::URLTARGET
                    | ElementState::VISITED
            ));
        }

        let src_class = doc
            .query_selector(row, ".col-md-1")
            .expect("query")
            .expect("src class");
        let fast_class = doc
            .query_selector(fast, ".col-md-1")
            .expect("query")
            .expect("fast class");
        assert_eq!(
            doc.attr(fast_class, &local_name!("class")),
            Some("col-md-1")
        );
        assert!(doc.set_attr(
            src_class,
            local_name!("class"),
            NamespaceId::None,
            None,
            "src-changed",
        ));
        assert_eq!(
            doc.attr(fast_class, &local_name!("class")),
            Some("col-md-1")
        );
        assert!(doc.set_attr(
            fast_class,
            local_name!("class"),
            NamespaceId::None,
            None,
            "fast-changed",
        ));
        assert_eq!(
            doc.attr(src_class, &local_name!("class")),
            Some("src-changed")
        );

        let src_style_before = doc
            .attr(src_class, &local_name!("style"))
            .expect("src style")
            .to_owned();
        let fast_style_before = doc
            .attr(fast_class, &local_name!("style"))
            .expect("fast style")
            .to_owned();
        assert_eq!(src_style_before, fast_style_before);
        assert!(remove_style_property(&mut doc, src_class, "margin-top"));
        let src_style_after = doc
            .attr(src_class, &local_name!("style"))
            .expect("src style")
            .to_owned();
        assert_ne!(src_style_after, src_style_before);
        assert_eq!(
            doc.attr(fast_class, &local_name!("style")),
            Some(fast_style_before.as_str())
        );
        assert!(remove_style_property(&mut doc, fast_class, "color"));
        let fast_style_after = doc
            .attr(fast_class, &local_name!("style"))
            .expect("fast style")
            .to_owned();
        assert_ne!(fast_style_after, fast_style_before);
        assert_eq!(
            doc.attr(src_class, &local_name!("style")),
            Some(src_style_after.as_str())
        );

        let src_span = doc
            .query_selector(row, "span")
            .expect("query")
            .expect("src span");
        let fast_span = doc
            .query_selector(fast, "span")
            .expect("query")
            .expect("fast span");
        let src_text = doc.child_at(src_span, 0).expect("src text");
        let fast_text = doc.child_at(fast_span, 0).expect("fast text");
        assert_eq!(doc.text(src_text), Some("more text here"));
        assert!(doc.set_text(src_text, "short"));
        assert_eq!(doc.text(fast_text), Some("more text here"));
        assert!(doc.set_text(fast_text, "tiny"));
        assert_eq!(doc.text(src_text), Some("short"));

        let src_anchor = doc
            .query_selector(row, ".glyphicon.glyphicon-remove")
            .expect("query")
            .expect("src anchor");
        let fast_anchor = doc
            .query_selector(fast, ".glyphicon.glyphicon-remove")
            .expect("query")
            .expect("fast anchor");
        assert!(doc.remove_attr(src_anchor, &local_name!("aria-hidden"), NamespaceId::None,));
        assert_eq!(
            doc.attr(fast_anchor, &local_name!("aria-hidden")),
            Some("true")
        );
        let src_width = doc
            .query_selector(row, "[width=\"12\"]")
            .expect("query")
            .expect("src width");
        let fast_width = doc
            .query_selector(fast, "[width=\"12\"]")
            .expect("query")
            .expect("fast width");
        assert!(doc.remove_attr(fast_width, &local_name!("width"), NamespaceId::None,));
        assert_eq!(doc.attr(src_width, &local_name!("width")), Some("12"));

        doc.remove_node(fast);
        doc.remove_node(slow);
        doc.remove_node(fast_wrap);
        doc.remove_node(slow_wrap);
        doc.release_scratch();
        assert!(doc.live_node_count() <= baseline_live);
        assert!(doc.attr_pool.attrs.len() <= baseline_attrs);
        assert!(doc.attr_pool.classes.len() <= baseline_classes);
        assert!(doc.strings.deferred_count() <= baseline_deferred);
        assert!(doc.text_buf.total_bytes() <= baseline_text);
    }

    #[test]
    fn append_text_in_place_on_shared_span_keeps_both_nodes_independent() {
        fn run_case(original: &str) {
            for source_first in [true, false] {
                let mut doc = Document::new();
                let src = doc.create_text(original);
                let dst = doc.deep_clone_node(src);
                assert_eq!(doc.text(dst), Some(original));
                let src_expected = format!("{original}-src");
                let dst_expected = format!("{original}-dst");
                if source_first {
                    assert!(doc.append_text_in_place(src, "-src"));
                    assert_eq!(doc.text(dst), Some(original));
                    assert!(doc.append_text_in_place(dst, "-dst"));
                } else {
                    assert!(doc.append_text_in_place(dst, "-dst"));
                    assert_eq!(doc.text(src), Some(original));
                    assert!(doc.append_text_in_place(src, "-src"));
                }
                assert_eq!(doc.text(src), Some(src_expected.as_str()));
                assert_eq!(doc.text(dst), Some(dst_expected.as_str()));
            }
        }
        run_case("hello world!");
        run_case(&"x".repeat(TEXT_CHUNK_BYTES + 16));
    }

    #[test]
    fn shared_class_and_text_accounting_compacts_after_drops_and_preserves_sharing() {
        let mut doc = Document::new();
        let div = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
        assert!(doc.set_attr(
            div,
            local_name!("class"),
            NamespaceId::None,
            None,
            "a b c d e f",
        ));
        let text = doc.create_text("shared text");
        assert!(doc.append_child(div, text));
        let classes_before = doc.attr_pool.classes.len();
        let text_before = doc.text_buf.total_bytes();
        assert_eq!(classes_before, 6);
        assert_eq!(text_before, "shared text".len());

        let clones: Vec<NodeId> = (0..200).map(|_| doc.deep_clone_node(div)).collect();
        assert_eq!(doc.attr_pool.classes.len(), classes_before);
        assert_eq!(doc.text_buf.total_bytes(), text_before);

        for &clone in &clones[..180] {
            doc.remove_node(clone);
        }
        assert!(doc.dead_attrs_exceed_live());
        doc.compact_attr_and_string_pools();
        doc.compact_text_buffer();

        assert_eq!(doc.attr_pool.classes.len(), 6);
        assert_eq!(doc.text_buf.total_bytes(), "shared text".len());
        let expected = [
            style::values::AtomIdent::from("a"),
            style::values::AtomIdent::from("b"),
            style::values::AtomIdent::from("c"),
            style::values::AtomIdent::from("d"),
            style::values::AtomIdent::from("e"),
            style::values::AtomIdent::from("f"),
        ];
        for &clone in &clones[180..] {
            let el = doc.element(clone).expect("clone element");
            assert_eq!(el.classes(&doc.attr_pool), &expected);
            let text_node = doc.child_at(clone, 0).expect("text child");
            assert_eq!(doc.text(text_node), Some("shared text"));
        }
    }

    #[test]
    fn clone_falls_back_for_iframe_form_fieldset_and_contenteditable() {
        let mut doc = Document::new();
        let iframe = doc.create_element(LocalName::from("iframe"), NamespaceId::Html, None);
        let before = doc.rare_doc.as_ref().map_or(0, |rare| rare.iframe_elements);
        let iframe_clone = doc.deep_clone_node(iframe);
        let after = doc.rare_doc.as_ref().map_or(0, |rare| rare.iframe_elements);
        assert_eq!(after, before + 1);
        assert!(doc.has_iframe_elements());
        assert_ne!(iframe_clone, iframe);
        let upper = doc.create_element(LocalName::from("IFRAME"), NamespaceId::Xml, None);
        let before = doc.rare_doc.as_ref().map_or(0, |rare| rare.iframe_elements);
        let upper_clone = doc.deep_clone_node(upper);
        let after = doc.rare_doc.as_ref().map_or(0, |rare| rare.iframe_elements);
        assert_eq!(after, before + 1);
        assert_ne!(upper_clone, upper);

        let form = doc.create_element(LocalName::from("form"), NamespaceId::Html, None);
        assert!(!doc.can_fast_clone_element(doc.element(form).expect("form")));
        let form_clone = doc.deep_clone_node(form);
        assert_ne!(form_clone, form);

        let mut field_doc = Document::from_html(
            "<html><body><fieldset id='fs' disabled><input></fieldset></body></html>",
        );
        let fieldset = field_doc.get_element_by_id("fs").expect("fieldset");
        assert!(!field_doc.can_fast_clone_element(field_doc.element(fieldset).expect("fieldset")));
        assert_eq!(
            field_doc
                .rare_doc
                .as_ref()
                .map_or(0, |rare| rare.disabled_container_attr_count),
            1
        );
        let fieldset_clone = field_doc.deep_clone_node(fieldset);
        assert_eq!(
            field_doc
                .rare_doc
                .as_ref()
                .map_or(0, |rare| rare.disabled_container_attr_count),
            2
        );
        assert_eq!(field_doc.child_count(fieldset_clone), 1);
        field_doc.remove_node(fieldset_clone);
        assert_eq!(
            field_doc
                .rare_doc
                .as_ref()
                .map_or(0, |rare| rare.disabled_container_attr_count),
            1
        );
        field_doc.remove_node(fieldset);
        assert_eq!(
            field_doc
                .rare_doc
                .as_ref()
                .map_or(0, |rare| rare.disabled_container_attr_count),
            0
        );

        let mut ce_doc = Document::from_html(
            "<html><body><div id='ce' contenteditable='true'><span id='leaf'>a</span></div>\
             <div id='cef' contenteditable='false'></div></body></html>",
        );
        let ce = ce_doc.get_element_by_id("ce").expect("ce");
        let leaf = ce_doc.get_element_by_id("leaf").expect("leaf");
        let cef = ce_doc.get_element_by_id("cef").expect("cef");
        assert_eq!(
            ce_doc
                .rare_doc
                .as_ref()
                .map_or(0, |rare| rare.contenteditable_attr_count),
            2
        );
        assert!(!ce_doc.can_fast_clone_element(ce_doc.element(ce).expect("ce")));
        assert!(!ce_doc.can_fast_clone_element(ce_doc.element(leaf).expect("leaf")));
        assert!(!ce_doc.can_fast_clone_element(ce_doc.element(cef).expect("cef")));
        assert!(ce_doc.element(leaf).expect("leaf").flags & EL_CONTENTEDITABLE != 0);

        let leaf_clone = ce_doc.deep_clone_node(leaf);
        assert_eq!(
            ce_doc.element(leaf_clone).expect("leaf clone").flags & EL_CONTENTEDITABLE,
            0
        );
        assert_eq!(
            ce_doc
                .rare_doc
                .as_ref()
                .map_or(0, |rare| rare.contenteditable_attr_count),
            2
        );
        let ce_clone = ce_doc.deep_clone_node(ce);
        assert_eq!(
            ce_doc
                .rare_doc
                .as_ref()
                .map_or(0, |rare| rare.contenteditable_attr_count),
            3
        );
        assert_eq!(ce_doc.child_count(ce_clone), 1);
        let cef_clone = ce_doc.deep_clone_node(cef);
        assert_eq!(
            ce_doc
                .rare_doc
                .as_ref()
                .map_or(0, |rare| rare.contenteditable_attr_count),
            4
        );
        assert_eq!(
            ce_doc.element(cef_clone).expect("cef clone").flags & EL_CONTENTEDITABLE,
            0
        );
        ce_doc.remove_node(leaf_clone);
        ce_doc.remove_node(ce_clone);
        ce_doc.remove_node(cef_clone);
        assert_eq!(
            ce_doc
                .rare_doc
                .as_ref()
                .map_or(0, |rare| rare.contenteditable_attr_count),
            2
        );
        ce_doc.remove_node(ce);
        ce_doc.remove_node(cef);
        assert_eq!(
            ce_doc
                .rare_doc
                .as_ref()
                .map_or(0, |rare| rare.contenteditable_attr_count),
            0
        );
    }

    #[test]
    fn equal_attribute_write_leaves_no_damage() {
        let mut doc = Document::from_html("<!doctype html><div id=d data-k=1></div>");
        let div = doc.get_element_by_id("d").expect("div");
        doc.resolve_styles();
        doc.take_damage();
        assert_eq!(
            doc.set_attr_outcome(
                div,
                LocalName::from("data-k"),
                NamespaceId::None,
                None,
                None,
                "1",
            ),
            SetAttrOutcome::Unchanged
        );
        assert!(doc.damage().is_empty());
        assert_eq!(doc.links(div).expect("links").flags() & NODE_STYLE_DIRTY, 0);
        assert!(doc.set_attr(
            div,
            local_name!("style"),
            NamespaceId::None,
            None,
            "color: red"
        ));
        doc.take_damage();
        assert_eq!(
            doc.set_attr_outcome(
                div,
                local_name!("style"),
                NamespaceId::None,
                None,
                None,
                "color: red",
            ),
            SetAttrOutcome::Changed
        );
        assert!(doc.damage().contains(Damage::STYLE));
    }

    #[test]
    fn changed_attribute_restyles_through_a_late_selector() {
        let mut doc = Document::from_html("<!doctype html><div id=d></div>");
        let div = doc.get_element_by_id("d").expect("div");
        doc.resolve_styles();
        assert!(doc.set_attr(div, LocalName::from("data-k"), NamespaceId::None, None, "1"));
        doc.resolve_styles();
        let default = computed_color(&doc, div);
        doc.add_author_stylesheet("[data-k=\"1\"] { color: rgb(1, 2, 3) }");
        doc.resolve_styles();
        let matched = style::color::AbsoluteColor::srgb_legacy(1, 2, 3, 1.0);
        assert_ne!(default, matched);
        assert_eq!(computed_color(&doc, div), matched);
        assert!(doc.set_attr(div, LocalName::from("data-k"), NamespaceId::None, None, "2"));
        doc.resolve_styles();
        assert_eq!(computed_color(&doc, div), default);
        assert!(doc.set_attr(div, LocalName::from("data-k"), NamespaceId::None, None, "1"));
        doc.resolve_styles();
        assert_eq!(computed_color(&doc, div), matched);
    }

    #[test]
    fn changed_id_leaves_the_old_id_unindexed() {
        let mut doc = Document::from_html("<!doctype html><div id=old></div>");
        let div = doc.get_element_by_id("old").expect("div");
        assert!(doc.set_attr(div, local_name!("id"), NamespaceId::None, None, "new"));
        assert_eq!(doc.get_element_by_id("old"), None);
        assert_eq!(doc.get_element_by_id("new"), Some(div));
        assert!(doc.remove_attr(div, &local_name!("id"), NamespaceId::None));
        assert_eq!(doc.get_element_by_id("new"), None);
    }

    #[test]
    fn set_text_equal_text_keeps_damage_and_shares_stay_intact() {
        let mut doc = Document::from_html("<!doctype html><div id=d>héllo wörld</div>");
        let div = doc.get_element_by_id("d").expect("div");
        let text = doc.child_at(div, 0).expect("text");
        doc.resolve_styles();
        doc.take_damage();
        assert!(doc.set_text(text, "héllo wörld"));
        assert!(doc.damage().is_empty());
        let clone = doc.deep_clone_node(text);
        assert!(doc.set_text(text, "héllo wö"));
        assert_eq!(doc.text(text), Some("héllo wö"));
        assert_eq!(doc.text(clone), Some("héllo wörld"));
        assert!(doc.set_text(clone, "a much longer replacement"));
        assert_eq!(doc.text(clone), Some("a much longer replacement"));
        assert_eq!(doc.text(text), Some("héllo wö"));
    }

    #[test]
    fn listed_tag_predicates_need_html_elements_with_the_listed_tag() {
        let mut doc = Document::new();
        for (ns, tag, want) in [
            (NamespaceId::Html, "select", true),
            (NamespaceId::Html, "textarea", true),
            (NamespaceId::Html, "div", false),
            (NamespaceId::Svg, "select", false),
        ] {
            let node = doc.create_element(LocalName::from(tag), ns, None);
            assert_eq!(doc.owns_descendant_state(node), want, "{tag} {ns:?}");
        }
        for (ns, tag, attr, want) in [
            (NamespaceId::Html, "li", "value", true),
            (NamespaceId::Html, "ol", "start", true),
            (NamespaceId::Html, "ol", "reversed", true),
            (NamespaceId::Html, "div", "value", false),
            (NamespaceId::Svg, "li", "value", false),
        ] {
            let node = doc.create_element(LocalName::from(tag), ns, None);
            let local = LocalName::from(attr);
            let got = doc.attr_affects_generated_content(node, &local, NamespaceId::None);
            assert_eq!(got, want, "{tag} {attr} {ns:?}");
        }
        for (ns, tag, attr, want) in [
            (NamespaceId::Html, "input", "value", true),
            (NamespaceId::Html, "input", "placeholder", true),
            (NamespaceId::Html, "textarea", "placeholder", true),
            (NamespaceId::Html, "textarea", "value", false),
            (NamespaceId::Html, "div", "value", false),
            (NamespaceId::Svg, "input", "value", false),
        ] {
            let node = doc.create_element(LocalName::from(tag), ns, None);
            let local = LocalName::from(attr);
            let got = doc.attr_is_shown_text(node, &local, NamespaceId::None);
            assert_eq!(got, want, "{tag} {attr} {ns:?}");
        }
        for (ns, tag, want) in [
            (NamespaceId::Html, "img", true),
            (NamespaceId::Html, "div", false),
            (NamespaceId::Svg, "img", false),
        ] {
            let node = doc.create_element(LocalName::from(tag), ns, None);
            let got = doc.image_without_picture(node);
            assert_eq!(got, want, "{tag} {ns:?}");
        }
    }

    #[test]
    fn attribute_tag_lists_match_only_listed_html_elements() {
        for (ns, tag, want) in [
            (NamespaceId::Html, "fieldset", 1u32),
            (NamespaceId::Html, "optgroup", 1),
            (NamespaceId::Html, "div", 0),
            (NamespaceId::Svg, "fieldset", 0),
        ] {
            let mut doc = Document::new();
            let node = doc.create_element(LocalName::from(tag), ns, None);
            doc.set_attr(node, local_name!("disabled"), NamespaceId::None, None, "");
            let rare = doc.rare_doc.as_deref();
            let count = rare.map_or(0, |rare| rare.disabled_container_attr_count);
            assert_eq!(count, want, "set_attr {tag} {ns:?}");
            let mut doc = Document::new();
            let node = doc.create_element(LocalName::from(tag), ns, None);
            doc.push_fresh_attr(node, local_name!("disabled"), NamespaceId::None, None, "");
            let name = local_name!("contenteditable");
            doc.push_fresh_attr(node, name, NamespaceId::None, None, "");
            let rare = doc.rare_doc.as_deref();
            let disabled = rare.map_or(0, |rare| rare.disabled_container_attr_count);
            assert_eq!(disabled, want, "push_fresh_attr {tag} {ns:?}");
            let editable = rare.map_or(0, |rare| rare.contenteditable_attr_count);
            assert_eq!(editable, u32::from(ns.is_html()), "ce {tag} {ns:?}");
        }
    }

    #[test]
    fn base_link_and_option_tag_lists_need_their_html_tags() {
        let url = Url::parse("https://start.test/page").expect("URL");
        let mut doc = Document::parse_html(
            "<!doctype html><html><head id=h></head><body id=b></body></html>",
            url,
            Viewport::default(),
        );
        let head = doc.get_element_by_id("h").expect("head");
        for (ns, tag, moves) in [
            (NamespaceId::Svg, "base", false),
            (NamespaceId::Html, "div", false),
            (NamespaceId::Html, "base", true),
        ] {
            let node = doc.create_element(LocalName::from(tag), ns, None);
            doc.append_child(head, node);
            let href = local_name!("href");
            doc.set_attr(node, href, NamespaceId::None, None, "https://moved.test/");
            let moved = doc.base_url().as_str() == "https://moved.test/";
            assert_eq!(moved, moves, "base {tag} {ns:?}");
        }
        for (ns, tag, dropped) in [
            (NamespaceId::Svg, "link", false),
            (NamespaceId::Html, "div", false),
            (NamespaceId::Html, "link", true),
        ] {
            let node = doc.create_element(LocalName::from(tag), ns, None);
            doc.append_child(head, node);
            let rare = doc.rare_doc.as_deref_mut().expect("rare document data");
            rare.linked_stylesheet_urls
                .insert(node, "sheet.css".to_owned());
            doc.set_attr(
                node,
                local_name!("href"),
                NamespaceId::None,
                None,
                "new.css",
            );
            let kept = doc
                .rare_doc
                .as_deref()
                .is_some_and(|rare| rare.linked_stylesheet_urls.contains_key(&node));
            assert_eq!(!kept, dropped, "link {tag} {ns:?}");
        }
        let body = doc.get_element_by_id("b").expect("body");
        let select = doc.create_element(LocalName::from("select"), NamespaceId::Html, None);
        doc.append_child(body, select);
        for (ns, tag, chosen) in [
            (NamespaceId::Svg, "option", false),
            (NamespaceId::Html, "div", false),
            (NamespaceId::Html, "option", true),
        ] {
            let node = doc.create_element(LocalName::from(tag), ns, None);
            doc.append_child(select, node);
            let selected_attr = local_name!("selected");
            doc.set_attr(node, selected_attr, NamespaceId::None, None, "");
            let el = doc.element(select).expect("select");
            let selected = el.rare().and_then(|rare| rare.selected_option);
            assert_eq!(selected, chosen.then_some(node), "option {tag} {ns:?}");
        }
    }
    fn required_input(doc: &mut Document) -> NodeId {
        let input = doc.create_element(LocalName::from("input"), NamespaceId::Html, None);
        doc.set_attr(input, local_name!("required"), NamespaceId::None, None, "");
        input
    }
    #[test]
    fn a_late_select_hears_of_its_options_and_a_search_box_costs_no_checks() {
        let mut doc = Document::from_html("<body><form><input required></form></body>");
        assert!(!doc.has_state_from_children());
        let select = doc.create_element(LocalName::from("select"), NamespaceId::Html, None);
        let option = doc.create_element(LocalName::from("option"), NamespaceId::Html, None);
        assert!(doc.has_state_from_children());
        doc.append_fresh_child(select, option);
        let rare = doc.rare_doc.as_deref().expect("rare data");
        assert!(rare.dirty_controls.contains(&select));
    }
    #[test]
    fn control_around_fieldset_and_moved_subtree_updates_validity() {
        let mut doc = Document::from_html("<form id=f><fieldset id=s></fieldset></form>");
        let form = doc.get_element_by_id("f").expect("form");
        let fieldset = doc.get_element_by_id("s").expect("fieldset");
        let before = required_input(&mut doc);
        assert!(doc.insert_before(fieldset, before));
        doc.resolve_styles();
        let fresh = "<form id=f><input required><fieldset id=s></fieldset></form>";
        assert_form_validity(&doc, "f", fresh, true);
        assert_form_validity(&doc, "s", fresh, false);
        let wrapper = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
        let inner = required_input(&mut doc);
        assert!(doc.append_child(wrapper, inner));
        assert!(doc.append_child(fieldset, wrapper));
        doc.resolve_styles();
        let fresh = "<form id=f><input required><fieldset id=s><div><input required></div></fieldset></form>";
        assert_form_validity(&doc, "f", fresh, true);
        assert_form_validity(&doc, "s", fresh, true);
        let last = required_input(&mut doc);
        assert!(doc.append_child(form, last));
        doc.resolve_styles();
        let fresh = "<form id=f><input required><fieldset id=s><div><input required></div></fieldset><input required></form>";
        assert_form_validity(&doc, "f", fresh, true);
        assert_form_validity(&doc, "s", fresh, true);
    }
    #[test]
    fn removing_a_focused_subtree_clears_focus_within_on_its_ancestors() {
        let mut doc = Document::from_html(
            "<!doctype html><style>div:focus-within{color:rgb(255,0,0)}</style>\
             <div id=d><input id=i><span id=s></span></div><div id=d2><input id=i2></div>",
        );
        doc.resolve_styles();
        let d = doc.get_element_by_id("d").expect("d");
        let i = doc.get_element_by_id("i").expect("i");
        let s = doc.get_element_by_id("s").expect("s");
        let d2 = doc.get_element_by_id("d2").expect("d2");
        let i2 = doc.get_element_by_id("i2").expect("i2");
        assert!(doc.set_focus_to(i));
        doc.resolve_styles();
        assert_eq!(computed_color(&doc, d), red());
        doc.remove_node(s);
        doc.resolve_styles();
        assert_eq!(
            computed_color(&doc, d),
            red(),
            "a sibling going keeps focus"
        );
        assert_eq!(doc.get_focussed_node_id(), Some(i));
        doc.remove_node(i);
        doc.resolve_styles();
        assert_ne!(
            computed_color(&doc, d),
            red(),
            "focus-within clears with its input"
        );
        assert_eq!(doc.get_focussed_node_id(), None);
        assert!(doc.set_focus_to(i2));
        doc.resolve_styles();
        assert_eq!(computed_color(&doc, d2), red());
    }
}
