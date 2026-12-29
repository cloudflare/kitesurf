// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Host DOM, media, and font metric traits plus a standalone TestDom for tests and fuzzers.

use crate::atom::{AtomId, AtomTable};
use crate::computed::{FontStyle, WritingMode};
use crate::inline_vec::InlineVec;

/// Flat arena node index.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct NodeId(pub u32);

impl NodeId {
    #[inline]
    pub const fn as_usize(self) -> usize {
        self.0 as usize
    }
}

/// Element XML/HTML namespace tag.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
#[repr(u8)]
pub enum NamespaceId {
    #[default]
    Html = 0,
    Svg = 1,
    MathMl = 2,
    Other = 3,
}

/// Bitset of interactive and structural element pseudo-class states.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct ElementState(pub u32);

impl ElementState {
    pub const EMPTY: Self = Self(0);
    pub const HOVER: Self = Self(1 << 0);
    pub const ACTIVE: Self = Self(1 << 1);
    pub const FOCUS: Self = Self(1 << 2);
    pub const FOCUS_WITHIN: Self = Self(1 << 3);
    pub const FOCUS_VISIBLE: Self = Self(1 << 4);
    pub const CHECKED: Self = Self(1 << 5);
    pub const INDETERMINATE: Self = Self(1 << 6);
    pub const DISABLED: Self = Self(1 << 7);
    pub const ENABLED: Self = Self(1 << 8);
    pub const REQUIRED: Self = Self(1 << 9);
    pub const OPTIONAL: Self = Self(1 << 10);
    pub const READ_ONLY: Self = Self(1 << 11);
    pub const READ_WRITE: Self = Self(1 << 12);
    pub const VALID: Self = Self(1 << 13);
    pub const INVALID: Self = Self(1 << 14);
    pub const USER_VALID: Self = Self(1 << 15);
    pub const USER_INVALID: Self = Self(1 << 16);
    pub const IN_RANGE: Self = Self(1 << 17);
    pub const OUT_OF_RANGE: Self = Self(1 << 18);
    pub const LINK: Self = Self(1 << 19);
    pub const VISITED: Self = Self(1 << 20);
    pub const TARGET: Self = Self(1 << 21);
    pub const DEFAULT: Self = Self(1 << 22);
    pub const DEFINED: Self = Self(1 << 23);
    pub const FULLSCREEN: Self = Self(1 << 24);
    pub const MODAL: Self = Self(1 << 25);
    pub const POPOVER_OPEN: Self = Self(1 << 26);
    pub const OPEN: Self = Self(1 << 27);
    pub const PLACEHOLDER_SHOWN: Self = Self(1 << 28);
    pub const AUTOFILL: Self = Self(1 << 29);

    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    #[inline]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    #[inline]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
}

/// Active media device category for @media evaluation.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
#[repr(u8)]
pub enum MediaType {
    #[default]
    Screen = 0,
    Print = 1,
}

/// Static-generic media environment provided by the host.
pub trait MediaEnv {
    fn viewport_width(&self) -> f32;
    fn viewport_height(&self) -> f32;
    fn device_pixel_ratio(&self) -> f32 {
        1.0
    }
    fn media_type(&self) -> MediaType {
        MediaType::Screen
    }
    fn prefers_dark_color_scheme(&self) -> bool {
        false
    }
    fn prefers_reduced_motion(&self) -> bool {
        false
    }
    fn color_bits(&self) -> u8 {
        8
    }
}

/// Font fields a style needs to resolve its first available font.
#[derive(Clone, Copy, Debug)]
pub struct FontRequest<'a> {
    /// Raw CSS family list entries, generic keywords included.
    pub families: &'a [&'a str],
    pub size: f32,
    pub weight: f32,
    /// Font stretch in percent, 100.0 for normal.
    pub stretch: f32,
    pub style: FontStyle,
    pub writing_mode: WritingMode,
}

/// Metrics of the first available font, as ratios of the font size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FontRelativeMetrics {
    pub ch: f32,
    pub ex: f32,
    pub cap: f32,
    pub ic: f32,
    pub line_height: f32,
}

impl Default for FontRelativeMetrics {
    fn default() -> Self {
        Self {
            ch: 0.5,
            ex: 0.5,
            cap: 0.7,
            ic: 1.0,
            line_height: 1.2,
        }
    }
}

