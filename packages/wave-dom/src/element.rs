// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Compact element storage and attribute helpers.

use std::cell::{Cell, OnceCell};
use std::mem::size_of;
use std::sync::OnceLock;

use markup5ever::{local_name, ns, LocalName, Namespace, Prefix};
use rustc_hash::FxHashMap;
use selectors::matching::ElementSelectorFlags;
use servo_arc::Arc;
use style::properties::PropertyDeclarationBlock;
use style::shared_lock::Locked;
use style::stylesheet_set::AuthorStylesheetSet;
use style::stylesheets::DocumentStyleSheet;
use style::stylist::CascadeData;
use style::values::AtomIdent;
use stylo_dom::ElementState;

use crate::names::{NameKey, NameTable};
use crate::text_buf::{more_than_eighth_spare, InternedStr, StringInterner, TextSpan};
use crate::NodeId;

/// Slot returned when the attribute pool cannot grow; readers treat it as empty.
pub(crate) const ATTR_SLOT_OVERFLOW: u32 = u32::MAX;

const _: () = assert!(size_of::<NamespaceId>() == 1);
const _: () = assert!(size_of::<AttrEntry>() == 8);
#[cfg(all(not(debug_assertions), target_pointer_width = "64"))]
const _: () = assert!(size_of::<ElementData>() <= 40);
#[cfg(target_pointer_width = "32")]
const _: () = assert!(size_of::<ElementData>() == 24);

/// Bits Wave ever sets on `ElementState`; the packed field maps exactly these into 21 bits.
const WAVE_STATE_MASK: u64 = ElementState::ACTIVE.bits()
    | ElementState::FOCUS.bits()
    | ElementState::HOVER.bits()
    | ElementState::ENABLED.bits()
    | ElementState::DISABLED.bits()
    | ElementState::CHECKED.bits()
    | ElementState::INDETERMINATE.bits()
    | ElementState::PLACEHOLDER_SHOWN.bits()
    | ElementState::URLTARGET.bits()
    | ElementState::VALID.bits()
    | ElementState::INVALID.bits()
    | ElementState::REQUIRED.bits()
    | ElementState::OPTIONAL_.bits()
    | ElementState::DEFINED.bits()
    | ElementState::VISITED.bits()
    | ElementState::UNVISITED.bits()
    | ElementState::READONLY.bits()
    | ElementState::READWRITE.bits()
    | ElementState::FOCUSRING.bits()
    | ElementState::FOCUS_WITHIN.bits()
    | ElementState::OPEN.bits();

const PACKED_STATE_SOURCE_MASK: u64 =
    0x1FF | (0x3 << 10) | (0x1F << 15) | (0x3 << 23) | (0x3 << 30) | (1 << 49);
const _: () = assert!(WAVE_STATE_MASK == PACKED_STATE_SOURCE_MASK);
const _: () = assert!(ElementSelectorFlags::all().bits() == 0xBFF);

const PACKED_STATE_BITS: u32 = 21;
const PACKED_STATE_MASK: u32 = (1 << PACKED_STATE_BITS) - 1;
const SELECTOR_FLAGS_SHIFT: u32 = PACKED_STATE_BITS;
const SELECTOR_FLAGS_MASK: u32 = 0x7FF;
const COUNT_OVERFLOW: u8 = u8::MAX;

#[inline]
fn pack_state(state: ElementState) -> u32 {
    let bits = state.bits();
    ((bits & 0x1FF) as u32)
        | ((((bits >> 10) & 0x3) as u32) << 9)
        | ((((bits >> 15) & 0x1F) as u32) << 11)
        | ((((bits >> 23) & 0x3) as u32) << 16)
        | ((((bits >> 30) & 0x3) as u32) << 18)
        | ((((bits >> 49) & 0x1) as u32) << 20)
}

#[inline]
fn unpack_state(packed: u32) -> ElementState {
    let bits = (packed & 0x1FF) as u64
        | ((((packed >> 9) & 0x3) as u64) << 10)
        | ((((packed >> 11) & 0x1F) as u64) << 15)
        | ((((packed >> 16) & 0x3) as u64) << 23)
        | ((((packed >> 18) & 0x3) as u64) << 30)
        | ((((packed >> 20) & 0x1) as u64) << 49);
    ElementState::from_bits_truncate(bits)
}

#[inline]
fn pack_selector_flags(flags: ElementSelectorFlags) -> u32 {
    let bits = flags.bits() as u32;
    (bits & 0x3FF) | (((bits >> 11) & 1) << 10)
}

#[inline]
fn unpack_selector_flags(packed: u32) -> ElementSelectorFlags {
    let bits = (packed & 0x3FF) | (((packed >> 10) & 1) << 11);
    ElementSelectorFlags::from_bits_truncate(bits as usize)
}

/// Attribute-name fast flags maintained on [`ElementData::flags`].
pub const EL_HAS_STYLE_ATTR: u8 = 1 << 0;
pub const EL_HAS_PRES_HINTS: u8 = 1 << 1;
pub const EL_HAS_PART: u8 = 1 << 2;
pub const EL_HAS_EXPORTPARTS: u8 = 1 << 3;
pub const EL_IS_LINK: u8 = 1 << 4;
pub const EL_HAS_ID: u8 = 1 << 5;
pub const EL_HAS_STYLESHEET: u8 = 1 << 6;
pub const EL_CONTENTEDITABLE: u8 = 1 << 7;