/// Static-generic font metric hook for font-relative length units.
pub trait FontMetrics {
    fn root_font_size(&self) -> f32 {
        16.0
    }
    fn ch_ratio(&self) -> f32 {
        0.5
    }
    fn ex_ratio(&self) -> f32 {
        0.5
    }
    fn ic_ratio(&self) -> f32 {
        1.0
    }
    fn cap_ratio(&self) -> f32 {
        0.7
    }
    /// Metrics of `font`'s first available face; the default keeps today's ratios.
    fn relative_metrics(&self, _font: FontRequest<'_>) -> FontRelativeMetrics {
        FontRelativeMetrics {
            ch: self.ch_ratio(),
            ex: self.ex_ratio(),
            cap: self.cap_ratio(),
            ic: self.ic_ratio(),
            line_height: 1.2,
        }
    }
}

/// Default media environment (1280x720 screen, 1x DPR).
#[derive(Clone, Copy, Debug)]
pub struct DefaultMediaEnv {
    pub width: f32,
    pub height: f32,
    pub dpr: f32,
    pub media_type: MediaType,
    pub dark: bool,
    pub reduced_motion: bool,
}

impl Default for DefaultMediaEnv {
    fn default() -> Self {
        Self {
            width: 1280.0,
            height: 720.0,
            dpr: 1.0,
            media_type: MediaType::Screen,
            dark: false,
            reduced_motion: false,
        }
    }
}

impl MediaEnv for DefaultMediaEnv {
    fn viewport_width(&self) -> f32 {
        self.width
    }
    fn viewport_height(&self) -> f32 {
        self.height
    }
    fn device_pixel_ratio(&self) -> f32 {
        self.dpr
    }
    fn media_type(&self) -> MediaType {
        self.media_type
    }
    fn prefers_dark_color_scheme(&self) -> bool {
        self.dark
    }
    fn prefers_reduced_motion(&self) -> bool {
        self.reduced_motion
    }
}

/// Default fallback font metrics when no font engine is wired.
#[derive(Clone, Copy, Debug, Default)]
pub struct DefaultFontMetrics;

impl FontMetrics for DefaultFontMetrics {}

/// Read-only static-generic DOM interface consumed by selector matching and cascade.
pub trait DomView {
    fn node_count(&self) -> usize;
    fn root(&self) -> NodeId;
    fn parent(&self, node: NodeId) -> Option<NodeId>;
    /// Parent inside the same tree: a shadow root is a boundary, so its children have none.
    fn parent_in_tree(&self, node: NodeId) -> Option<NodeId> {
        let parent = self.parent(node)?;
        if self.has_shadow_roots()
            && !self.is_element(parent)
            && self
                .parent(parent)
                .is_some_and(|host| self.is_element(host))
        {
            return None;
        }
        Some(parent)
    }
    fn first_child(&self, node: NodeId) -> Option<NodeId>;
    fn last_child(&self, node: NodeId) -> Option<NodeId>;
    fn prev_sibling(&self, node: NodeId) -> Option<NodeId>;
    fn next_sibling(&self, node: NodeId) -> Option<NodeId>;

    /// Fast-path flag: when false, parent() equals flat_parent().
    /// A shadow root is a non-element child node of its host.
    fn has_shadow_roots(&self) -> bool {
        false
    }
    fn flat_parent(&self, node: NodeId) -> Option<NodeId> {
        self.parent(node)
    }
    fn shadow_host(&self, _node: NodeId) -> Option<NodeId> {
        None
    }
    fn assigned_slot(&self, _node: NodeId) -> Option<NodeId> {
        None
    }
    /// Content-box size from the last layout; None before layout counts as 0 x 0.
    fn container_size(&self, _node: NodeId) -> Option<(f32, f32)> {
        None
    }

    fn is_element(&self, node: NodeId) -> bool;
    fn is_text(&self, node: NodeId) -> bool;
    /// Text of a text node, or `None` for any other node.
    fn text(&self, _node: NodeId) -> Option<&str> {
        None
    }
    fn is_empty_for_pseudo(&self, node: NodeId) -> bool;
    fn tag_name(&self, node: NodeId) -> Option<&str>;
    fn tag_atom(&self, _node: NodeId) -> Option<AtomId> {
        None
    }
    fn namespace(&self, node: NodeId) -> NamespaceId;
    fn id_str(&self, node: NodeId) -> Option<&str>;
    fn id_atom(&self, _node: NodeId) -> Option<AtomId> {
        None
    }
    fn has_class(&self, node: NodeId, class_name: &str, ascii_case_insensitive: bool) -> bool;
    fn for_each_class(&self, node: NodeId, f: &mut dyn FnMut(&str));
    /// Atom ids are cached between restyles, so an id must keep its name for the DOM's lifetime.
    fn for_each_class_atom(&self, _node: NodeId, _f: &mut dyn FnMut(AtomId, &str)) -> bool {
        false
    }
    fn attr_value(&self, node: NodeId, name: &str) -> Option<&str>;
    fn has_attr(&self, node: NodeId, name: &str) -> bool {
        self.attr_value(node, name).is_some()
    }
    fn has_any_attr_matching(&self, _node: NodeId, _pred: impl FnMut(&str) -> bool) -> bool {
        true
    }
    /// Invoke `visit` for every attribute name on `node`. Returns `false` if unsupported.
    fn for_each_attr_name(&self, _node: NodeId, _visit: impl FnMut(&str)) -> bool {
        false
    }
    /// Walk the tree recording precomputed token hashes instead of strings.
    /// Returns `false` if unsupported, in which case nothing was recorded.
    fn scan_presence_hashes(
        &self,
        _scan: &mut crate::selectors::PresenceScan,
        _states: &mut ElementState,
    ) -> bool {
        false
    }
    fn element_state(&self, node: NodeId) -> ElementState;
    fn inline_style(&self, node: NodeId) -> Option<&str>;
    fn is_html_document(&self) -> bool {
        true
    }
    fn is_quirks_mode(&self) -> bool {
        false
    }
    /// Resolves `url` against the document base; `None` when it has no base.
    fn resolve_url(&self, _url: &str) -> Option<String> {
        None
    }
    fn lang_value(&self, node: NodeId) -> Option<&str> {
        self.attr_value(node, "lang")
    }
    fn has_part(&self, _node: NodeId, _part: &str) -> bool {
        false
    }

    /// Compact element fingerprint for O(1) style-sharing rejection.
    fn element_fingerprint(&self, node: NodeId) -> u64 {
        let tag = self.tag_atom(node).map_or(0, AtomId::as_u32) as u64;
        let st = self.element_state(node).0 as u64;
        let has_id = u64::from(self.id_str(node).is_some());
        let has_inline = u64::from(self.inline_style(node).is_some());
        let mut h = (tag << 34) | (has_id << 33) | (has_inline << 32) | st;
        self.for_each_class(node, &mut |class| {
            for byte in class.bytes() {
                h ^= u64::from(byte);
                h = h.wrapping_mul(0x100_0000_01b3);
            }
            h ^= 0xff;
            h = h.wrapping_mul(0x100_0000_01b3);
        });
        h
    }
}

/// Minimal standalone arena DOM used by unit tests and fuzz targets.
#[derive(Clone, Debug)]
pub struct TestDom {
    pub atoms: AtomTable,
    links: Vec<NodeLinks>,
    hot: Vec<NodeHot>,
    class_spans: Vec<Span>,
    class_atoms: Vec<AtomId>,
    attr_spans: Vec<Span>,
    attr_pairs: Vec<(AtomId, AtomId)>,
    cold: Vec<NodeCold>,
    container_sizes: Vec<(NodeId, f32, f32)>,
    text_arena: String,
    pub quirks_mode: bool,
    /// Base URL used by `resolve_url` in tests; `None` resolves nothing.
    pub resolve_base: Option<String>,
    /// Elements that a test treats as shadow hosts.
    #[cfg(test)]
    pub(crate) test_hosts: Vec<NodeId>,
}

/// Link slots use NO_NODE for a missing neighbor so the record stays 20 bytes.
const NO_NODE: u32 = u32::MAX;
/// Dense index into the cold arena when a node has no rare fields.
const NO_COLD: u32 = u32::MAX;
/// Sentinel for a node with no id attribute; real atom ids stay below it.
const NO_ATOM: AtomId = AtomId(u32::MAX);

/// Start and length of one node's slice in a flat per-DOM arena.
#[derive(Clone, Copy, Debug, Default)]
struct Span {
    start: u32,
    len: u32,
}

impl Span {
    const EMPTY: Self = Self { start: 0, len: 0 };

    #[inline]
    fn range(self) -> std::ops::Range<usize> {
        let start = self.start as usize;
        start..start + self.len as usize
    }
}

type PartList = InlineVec<AtomId, 1>;

/// Tree links for one node; three records fit in a 64-byte cacheline.
#[derive(Clone, Copy, Debug)]
struct NodeLinks {
    parent: u32,
    first_child: u32,
    last_child: u32,
    prev_sibling: u32,
    next_sibling: u32,
}

impl NodeLinks {
    const EMPTY: Self = Self {
        parent: NO_NODE,
        first_child: NO_NODE,
        last_child: NO_NODE,
        prev_sibling: NO_NODE,
        next_sibling: NO_NODE,
    };
}