/// Compact element and attribute namespace identifier.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[repr(u8)]
pub enum NamespaceId {
    Html = 0,
    Svg = 1,
    MathMl = 2,
    XLink = 3,
    Xml = 4,
    Xmlns = 5,
    None = 6,
    Custom = 7,
}

impl NamespaceId {
    /// The namespace with the number `bits`, as `NamespaceId as u8` gives it.
    #[inline]
    pub(crate) fn from_bits(bits: u8) -> Self {
        match bits {
            0 => Self::Html,
            1 => Self::Svg,
            2 => Self::MathMl,
            3 => Self::XLink,
            4 => Self::Xml,
            5 => Self::Xmlns,
            6 => Self::None,
            _ => Self::Custom,
        }
    }

    /// Map a `markup5ever` namespace atom to its compact id.
    pub fn from_markup5ever(namespace: &Namespace) -> Self {
        if *namespace == ns!(html) {
            return Self::Html;
        }
        if *namespace == ns!(svg) {
            return Self::Svg;
        }
        if *namespace == ns!(mathml) {
            return Self::MathMl;
        }
        if *namespace == ns!(xlink) {
            return Self::XLink;
        }
        if *namespace == ns!(xml) {
            return Self::Xml;
        }
        if *namespace == ns!(xmlns) {
            return Self::Xmlns;
        }
        if namespace.is_empty() {
            return Self::None;
        }
        Self::Custom
    }

    /// Convert this id back to a `markup5ever` namespace atom.
    pub fn to_markup5ever(self) -> Namespace {
        match self {
            Self::Html => ns!(html),
            Self::Svg => ns!(svg),
            Self::MathMl => ns!(mathml),
            Self::XLink => ns!(xlink),
            Self::Xml => ns!(xml),
            Self::Xmlns => ns!(xmlns),
            Self::None => ns!(),
            Self::Custom => ns!(),
        }
    }

    /// Whether this is the HTML namespace.
    pub const fn is_html(self) -> bool {
        matches!(self, Self::Html)
    }

    /// Whether this is the SVG namespace.
    pub const fn is_svg(self) -> bool {
        matches!(self, Self::Svg)
    }

    /// Whether this is an XML custom namespace preserved on the document.
    pub const fn is_custom(self) -> bool {
        matches!(self, Self::Custom)
    }
}

/// Attribute name parts shared by lookup keys.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct AttrName {
    pub local: LocalName,
    pub ns: NamespaceId,
    pub prefix: Option<Prefix>,
}

impl AttrName {
    /// Build an attribute name from its parts.
    pub fn new(local: LocalName, ns: NamespaceId, prefix: Option<Prefix>) -> Self {
        Self { local, ns, prefix }
    }
}

pub(crate) struct AttrSpec<'a> {
    pub local: LocalName,
    pub ns: NamespaceId,
    pub prefix: Option<Prefix>,
    pub custom_ns: Option<&'a Namespace>,
}

/// Stored attribute entry whose value lives in the document interner.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AttrEntry {
    pub name: NameKey,
    pub value: InternedStr,
}

/// Longest class text the interner deduplicates, so a shared range is found by its id again.
/// Longer texts get a fresh id each time and would only add entries that never hit.
const SHARED_CLASS_MAX_BYTES: usize = 32;
/// A shared class range is packed as `start << 8 | len`, so both parts have to fit in it.
const SHARED_CLASS_MAX_LEN: usize = 0xFF;
const SHARED_CLASS_MAX_START: u32 = 1 << 24;

/// Flat per-document storage for element attributes, prefixes, and class tokens.
#[derive(Debug, Default)]
pub struct AttrPool {
    /// The names of the elements and attributes of this document.
    pub names: crate::names::NameTable,
    pub(crate) attrs: Vec<AttrEntry>,
    pub(crate) classes: Vec<AtomIdent>,
    /// Token range of a class text that several elements share, keyed by its interned value.
    class_lists: FxHashMap<InternedStr, u32>,
    pub(crate) prefixes: FxHashMap<u32, Prefix>,
    pub(crate) custom_ns: Option<Box<FxHashMap<u32, Namespace>>>,
    /// Bytes added to this pool and to the string pool since `kept_bytes` was measured. Writes
    /// never free anything, so these two decide when a compaction is due.
    pub(crate) added_bytes: usize,
    pub(crate) kept_bytes: usize,
}

impl AttrPool {
    /// Create an empty flat attribute and class pool.
    pub fn new() -> Self {
        Self::default()
    }

    /// Return the attribute slice for `el`.
    pub fn attrs(&self, el: &ElementData) -> &[AttrEntry] {
        let start = el.attr_start as usize;
        let Some(end) = start.checked_add(el.attr_len() as usize) else {
            return &[];
        };
        if end > self.attrs.len() {
            return &[];
        }
        &self.attrs[start..end]
    }

    /// Return the tag name of `el` from this pool's name table.
    #[inline]
    pub fn tag_name(&self, el: &ElementData) -> &LocalName {
        self.names.name(el.name)
    }

    /// Return the optional XML prefix for attribute slot `slot`.
    pub fn prefix(&self, slot: u32) -> Option<&Prefix> {
        self.prefixes.get(&slot)
    }

    /// Return the parsed class-token slice for `el`.
    pub fn classes(&self, el: &ElementData) -> &[AtomIdent] {
        let start = el.class_start as usize;
        let Some(end) = start.checked_add(el.class_len() as usize) else {
            return &[];
        };
        if end > self.classes.len() {
            return &[];
        }
        &self.classes[start..end]
    }