#[inline]
fn node_slot(id: Option<NodeId>) -> u32 {
    match id {
        Some(node) => node.0,
        None => NO_NODE,
    }
}

#[inline]
fn slot_node(slot: u32) -> Option<NodeId> {
    if slot == NO_NODE {
        None
    } else {
        Some(NodeId(slot))
    }
}

/// Words in the stack bitset that dedups atoms seen during one presence scan.
const SEEN_WORDS: usize = 16;

/// Set `id` in the stack seen bitset; returns true when its hash must be inserted.
#[inline]
fn mark_atom_seen(seen: &mut [u64; SEEN_WORDS], id: AtomId) -> bool {
    let index = id.0 as usize;
    if index >= SEEN_WORDS * 64 {
        // Out of range: re-inserting a bloom hash is idempotent, skipping is not.
        return true;
    }
    let mask = 1u64 << (index & 63);
    let word = &mut seen[index >> 6];
    if (*word & mask) != 0 {
        return false;
    }
    *word |= mask;
    true
}

/// Precomputed hash of `id`, or 0 for an id the table never handed out.
#[inline]
fn ci_hash_at(hashes: &[u64], id: AtomId) -> u64 {
    hashes.get(id.0 as usize).copied().unwrap_or(0)
}

/// Hash one element's tag, id, classes and attribute names into the scan.
#[inline]
fn record_element_hashes(
    hot: &NodeHot,
    classes: &[AtomId],
    attrs: &[(AtomId, AtomId)],
    hashes: &[u64],
    seen: &mut [u64; SEEN_WORDS],
    scan: &mut crate::selectors::PresenceScan,
) {
    if mark_atom_seen(seen, hot.tag_atom) {
        scan.insert_hash(ci_hash_at(hashes, hot.tag_atom));
    }
    if hot.id_atom != NO_ATOM && mark_atom_seen(seen, hot.id_atom) {
        scan.insert_hash(ci_hash_at(hashes, hot.id_atom));
    }
    for &class in classes {
        scan.insert_class_hash(ci_hash_at(hashes, class));
    }
    for &(name, _) in attrs {
        if mark_atom_seen(seen, name) {
            scan.insert_hash(ci_hash_at(hashes, name));
        }
    }
}

/// Kind discriminator kept out of the cold data so walks read it inline.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
enum NodeKindTag {
    Document = 0,
    Text = 1,
    Element = 2,
}

/// Fields touched by every selector walk; kept dense and under 24 bytes.
#[derive(Clone, Copy, Debug)]
struct NodeHot {
    tag_atom: AtomId,
    state: ElementState,
    id_atom: AtomId,
    cold: u32,
    kind: NodeKindTag,
    ns: NamespaceId,
}

impl NodeHot {
    const fn plain(kind: NodeKindTag) -> Self {
        Self {
            tag_atom: AtomId::EMPTY,
            state: ElementState::EMPTY,
            id_atom: NO_ATOM,
            cold: NO_COLD,
            kind,
            ns: NamespaceId::Html,
        }
    }

    const fn element(tag_atom: AtomId) -> Self {
        Self {
            tag_atom,
            state: ElementState::EMPTY,
            id_atom: NO_ATOM,
            cold: NO_COLD,
            kind: NodeKindTag::Element,
            ns: NamespaceId::Html,
        }
    }

    #[inline]
    fn is_element(&self) -> bool {
        matches!(self.kind, NodeKindTag::Element)
    }
}

/// Rarely read fields stored in a sparse arena keyed by `NodeHot::cold`.
#[derive(Clone, Debug, Default)]
struct NodeCold {
    inline_style: Option<AtomId>,
    text_start: u32,
    text_len: u32,
    parts: PartList,
}

impl Default for TestDom {
    fn default() -> Self {
        Self::new()
    }
}

impl TestDom {
    pub fn new() -> Self {
        // Small floor avoids parallel 0->4->8->16 realloc cascades per DOM.
        const INITIAL_NODES: usize = 16;
        let mut dom = Self {
            atoms: AtomTable::new(),
            links: Vec::with_capacity(INITIAL_NODES),
            hot: Vec::with_capacity(INITIAL_NODES),
            class_spans: Vec::with_capacity(INITIAL_NODES),
            class_atoms: Vec::new(),
            attr_spans: Vec::with_capacity(INITIAL_NODES),
            attr_pairs: Vec::new(),
            cold: Vec::new(),
            container_sizes: Vec::new(),
            text_arena: String::new(),
            quirks_mode: false,
            resolve_base: None,
            #[cfg(test)]
            test_hosts: Vec::new(),
        };
        dom.push_node(NodeHot::plain(NodeKindTag::Document));
        dom
    }