    /// Return the exact custom XML namespace for attribute slot `slot`.
    pub fn custom_attr_ns(&self, slot: u32) -> Option<&Namespace> {
        self.custom_ns.as_deref().and_then(|map| map.get(&slot))
    }

    pub(crate) fn set_custom_attr_ns(&mut self, slot: u32, namespace: Namespace) {
        self.custom_ns
            .get_or_insert_with(|| Box::new(FxHashMap::default()))
            .insert(slot, namespace);
    }

    fn remove_custom_attr_ns(&mut self, slot: u32) {
        if let Some(map) = self.custom_ns.as_deref_mut() {
            map.remove(&slot);
        }
    }

    /// Give back spare pool capacity after a parse when more than an eighth is unused.
    pub(crate) fn shrink_to_fit(&mut self) {
        if more_than_eighth_spare(self.attrs.capacity(), self.attrs.len()) {
            self.attrs.shrink_to_fit();
        }
        if more_than_eighth_spare(self.classes.capacity(), self.classes.len()) {
            self.classes.shrink_to_fit();
        }
        if more_than_eighth_spare(self.class_lists.capacity(), self.class_lists.len()) {
            self.class_lists.shrink_to_fit();
        }
        if more_than_eighth_spare(self.prefixes.capacity(), self.prefixes.len()) {
            self.prefixes.shrink_to_fit();
        }
        if let Some(map) = self.custom_ns.as_deref_mut() {
            if more_than_eighth_spare(map.capacity(), map.len()) {
                map.shrink_to_fit();
            }
        }
    }

    /// Drop all pooled entries.
    pub fn clear(&mut self) {
        self.attrs.clear();
        self.classes.clear();
        self.class_lists.clear();
        self.prefixes.clear();
        if let Some(map) = self.custom_ns.as_deref_mut() {
            map.clear();
        }
        self.added_bytes = 0;
        self.kept_bytes = 0;
    }

    /// Push a freshly parsed attribute entry at the pool tail.
    pub(crate) fn push_attr(&mut self, entry: AttrEntry, prefix: Option<Prefix>) -> u32 {
        let Ok(slot) = u32::try_from(self.attrs.len()) else {
            return ATTR_SLOT_OVERFLOW;
        };
        self.attrs.push(entry);
        self.added_bytes += size_of::<AttrEntry>();
        if let Some(p) = prefix {
            self.prefixes.insert(slot, p);
        }
        slot
    }

    fn push_classes(&mut self, el: &mut ElementData, interned: InternedStr, value: &str) {
        // Equal class texts share one token range, so only the first element splits the text
        // and interns its tokens. Ranges are never rewritten, so sharing needs no copies.
        let shareable = value.len() <= SHARED_CLASS_MAX_BYTES && interned != InternedStr::EMPTY;
        if shareable {
            if let Some(&packed) = self.class_lists.get(&interned) {
                el.class_start = packed >> 8;
                el.set_class_len(packed & 0xFF);
                return;
            }
        }
        let Ok(start) = u32::try_from(self.classes.len()) else {
            el.class_start = 0;
            el.set_class_len(0);
            return;
        };
        for part in value.split_ascii_whitespace() {
            self.classes.push(AtomIdent::from(part));
        }
        let len = self.classes.len() - start as usize;
        self.added_bytes += len * size_of::<AtomIdent>();
        el.class_start = start;
        el.set_class_len(u32::try_from(len).unwrap_or(u32::MAX));
        if shareable && len < SHARED_CLASS_MAX_LEN && start < SHARED_CLASS_MAX_START {
            self.class_lists.insert(interned, (start << 8) | len as u32);
            self.added_bytes += size_of::<InternedStr>() + size_of::<u32>();
        }
    }

    fn store_value(
        &mut self,
        interner: &mut StringInterner,
        value: &str,
        is_id: bool,
    ) -> InternedStr {
        let stored = interner.len();
        let interned = if is_id {
            interner.push_unindexed(value)
        } else {
            interner.intern_attr_value(value)
        };
        if interner.len() > stored {
            self.added_bytes += value.len() + size_of::<TextSpan>();
        }
        interned
    }
}

/// Image resource state kept for replaced elements.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ImageResourceState {
    /// Shared with whoever else names the image, as a `data:` URL is as long as its image.
    /// Pages use the same one in many elements.
    pub src: std::sync::Arc<str>,
    /// Natural size in CSS pixels, so after the density of the chosen source.
    pub natural_width: f32,
    pub natural_height: f32,
    pub loaded: bool,
    pub dims_only: bool,
    pub request_id: u32,
    pub failed: bool,
}

/// The natural size of an SVG, which is all that its box depends on.
/// Whoever draws it keeps the picture.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SvgSnapshot {
    pub natural_width: Option<f32>,
    pub natural_height: Option<f32>,
    pub aspect_ratio: Option<f32>,
}

/// Form control state kept for replaced form elements.
#[derive(Clone, Debug, PartialEq)]
pub enum FormControlState {
    TextInput {
        value: String,
        placeholder: String,
        size: u32,
        is_password: bool,
        selection: (usize, usize),
        value_dirty: bool,
    },
    TextArea {
        value: String,
        placeholder: String,
        rows: u32,
        cols: u32,
        selection: (usize, usize),
        value_dirty: bool,
    },
    Checkbox {
        checked: bool,
        indeterminate: bool,
    },
    Radio {
        checked: bool,
    },
    Range {
        value: f64,
        min: f64,
        max: f64,
        step: f64,
    },
    Select {
        selected_index: Option<usize>,
        label: String,
    },
    Button {
        label: String,
    },
}

/// What the offset of the caret in a text field leaves open. It holds for that offset only, so a
/// caret that something else has moved starts over.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CaretHint {
    /// The caret is behind the line that wraps at its offset. Without this it is at the start of
    /// the next line, which has the same offset.
    pub ends_line: bool,
    /// Where the first of several moves up or down started. A short line on the way must not pull
    /// the caret to the left for good.
    pub goal_x: Option<f32>,
}

/// Cold replaced-element payload stored out of line.
#[derive(Clone, Debug)]
pub enum ReplacedData {
    Image(ImageResourceState),
    Svg(Box<SvgSnapshot>),
    Canvas {
        canvas_id: u32,
        width: u32,
        height: u32,
    },
    Iframe {
        width: u32,
        height: u32,
    },
    FormControl(FormControlState),
}

/// Shadow root mode matching the DOM API.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ShadowRootMode {
    Open,
    Closed,
}

/// What a declarative template declares besides the mode. The page sees these on the root
/// and in getHTML, after the parser has already dropped the template that carried them.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ShadowRootOptions {
    pub delegates_focus: bool,
    pub serializable: bool,
    pub clonable: bool,
}

/// Metadata stored for a shadow root node.
pub struct ShadowRootData {
    pub host: NodeId,
    pub mode: ShadowRootMode,
    pub options: ShadowRootOptions,
    pub slot_assignment_dirty: bool,
    pub author_styles_dirty: bool,
    pub cascade_data: Box<CascadeData>,
    pub author_stylesheets: Box<AuthorStylesheetSet<DocumentStyleSheet>>,
    pub sheet_owners: Vec<(Option<NodeId>, DocumentStyleSheet)>,
    /// How selectors matched the children of the root by their position.
    pub selector_flags: Cell<ElementSelectorFlags>,
}

impl ShadowRootData {
    /// Create shadow root data for `host` with the given mode.
    pub fn new(host: NodeId, mode: ShadowRootMode) -> Self {
        Self {
            host,
            mode,
            options: ShadowRootOptions::default(),
            slot_assignment_dirty: true,
            author_styles_dirty: true,
            cascade_data: Box::new(CascadeData::new()),
            author_stylesheets: Box::new(AuthorStylesheetSet::new()),
            sheet_owners: Vec::new(),
            selector_flags: Cell::new(ElementSelectorFlags::empty()),
        }
    }
}

/// Cold per-element payload allocated only for elements with rare features.
#[derive(Default)]
pub struct RareElementData {
    pub prefix: Option<Prefix>,
    pub custom_ns: Option<Namespace>,
    pub inline_style: Option<Arc<Locked<PropertyDeclarationBlock>>>,
    pub shadow_root: Option<NodeId>,
    pub template_contents: Option<NodeId>,
    pub before_pseudo: Option<NodeId>,
    pub after_pseudo: Option<NodeId>,
    pub marker_pseudo: Option<NodeId>,
    pub replaced: Option<Box<ReplacedData>>,
    pub selected_option: Option<NodeId>,
    pub is_value: Option<Box<str>>,
    pub select_has_selection: bool,
    pub may_have_animations: Cell<bool>,
    pub extra_state: u64,
    pub attr_len_overflow: u32,
    pub class_len_overflow: u32,
}

/// Compact element data backed by [`AttrPool`] and cold [`RareElementData`].
pub struct ElementData {
    pub name: crate::names::NameKey,
    state_flags: Cell<u32>,
    pub rare: OnceCell<Box<RareElementData>>,
    pub attr_start: u32,
    pub class_start: u32,
    attr_len: u8,
    class_len: u8,
    pub flags: u8,
}

impl Default for ElementData {
    fn default() -> Self {
        // Vacant arena slots hold this value; `get` never hands one out.
        static VACANT_NAME: OnceLock<NameKey> = OnceLock::new();
        let name = *VACANT_NAME.get_or_init(|| {
            let mut table = NameTable::default();
            table.key(&LocalName::from(""), NamespaceId::Html)
        });
        Self::new(name, None)
    }
}

impl ElementData {
    /// Create element data with no attributes or cached state.
    pub fn new(name: crate::names::NameKey, prefix: Option<Prefix>) -> Self {
        let rare = OnceCell::new();
        if let Some(p) = prefix {
            let _ = rare.set(Box::new(RareElementData {
                prefix: Some(p),
                ..RareElementData::default()
            }));
        }
        Self {
            name,
            state_flags: Cell::new(0),
            rare,
            attr_start: 0,
            class_start: 0,
            attr_len: 0,
            class_len: 0,
            flags: 0,
        }
    }

    /// The namespace of this element, which its name key carries.
    #[inline]
    pub fn ns(&self) -> NamespaceId {
        self.name.ns()
    }

    /// Element state bits Wave tracks, plus any extra bits kept in rare data.
    #[inline]
    pub fn state(&self) -> ElementState {
        let mut state = unpack_state(self.state_flags.get() & PACKED_STATE_MASK);
        if let Some(rare) = self.rare() {
            if rare.extra_state != 0 {
                state.insert(ElementState::from_bits_truncate(rare.extra_state));
            }
        }
        state
    }