    fn push_node(&mut self, hot: NodeHot) -> NodeId {
        let id = NodeId(self.links.len() as u32);
        self.links.push(NodeLinks::EMPTY);
        self.hot.push(hot);
        self.class_spans.push(Span::EMPTY);
        self.attr_spans.push(Span::EMPTY);
        id
    }

    fn cold_mut(&mut self, index: usize) -> &mut NodeCold {
        let slot = self.hot[index].cold;
        if slot == NO_COLD {
            self.cold.push(NodeCold::default());
            let slot = (self.cold.len() - 1) as u32;
            self.hot[index].cold = slot;
            &mut self.cold[slot as usize]
        } else {
            &mut self.cold[slot as usize]
        }
    }

    #[inline]
    fn cold_of(&self, index: usize) -> Option<&NodeCold> {
        let slot = self.hot.get(index)?.cold;
        if slot == NO_COLD {
            None
        } else {
            self.cold.get(slot as usize)
        }
    }

    #[inline]
    fn class_slice(&self, index: usize) -> &[AtomId] {
        let Some(span) = self.class_spans.get(index) else {
            return &[];
        };
        self.class_atoms.get(span.range()).unwrap_or(&[])
    }

    #[inline]
    fn attr_slice(&self, index: usize) -> &[(AtomId, AtomId)] {
        let Some(span) = self.attr_spans.get(index) else {
            return &[];
        };
        self.attr_pairs.get(span.range()).unwrap_or(&[])
    }

    fn replace_classes(&mut self, index: usize, value: &str) {
        let span = self.class_spans[index];
        let end = span.start as usize + span.len as usize;
        let start = if span.len > 0 && end == self.class_atoms.len() {
            self.class_atoms.truncate(span.start as usize);
            span.start as usize
        } else {
            self.class_atoms.len()
        };
        let mut len = 0u32;
        for class in value.split_ascii_whitespace() {
            let atom = self.atoms.intern(class);
            self.class_atoms.push(atom);
            len += 1;
        }
        self.class_spans[index] = if len == 0 {
            Span::EMPTY
        } else {
            Span {
                start: start as u32,
                len,
            }
        };
    }

    fn push_attr(&mut self, index: usize, name: AtomId, value: AtomId) {
        let span = self.attr_spans[index];
        let end = span.start as usize + span.len as usize;
        let start = if span.len == 0 {
            self.attr_pairs.len()
        } else if end == self.attr_pairs.len() {
            span.start as usize
        } else {
            let start = self.attr_pairs.len();
            for offset in 0..span.len as usize {
                let pair = self.attr_pairs[span.start as usize + offset];
                self.attr_pairs.push(pair);
            }
            start
        };
        self.attr_pairs.push((name, value));
        self.attr_spans[index] = Span {
            start: start as u32,
            len: span.len + 1,
        };
    }

    #[inline]
    fn text_of(&self, index: usize) -> &str {
        let Some(cold) = self.cold_of(index) else {
            return "";
        };
        let start = cold.text_start as usize;
        let end = start + cold.text_len as usize;
        self.text_arena.get(start..end).unwrap_or("")
    }

    pub fn create_element(&mut self, tag: &str) -> NodeId {
        let tag_atom = self.atoms.intern_ascii_lowercase(tag);
        self.push_node(NodeHot::element(tag_atom))
    }

    pub fn create_text(&mut self, text: &str) -> NodeId {
        let id = self.push_node(NodeHot::plain(NodeKindTag::Text));
        if !text.is_empty() {
            let start = self.text_arena.len() as u32;
            self.text_arena.push_str(text);
            let len = self.text_arena.len() as u32 - start;
            let cold = self.cold_mut(id.as_usize());
            cold.text_start = start;
            cold.text_len = len;
        }
        id
    }

    pub fn append_child(&mut self, parent: NodeId, child: NodeId) {
        let parent_idx = parent.as_usize();
        let child_idx = child.as_usize();
        let prev_last = slot_node(self.links[parent_idx].last_child);
        self.links[child_idx].parent = parent.0;
        self.links[child_idx].prev_sibling = node_slot(prev_last);
        self.links[child_idx].next_sibling = NO_NODE;
        match prev_last {
            Some(last) => self.links[last.as_usize()].next_sibling = child.0,
            None => self.links[parent_idx].first_child = child.0,
        }
        self.links[parent_idx].last_child = child.0;
    }