    /// Replace the element state, keeping bits outside [`WAVE_STATE_MASK`] in rare data.
    pub(crate) fn set_state(&mut self, state: ElementState) {
        let state_flags = self.state_flags.get();
        let packed = pack_state(state);
        self.state_flags
            .set((state_flags & !PACKED_STATE_MASK) | packed);
        let extra = state.bits() & !WAVE_STATE_MASK;
        if extra != 0 {
            self.ensure_rare().extra_state = extra;
        } else if let Some(rare) = self.rare.get_mut().map(|rare| &mut **rare) {
            rare.extra_state = 0;
        }
    }

    #[inline]
    pub fn attr_len(&self) -> u32 {
        if self.attr_len == COUNT_OVERFLOW {
            self.rare()
                .map_or(u32::from(COUNT_OVERFLOW), |rare| rare.attr_len_overflow)
        } else {
            u32::from(self.attr_len)
        }
    }

    pub(crate) fn set_attr_len(&mut self, len: u32) {
        if len >= u32::from(COUNT_OVERFLOW) {
            self.attr_len = COUNT_OVERFLOW;
            self.ensure_rare().attr_len_overflow = len;
        } else {
            self.attr_len = len as u8;
            if let Some(rare) = self.rare.get_mut().map(|rare| &mut **rare) {
                rare.attr_len_overflow = 0;
            }
        }
    }

    #[inline]
    pub fn class_len(&self) -> u32 {
        if self.class_len == COUNT_OVERFLOW {
            self.rare()
                .map_or(u32::from(COUNT_OVERFLOW), |rare| rare.class_len_overflow)
        } else {
            u32::from(self.class_len)
        }
    }

    pub(crate) fn set_class_len(&mut self, len: u32) {
        if len >= u32::from(COUNT_OVERFLOW) {
            self.class_len = COUNT_OVERFLOW;
            self.ensure_rare().class_len_overflow = len;
        } else {
            self.class_len = len as u8;
            if let Some(rare) = self.rare.get_mut().map(|rare| &mut **rare) {
                rare.class_len_overflow = 0;
            }
        }
    }

    /// Borrow the cold [`RareElementData`] box when allocated.
    #[inline]
    pub fn rare(&self) -> Option<&RareElementData> {
        self.rare.get().map(|rare| &**rare)
    }

    /// Return or allocate the cold [`RareElementData`] box.
    pub fn ensure_rare(&mut self) -> &mut RareElementData {
        if self.rare.get().is_none() {
            let _ = self.rare.set(Box::new(RareElementData::default()));
        }
        self.rare
            .get_mut()
            .map(|rare| &mut **rare)
            .expect("rare element data")
    }

    /// Return the optional namespace prefix of this element.
    pub fn prefix(&self) -> Option<&Prefix> {
        self.rare().and_then(|r| r.prefix.as_ref())
    }

    /// Return the exact custom XML namespace of this element, if any.
    pub fn custom_namespace(&self) -> Option<&Namespace> {
        self.rare().and_then(|r| r.custom_ns.as_ref())
    }

    /// The custom element name that a script created this built-in element with, if any. It is no
    /// attribute, though markup shows it as one.
    pub fn is_value(&self) -> Option<&str> {
        self.rare().and_then(|r| r.is_value.as_deref())
    }

    /// Return the parsed inline `style=""` declaration block, if any.
    pub fn inline_style(&self) -> Option<&Arc<Locked<PropertyDeclarationBlock>>> {
        self.rare().and_then(|r| r.inline_style.as_ref())
    }

    /// Set or clear the parsed inline `style=""` declaration block.
    pub fn set_inline_style(&mut self, style: Option<Arc<Locked<PropertyDeclarationBlock>>>) {
        if style.is_some() || self.rare.get().is_some() {
            self.ensure_rare().inline_style = style;
        }
    }

    /// Return the attached shadow root node id, if any.
    pub fn shadow_root(&self) -> Option<NodeId> {
        self.rare().and_then(|r| r.shadow_root)
    }

    /// Return the `<template>` contents fragment node id, if any.
    pub fn template_contents(&self) -> Option<NodeId> {
        self.rare().and_then(|r| r.template_contents)
    }

    /// Return cold replaced-element metadata, if any.
    pub fn replaced(&self) -> Option<&ReplacedData> {
        self.rare().and_then(|r| r.replaced.as_deref())
    }

    /// Whether this element may have CSS animations or transitions.
    pub fn may_have_animations(&self) -> bool {
        self.rare()
            .is_some_and(|rare| rare.may_have_animations.get())
    }

    /// Record that this element may have CSS animations or transitions.
    pub fn set_may_have_animations(&self) {
        if !self.may_have_animations() {
            self.rare
                .get_or_init(|| Box::new(RareElementData::default()))
                .may_have_animations
                .set(true);
        }
    }

    /// Clear the may-have-animations flag after its last animation set is removed.
    pub fn clear_may_have_animations(&self) {
        if let Some(rare) = self.rare() {
            rare.may_have_animations.set(false);
        }
    }

    /// Return the selector flags Stylo deposited on this element.
    #[inline]
    pub fn selector_flags(&self) -> ElementSelectorFlags {
        unpack_selector_flags(
            (self.state_flags.get() >> SELECTOR_FLAGS_SHIFT) & SELECTOR_FLAGS_MASK,
        )
    }