    pub fn set_attr(&mut self, node: NodeId, name: &str, value: &str) {
        let index = node.as_usize();
        let is_id = name.eq_ignore_ascii_case("id");
        let id_atom = if is_id {
            self.atoms.intern(value)
        } else {
            NO_ATOM
        };
        let Some(hot) = self.hot.get(index) else {
            return;
        };
        if !hot.is_element() {
            return;
        }
        let key_atom = if hot.ns == NamespaceId::Html {
            self.atoms.intern_ascii_lowercase(name)
        } else {
            self.atoms.intern(name)
        };
        if is_id {
            self.hot[index].id_atom = id_atom;
        } else if name.eq_ignore_ascii_case("class") {
            self.replace_classes(index, value);
        } else if name.eq_ignore_ascii_case("style") {
            let style_atom = self.atoms.intern(value);
            self.cold_mut(index).inline_style = Some(style_atom);
        } else if name.eq_ignore_ascii_case("part") {
            let mut parts = PartList::new();
            for part in value.split_ascii_whitespace() {
                parts.push(self.atoms.intern(part));
            }
            self.cold_mut(index).parts = parts;
        }
        let value_atom = self.atoms.intern(value);
        let existing = {
            let attrs = self.attr_slice(index);
            attrs.iter().position(|(stored, _)| *stored == key_atom)
        };
        if let Some(offset) = existing {
            let span = self.attr_spans[index];
            let pos = span.start as usize + offset;
            if let Some(slot) = self.attr_pairs.get_mut(pos) {
                slot.1 = value_atom;
            }
        } else {
            self.push_attr(index, key_atom, value_atom);
        }
    }

    pub fn set_container_size(&mut self, node: NodeId, size: (f32, f32)) {
        self.container_sizes.retain(|(id, _, _)| *id != node);
        self.container_sizes.push((node, size.0, size.1));
    }

    pub fn set_state(&mut self, node: NodeId, state: ElementState) {
        let Some(hot) = self.hot.get_mut(node.as_usize()) else {
            return;
        };
        if hot.is_element() {
            hot.state = state;
        }
    }

    pub fn set_namespace(&mut self, node: NodeId, ns: NamespaceId) {
        let Some(hot) = self.hot.get_mut(node.as_usize()) else {
            return;
        };
        if hot.is_element() {
            hot.ns = ns;
        }
    }
}

impl DomView for TestDom {
    #[cfg(test)]
    fn shadow_host(&self, node: NodeId) -> Option<NodeId> {
        self.test_hosts.contains(&node).then_some(node)
    }

    fn node_count(&self) -> usize {
        self.links.len()
    }
    fn root(&self) -> NodeId {
        NodeId(0)
    }
    fn parent(&self, node: NodeId) -> Option<NodeId> {
        self.links
            .get(node.as_usize())
            .and_then(|links| slot_node(links.parent))
    }
    fn first_child(&self, node: NodeId) -> Option<NodeId> {
        self.links
            .get(node.as_usize())
            .and_then(|links| slot_node(links.first_child))
    }
    fn last_child(&self, node: NodeId) -> Option<NodeId> {
        self.links
            .get(node.as_usize())
            .and_then(|links| slot_node(links.last_child))
    }
    fn prev_sibling(&self, node: NodeId) -> Option<NodeId> {
        self.links
            .get(node.as_usize())
            .and_then(|links| slot_node(links.prev_sibling))
    }
    fn next_sibling(&self, node: NodeId) -> Option<NodeId> {
        self.links
            .get(node.as_usize())
            .and_then(|links| slot_node(links.next_sibling))
    }
    fn is_element(&self, node: NodeId) -> bool {
        self.hot
            .get(node.as_usize())
            .is_some_and(NodeHot::is_element)
    }
    fn is_text(&self, node: NodeId) -> bool {
        self.hot
            .get(node.as_usize())
            .is_some_and(|hot| hot.kind == NodeKindTag::Text)
    }
    fn text(&self, node: NodeId) -> Option<&str> {
        self.is_text(node).then(|| self.text_of(node.as_usize()))
    }
    fn is_empty_for_pseudo(&self, node: NodeId) -> bool {
        let mut child = self.first_child(node);
        while let Some(c) = child {
            let index = c.as_usize();
            match self.hot[index].kind {
                NodeKindTag::Element => return false,
                NodeKindTag::Text if !self.text_of(index).is_empty() => return false,
                _ => {}
            }
            child = self.next_sibling(c);
        }
        true
    }
    fn tag_name(&self, node: NodeId) -> Option<&str> {
        let hot = self.hot.get(node.as_usize())?;
        if hot.is_element() {
            Some(self.atoms.resolve(hot.tag_atom))
        } else {
            None
        }
    }
    fn tag_atom(&self, node: NodeId) -> Option<AtomId> {
        let hot = self.hot.get(node.as_usize())?;
        if hot.is_element() {
            Some(hot.tag_atom)
        } else {
            None
        }
    }
    fn namespace(&self, node: NodeId) -> NamespaceId {
        self.hot
            .get(node.as_usize())
            .map_or(NamespaceId::Html, |hot| hot.ns)
    }
    fn id_str(&self, node: NodeId) -> Option<&str> {
        let atom = self.id_atom(node)?;
        Some(self.atoms.resolve(atom))
    }
    fn id_atom(&self, node: NodeId) -> Option<AtomId> {
        let hot = self.hot.get(node.as_usize())?;
        if hot.is_element() && hot.id_atom != NO_ATOM {
            Some(hot.id_atom)
        } else {
            None
        }
    }
    fn has_class(&self, node: NodeId, class_name: &str, ascii_case_insensitive: bool) -> bool {
        let classes = self.class_slice(node.as_usize());
        if ascii_case_insensitive {
            classes.iter().any(|class| {
                self.atoms
                    .resolve_bytes(*class)
                    .eq_ignore_ascii_case(class_name.as_bytes())
            })
        } else {
            classes
                .iter()
                .any(|class| self.atoms.resolve_bytes(*class) == class_name.as_bytes())
        }
    }
    fn for_each_class(&self, node: NodeId, f: &mut dyn FnMut(&str)) {
        for class in self.class_slice(node.as_usize()) {
            f(self.atoms.resolve(*class));
        }
    }
    fn for_each_class_atom(&self, node: NodeId, f: &mut dyn FnMut(AtomId, &str)) -> bool {
        for class in self.class_slice(node.as_usize()) {
            f(*class, self.atoms.resolve(*class));
        }
        true
    }
    fn has_any_attr_matching(&self, node: NodeId, mut pred: impl FnMut(&str) -> bool) -> bool {
        self.attr_slice(node.as_usize())
            .iter()
            .any(|(name, _)| pred(self.atoms.resolve(*name)))
    }
    fn for_each_attr_name(&self, node: NodeId, mut visit: impl FnMut(&str)) -> bool {
        for (name, _) in self.attr_slice(node.as_usize()) {
            visit(self.atoms.resolve(*name));
        }
        true
    }
    fn attr_value(&self, node: NodeId, name: &str) -> Option<&str> {
        self.attr_slice(node.as_usize())
            .iter()
            .find(|(stored, _)| {
                self.atoms
                    .resolve_bytes(*stored)
                    .eq_ignore_ascii_case(name.as_bytes())
            })
            .map(|(_, value)| self.atoms.resolve(*value))
    }
    fn element_state(&self, node: NodeId) -> ElementState {
        self.hot
            .get(node.as_usize())
            .map_or(ElementState::EMPTY, |hot| hot.state)
    }
    fn inline_style(&self, node: NodeId) -> Option<&str> {
        let atom = self.cold_of(node.as_usize())?.inline_style?;
        Some(self.atoms.resolve(atom))
    }
    fn container_size(&self, node: NodeId) -> Option<(f32, f32)> {
        self.container_sizes
            .iter()
            .rev()
            .find(|(id, _, _)| *id == node)
            .map(|&(_, width, height)| (width, height))
    }
    fn is_quirks_mode(&self) -> bool {
        self.quirks_mode
    }
    fn resolve_url(&self, url: &str) -> Option<String> {
        let base = self.resolve_base.as_deref()?;
        Some(format!(
            "{}/{}",
            base.trim_end_matches('/'),
            url.trim_start_matches('/')
        ))
    }
    fn scan_presence_hashes(
        &self,
        scan: &mut crate::selectors::PresenceScan,
        states: &mut ElementState,
    ) -> bool {
        // Tags, ids and attribute names dedup through a stack bitset; atoms past
        // its 1024 slots re-insert, which is idempotent for the bloom filter.
        let hashes = self.atoms.ci_hashes();
        let mut seen = [0u64; SEEN_WORDS];
        let hot_all = self.hot.as_slice();
        let links_all = self.links.as_slice();
        // Depth-first order keeps the pending stack at tree depth, not tree width.
        let mut stack: InlineVec<NodeId, 64> = InlineVec::new();
        stack.push(self.root());
        while let Some(node) = stack.pop() {
            let index = node.as_usize();
            if let Some(hot) = hot_all.get(index).filter(|hot| hot.is_element()) {
                *states = states.union(hot.state);
                record_element_hashes(
                    hot,
                    self.class_slice(index),
                    self.attr_slice(index),
                    hashes,
                    &mut seen,
                    scan,
                );
            }
            if let Some(links) = links_all.get(index) {
                if let Some(sibling) = slot_node(links.next_sibling) {
                    stack.push(sibling);
                }
                if let Some(child) = slot_node(links.first_child) {
                    stack.push(child);
                }
            }
        }
        true
    }
    fn has_part(&self, node: NodeId, part: &str) -> bool {
        let Some(cold) = self.cold_of(node.as_usize()) else {
            return false;
        };
        cold.parts
            .iter()
            .any(|stored| self.atoms.resolve_bytes(*stored) == part.as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn element_fingerprint_hashes_classes() {
        let mut dom = TestDom::new();
        let a = dom.create_element("span");
        dom.set_attr(a, "class", "n");
        let b = dom.create_element("span");
        dom.set_attr(b, "class", "p");
        let c = dom.create_element("span");
        dom.set_attr(c, "class", "n");
        let d = dom.create_element("span");
        dom.set_attr(d, "class", "a bc");
        let e = dom.create_element("span");
        dom.set_attr(e, "class", "ab c");
        let fa = dom.element_fingerprint(a);
        assert_ne!(fa, dom.element_fingerprint(b));
        assert_eq!(fa, dom.element_fingerprint(c));
        assert_ne!(dom.element_fingerprint(d), dom.element_fingerprint(e));
    }

    #[test]
    fn set_attr_case_folding_overwrite_and_empty_values() {
        let mut dom = TestDom::new();
        let node = dom.create_element("div");
        dom.set_attr(node, "class", "a b");
        dom.set_attr(node, "ID", "root");
        dom.set_attr(node, "Data-Foo", "Bar");
        assert_eq!(dom.attr_value(node, "data-foo"), Some("Bar"));
        assert_eq!(dom.attr_value(node, "DATA-FOO"), Some("Bar"));
        assert_eq!(dom.attr_value(node, "class"), Some("a b"));
        assert_eq!(dom.id_str(node), Some("root"));
        dom.set_attr(node, "DATA-FOO", "");
        assert_eq!(dom.attr_value(node, "data-foo"), Some(""));
        let mut names = Vec::new();
        assert!(dom.for_each_attr_name(node, |name| names.push(name.to_owned())));
        assert_eq!(names, ["class", "id", "data-foo"]);
        dom.set_attr(node, "title", "");
        assert_eq!(dom.attr_value(node, "title"), Some(""));
        let text = dom.create_text("hi");
        dom.set_attr(text, "id", "ignored");
        assert_eq!(dom.attr_value(text, "id"), None);
    }

    #[test]
    fn flat_arenas_preserve_attrs_classes_text_and_style() {
        let mut dom = TestDom::new();
        let node = dom.create_element("div");
        dom.set_attr(node, "class", "a b c");
        dom.set_attr(node, "id", "root");
        dom.set_attr(node, "data-x", "1");
        dom.set_attr(node, "style", "color: red");
        dom.set_attr(node, "part", "p q");
        let text = dom.create_text("hello");
        dom.append_child(node, text);
        let mut classes = Vec::new();
        dom.for_each_class(node, &mut |class: &str| classes.push(class.to_owned()));
        assert_eq!(classes, ["a", "b", "c"]);
        assert!(dom.has_class(node, "b", false));
        let mut names = Vec::new();
        assert!(dom.for_each_attr_name(node, &mut |name: &str| names.push(name.to_owned())));
        assert_eq!(names, ["class", "id", "data-x", "style", "part"]);
        assert_eq!(dom.attr_value(node, "data-x"), Some("1"));
        assert_eq!(dom.inline_style(node), Some("color: red"));
        assert_eq!(dom.id_str(node), Some("root"));
        assert!(dom.has_part(node, "q"));
        assert!(!dom.is_empty_for_pseudo(node));
        dom.set_attr(node, "class", "only");
        let mut classes = Vec::new();
        dom.for_each_class(node, &mut |class: &str| classes.push(class.to_owned()));
        assert_eq!(classes, ["only"]);
        assert_eq!(dom.attr_value(node, "class"), Some("only"));
        assert_eq!(dom.attr_value(node, "data-x"), Some("1"));
        let empty_id = dom.create_element("span");
        dom.set_attr(empty_id, "id", "");
        assert_eq!(dom.id_str(empty_id), Some(""));
        let plain = dom.create_element("span");
        assert_eq!(dom.id_str(plain), None);
        assert!(std::mem::size_of::<NodeCold>() <= 40);
    }
}