    /// OR selector flags into this element's stored set.
    pub fn or_selector_flags(&self, flags: ElementSelectorFlags) {
        if flags.is_empty() {
            return;
        }
        let packed = pack_selector_flags(flags);
        let state_flags = self.state_flags.get();
        let current = (state_flags >> SELECTOR_FLAGS_SHIFT) & SELECTOR_FLAGS_MASK;
        self.state_flags
            .set((state_flags & PACKED_STATE_MASK) | ((current | packed) << SELECTOR_FLAGS_SHIFT));
    }

    /// Return attributes from `pool`.
    pub fn attrs<'a>(&self, pool: &'a AttrPool) -> &'a [AttrEntry] {
        pool.attrs(self)
    }

    /// Return cached class atoms from `pool`.
    pub fn classes<'a>(&self, pool: &'a AttrPool) -> &'a [AtomIdent] {
        pool.classes(self)
    }

    /// The interned `id` attribute value. The flag spares elements without one the search.
    #[inline]
    pub(crate) fn id_value(&self, pool: &AttrPool) -> Option<InternedStr> {
        if self.flags & EL_HAS_ID == 0 {
            return None;
        }
        let mut attrs = pool.attrs(self).iter();
        attrs
            .find(|attr| is_id_attr(pool.names.name(attr.name), attr.name.ns()))
            .map(|attr| attr.value)
    }

    /// Return the non-empty `id` attribute value resolved through `strings`.
    #[inline]
    pub fn id_str<'a>(&self, pool: &'a AttrPool, strings: &'a StringInterner) -> Option<&'a str> {
        let id = self.id_value(pool)?;
        let text = strings.get(id);
        (!text.is_empty()).then_some(text)
    }

    /// Insert or replace an attribute value, syncing cached `id` and `class`.
    pub fn set_attr(
        &mut self,
        pool: &mut AttrPool,
        interner: &mut StringInterner,
        local: LocalName,
        ns: NamespaceId,
        prefix: Option<Prefix>,
        value: &str,
    ) {
        self.set_attr_with_spec(
            pool,
            interner,
            AttrSpec {
                local,
                ns,
                prefix,
                custom_ns: None,
            },
            value,
        );
    }

    /// Insert or replace an attribute value, distinguishing custom XML namespaces.
    pub(crate) fn set_attr_with_spec(
        &mut self,
        pool: &mut AttrPool,
        interner: &mut StringInterner,
        spec: AttrSpec<'_>,
        value: &str,
    ) {
        let AttrSpec {
            local,
            ns,
            prefix,
            custom_ns,
        } = spec;
        let affects_id = is_id_attr(&local, ns);
        let affects_class = is_class_attr(&local, ns);
        let flag = attr_flag(&local, ns);
        let sets_link = is_link_href(&local, ns) && is_link_element(pool.tag_name(self), self.ns());
        let key = pool.names.key(&local, ns);
        let start = self.attr_start as usize;
        let len = self.attr_len() as usize;
        let found = (0..len).find(|&rel| {
            let attr = &pool.attrs[start + rel];
            if attr.name != key {
                return false;
            }
            ns != NamespaceId::Custom || pool.custom_attr_ns((start + rel) as u32) == custom_ns
        });
        // Scripts often write the value that is already there. The caller still treats that as a
        // write, but storing the same text or class list again would only leave the old one dead.
        let unchanged = found
            .map(|rel| pool.attrs[start + rel].value)
            .filter(|&current| interner.get(current) == value);
        let interned = unchanged.unwrap_or_else(|| pool.store_value(interner, value, affects_id));
        if let Some(rel) = found {
            let slot = (start + rel) as u32;
            let old = std::mem::replace(&mut pool.attrs[start + rel].value, interned);
            if old != interned {
                interner.forget_deferred(old);
            }
            match prefix {
                Some(p) => {
                    pool.prefixes.insert(slot, p);
                }
                None => {
                    pool.prefixes.remove(&slot);
                }
            }
            if ns == NamespaceId::Custom {
                if let Some(namespace) = custom_ns {
                    pool.set_custom_attr_ns(slot, namespace.clone());
                }
            } else {
                pool.remove_custom_attr_ns(slot);
            }
        } else {
            let slot = self.append_attr_to_pool(
                pool,
                AttrEntry {
                    name: key,
                    value: interned,
                },
                prefix,
            );
            if ns == NamespaceId::Custom {
                if let Some(namespace) = custom_ns {
                    pool.set_custom_attr_ns(slot, namespace.clone());
                }
            }
        }
        self.flags |= flag;
        if sets_link {
            self.flags |= EL_IS_LINK;
        }
        if affects_id {
            if value.is_empty() {
                self.flags &= !EL_HAS_ID;
            } else {
                self.flags |= EL_HAS_ID;
            }
        } else if affects_class && unchanged.is_none() {
            pool.push_classes(self, interned, value);
        }
    }

    /// Append a guaranteed-unique parsed attribute while the pool tail belongs to `self`.
    pub(crate) fn push_fresh_attr(
        &mut self,
        pool: &mut AttrPool,
        interner: &mut StringInterner,
        local: LocalName,
        ns: NamespaceId,
        prefix: Option<Prefix>,
        value: &str,
    ) -> u32 {
        let affects_id = is_id_attr(&local, ns);
        let affects_class = is_class_attr(&local, ns);
        let flag = attr_flag(&local, ns);
        let sets_link = is_link_href(&local, ns) && is_link_element(pool.tag_name(self), self.ns());
        let interned = pool.store_value(interner, value, affects_id);
        // Consecutive attributes often repeat the previous name, which saves the table lookup.
        let previous = pool.attrs.last().copied();
        let reused =
            previous.filter(|prev| prev.name.ns() == ns && pool.names.name(prev.name) == &local);
        let name = match reused {
            Some(prev) => prev.name,
            None => pool.names.key(&local, ns),
        };
        if self.attr_len() == 0 {
            self.attr_start = u32::try_from(pool.attrs.len()).unwrap_or(ATTR_SLOT_OVERFLOW);
        }
        let slot = pool.push_attr(
            AttrEntry {
                name,
                value: interned,
            },
            prefix,
        );
        if slot == ATTR_SLOT_OVERFLOW {
            return slot;
        }
        self.set_attr_len(self.attr_len().saturating_add(1));
        self.flags |= flag;
        if sets_link {
            self.flags |= EL_IS_LINK;
        }
        if affects_id && !value.is_empty() {
            self.flags |= EL_HAS_ID;
        } else if affects_class && self.class_len() == 0 {
            pool.push_classes(self, interned, value);
        }
        slot
    }

    fn append_attr_to_pool(
        &mut self,
        pool: &mut AttrPool,
        entry: AttrEntry,
        prefix: Option<Prefix>,
    ) -> u32 {
        let start = self.attr_start as usize;
        let len = self.attr_len() as usize;
        if len == 0 {
            let slot = pool.push_attr(entry, prefix);
            if slot == ATTR_SLOT_OVERFLOW {
                return slot;
            }
            self.attr_start = slot;
            self.set_attr_len(1);
            return slot;
        }
        if start + len == pool.attrs.len() {
            let slot = pool.push_attr(entry, prefix);
            if slot == ATTR_SLOT_OVERFLOW {
                return slot;
            }
            self.set_attr_len(self.attr_len().saturating_add(1));
            return slot;
        }
        // Relocate the small slice to the pool tail when a mutator appends later.
        let Ok(new_start) = u32::try_from(pool.attrs.len()) else {
            return ATTR_SLOT_OVERFLOW;
        };
        if pool.attrs.len().saturating_add(len + 1) > u32::MAX as usize {
            return ATTR_SLOT_OVERFLOW;
        }
        for offset in 0..len {
            let old_slot = (start + offset) as u32;
            let cloned = pool.attrs[start + offset].clone();
            let old_prefix = pool.prefixes.remove(&old_slot);
            let old_custom = pool.custom_attr_ns(old_slot).cloned();
            pool.remove_custom_attr_ns(old_slot);
            let new_slot = pool.push_attr(cloned, old_prefix);
            if let Some(namespace) = old_custom {
                pool.set_custom_attr_ns(new_slot, namespace);
            }
        }
        let slot = pool.push_attr(entry, prefix);
        if slot == ATTR_SLOT_OVERFLOW {
            return slot;
        }
        self.attr_start = new_start;
        self.set_attr_len(self.attr_len().saturating_add(1));
        slot
    }

    /// Remove the attribute matching `local` and `ns`.
    pub fn remove_attr(&mut self, pool: &mut AttrPool, local: &LocalName, ns: NamespaceId) -> bool {
        self.remove_attr_inner(pool, local, ns, None, false)
    }

    /// Remove an attribute matching `local`, `ns` and exact custom namespace.
    pub fn remove_attr_with_custom_ns(
        &mut self,
        pool: &mut AttrPool,
        local: &LocalName,
        ns: NamespaceId,
        custom_ns: Option<&Namespace>,
    ) -> bool {
        self.remove_attr_inner(pool, local, ns, custom_ns, true)
    }

    fn remove_attr_inner(
        &mut self,
        pool: &mut AttrPool,
        local: &LocalName,
        ns: NamespaceId,
        custom_ns: Option<&Namespace>,
        exact_custom: bool,
    ) -> bool {
        let affects_id = is_id_attr(local, ns);
        let affects_class = is_class_attr(local, ns);
        let removed_flag = attr_flag(local, ns);
        let start = self.attr_start as usize;
        let len = self.attr_len() as usize;
        let rel = (0..len).find(|&rel| {
            let slot = (start + rel) as u32;
            let attr = &pool.attrs[start + rel];
            if pool.names.name(attr.name) != local || attr.name.ns() != ns {
                return false;
            }
            !exact_custom || ns != NamespaceId::Custom || pool.custom_attr_ns(slot) == custom_ns
        });
        let Some(rel) = rel else {
            return false;
        };
        let last = len - 1;
        pool.prefixes.remove(&((start + rel) as u32));
        pool.remove_custom_attr_ns((start + rel) as u32);
        if rel != last {
            let last_slot = (start + last) as u32;
            pool.attrs.swap(start + rel, start + last);
            if let Some(p) = pool.prefixes.remove(&last_slot) {
                pool.prefixes.insert((start + rel) as u32, p);
            }
            let last_custom = pool.custom_attr_ns(last_slot).cloned();
            pool.remove_custom_attr_ns(last_slot);
            if let Some(namespace) = last_custom {
                pool.set_custom_attr_ns((start + rel) as u32, namespace);
            }
        }
        self.set_attr_len(self.attr_len().saturating_sub(1));
        if removed_flag & EL_HAS_PRES_HINTS != 0 {
            let any_hint = pool.attrs(self).iter().any(|attr| {
                is_presentational_hint_attr(pool.names.name(attr.name), attr.name.ns())
            });
            if any_hint {
                self.flags |= EL_HAS_PRES_HINTS;
            } else {
                self.flags &= !EL_HAS_PRES_HINTS;
            }
        }
        let single_flag = removed_flag & !EL_HAS_PRES_HINTS;
        if single_flag != 0 {
            let still_present = pool
                .attrs(self)
                .iter()
                .any(|attr| pool.names.name(attr.name) == local && attr.name.ns() == ns);
            if still_present {
                self.flags |= single_flag;
            } else {
                self.flags &= !single_flag;
            }
        }
        if is_link_href(local, ns) && is_link_element(pool.tag_name(self), self.ns()) {
            let still_present = pool
                .attrs(self)
                .iter()
                .any(|attr| is_link_href(pool.names.name(attr.name), attr.name.ns()));
            if still_present {
                self.flags |= EL_IS_LINK;
            } else {
                self.flags &= !EL_IS_LINK;
            }
        }
        if affects_id {
            if self.id_value(pool).is_none() {
                self.flags &= !EL_HAS_ID;
            }
        }
        if affects_class {
            self.set_class_len(0);
        }
        true
    }

    /// Look up a no-namespace attribute value.
    pub fn attr<'a>(
        &self,
        pool: &AttrPool,
        interner: &'a StringInterner,
        local: &LocalName,
    ) -> Option<&'a str> {
        self.attr_ns(pool, interner, local, NamespaceId::None)
    }

    /// Look up an attribute value in `ns`.
    #[inline]
    pub fn attr_ns<'a>(
        &self,
        pool: &AttrPool,
        interner: &'a StringInterner,
        local: &LocalName,
        ns: NamespaceId,
    ) -> Option<&'a str> {
        pool.attrs(self)
            .iter()
            .find(|attr| pool.names.name(attr.name) == local && attr.name.ns() == ns)
            .map(|attr| interner.get(attr.value))
    }

    /// Interned value of the attribute matching `local` and `ns`.
    pub(crate) fn attr_interned(
        &self,
        pool: &AttrPool,
        local: &LocalName,
        ns: NamespaceId,
    ) -> Option<InternedStr> {
        pool.attrs(self)
            .iter()
            .find(|attr| pool.names.name(attr.name) == local && attr.name.ns() == ns)
            .map(|attr| attr.value)
    }

    /// Whether a no-namespace attribute named `local` exists.
    pub fn has_attr(&self, pool: &AttrPool, local: &LocalName) -> bool {
        pool.attrs(self)
            .iter()
            .any(|attr| pool.names.name(attr.name) == local && attr.name.ns() == NamespaceId::None)
    }
}

pub(crate) fn is_id_attr(local: &LocalName, ns: NamespaceId) -> bool {
    ns == NamespaceId::None && local == &local_name!("id")
}

fn is_link_element(local_name: &LocalName, ns: NamespaceId) -> bool {
    (ns.is_html() && matches!(&**local_name, "a" | "area" | "link"))
        || (ns.is_svg() && &**local_name == "a")
}

fn is_link_href(local: &LocalName, ns: NamespaceId) -> bool {
    ns == NamespaceId::None && local == &local_name!("href")
}

fn is_class_attr(local: &LocalName, ns: NamespaceId) -> bool {
    ns == NamespaceId::None && local == &local_name!("class")
}

/// Whether `local`/`ns` can produce presentational hints.
/// `bordercolor`, `leftmargin` and `topmargin` are not in web_atoms, so they compare as text.
pub(crate) fn is_presentational_hint_attr(local: &LocalName, ns: NamespaceId) -> bool {
    if ns != NamespaceId::None {
        return false;
    }
    local == &local_name!("display")
        || local == &local_name!("width")
        || local == &local_name!("height")
        || local == &local_name!("bgcolor")
        || local == &local_name!("align")
        || local == &local_name!("valign")
        || local == &local_name!("dir")
        || local == &local_name!("border")
        || local == &local_name!("nowrap")
        || local == &local_name!("color")
        || local == &local_name!("size")
        || local == &local_name!("face")
        || local == &local_name!("cellpadding")
        || local == &local_name!("cellspacing")
        || local == &local_name!("background")
        || local == &local_name!("clear")
        || local == &local_name!("frame")
        || local == &local_name!("frameborder")
        || local == &local_name!("hspace")
        || local == &local_name!("marginheight")
        || local == &local_name!("marginwidth")
        || local == &local_name!("noshade")
        || local == &local_name!("rules")
        || local == &local_name!("text")
        || local == &local_name!("type")
        || local == &local_name!("vspace")
        || local == &local_name!("wrap")
        || matches!(&**local, "bordercolor" | "leftmargin" | "topmargin")
}

fn attr_flag(local: &LocalName, ns: NamespaceId) -> u8 {
    if ns != NamespaceId::None {
        return 0;
    }
    let mut flag = 0;
    if local == &local_name!("style") {
        flag |= EL_HAS_STYLE_ATTR;
    }
    if is_presentational_hint_attr(local, ns) {
        flag |= EL_HAS_PRES_HINTS;
    }
    if local == &local_name!("part") {
        flag |= EL_HAS_PART;
    }
    if local == &local_name!("exportparts") {
        flag |= EL_HAS_EXPORTPARTS;
    }
    flag
}

#[cfg(test)]
mod tests;
