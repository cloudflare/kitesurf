// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use std::sync::Arc;

use rustc_hash::FxHashSet;

use crate::dom::{ElementState, NamespaceId, NodeId};

pub mod invalidation;
pub(crate) mod dependencies;
pub(crate) mod directionality;
pub(crate) mod matcher;
mod parser;
mod prefilter;
pub mod serialize;
#[cfg(test)]
mod tests;

pub use invalidation::{InvalidationScope, RuleFeatureSet};
pub use matcher::{
    matches_selector, matches_selector_list, matches_selector_with_has_cache, MatchCache,
};
pub(crate) use matcher::matches_selector_list_with_cache;
pub use parser::{parse_selector_list, parse_selector_list_with_namespaces, NamespaceMap};
pub(crate) use parser::{
    ancestor_mask, parse_selector_list_nesting_into, parse_selector_list_strict,
    parse_selector_list_with_namespaces_into, CommaSplitter, NestingParent,
};
pub use prefilter::{filter_selector_list_text, filter_selector_list_text_limits, FilteredSelector};

const SPEC_MASK: u32 = 1023;

const fn clamp_spec(value: u32) -> u32 {
    if value > SPEC_MASK {
        SPEC_MASK
    } else {
        value
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
pub struct Specificity(pub u32);

impl Specificity {
    pub const ZERO: Self = Self(0);

    pub const fn new(id: u32, class: u32, tag: u32) -> Self {
        Self((clamp_spec(id) << 20) | (clamp_spec(class) << 10) | clamp_spec(tag))
    }

    pub const fn id(self) -> u32 {
        (self.0 >> 20) & SPEC_MASK
    }

    pub const fn class(self) -> u32 {
        (self.0 >> 10) & SPEC_MASK
    }

    pub const fn tag(self) -> u32 {
        self.0 & SPEC_MASK
    }

    pub const fn add(self, other: Self) -> Self {
        Self::new(
            self.id() + other.id(),
            self.class() + other.class(),
            self.tag() + other.tag(),
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum PseudoElement {
    Before,
    After,
    Marker,
    FirstLine,
    FirstLetter,
    Placeholder,
    Selection,
    Backdrop,
    Slotted,
    Part,
    FileSelectorButton,
    Cue,
    DetailsContent,
    TargetText,
    SearchText,
    GrammarError,
    SpellingError,
    ViewTransition,
    Highlight,
    Checkmark,
    PickerIcon,
    /// A pseudo-element Sand cannot evaluate, or a chain of pseudo-elements; matches nothing.
    Never,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum RightmostKey {
    Id(String),
    Class(String),
    Tag(String),
    Attr(String),
    Universal,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RightmostKeyRef<'a> {
    Universal,
    Id(&'a str),
    Class(&'a str),
    Tag(&'a str),
    Attr(&'a str),
}

impl RightmostKeyRef<'_> {
    fn to_owned_key(self) -> RightmostKey {
        match self {
            Self::Id(value) => RightmostKey::Id(value.to_owned()),
            Self::Class(value) => RightmostKey::Class(value.to_owned()),
            Self::Tag(value) => RightmostKey::Tag(value.to_owned()),
            Self::Attr(value) => RightmostKey::Attr(value.to_owned()),
            Self::Universal => RightmostKey::Universal,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AttrOp {
    Exists,
    Exact,
    Includes,
    DashMatch,
    Prefix,
    Suffix,
    Substring,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Combinator {
    Descendant,
    Child,
    NextSibling,
    SubsequentSibling,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct InvalidationFeatures {
    pub classes: Vec<String>,
    pub ids: Vec<String>,
    pub attrs: Vec<String>,
    pub states: ElementState,
    pub uses_structural: bool,
    pub uses_has: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SelectorFeatureFlags {
    pub states: ElementState,
    pub has_attrs: bool,
    pub uses_structural: bool,
    pub uses_has: bool,
    pub needs_memo: bool,
    pub refers_to_scope: bool,
    /// A nested `:is()` list has `branch_masks`, so matching needs the ancestor filter.
    pub has_branch_masks: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct AncestorFilter([u64; 4]);

impl AncestorFilter {
    pub fn new() -> Self {
        Self([0; 4])
    }

    /// Every bit set: any sibling key may precede, which only disables style sharing.
    pub const fn saturated() -> Self {
        Self([u64::MAX; 4])
    }

    #[inline]
    pub const fn union(self, other: Self) -> Self {
        Self([
            self.0[0] | other.0[0],
            self.0[1] | other.0[1],
            self.0[2] | other.0[2],
            self.0[3] | other.0[3],
        ])
    }

    /// One bit per 64-bit word, so each token marks four independent hashes.
    #[inline]
    fn bit_masks(hash: u32) -> [u64; 4] {
        [
            1u64 << (hash & 63),
            1u64 << ((hash >> 6) & 63),
            1u64 << ((hash >> 12) & 63),
            1u64 << ((hash >> 18) & 63),
        ]
    }

    #[inline]
    pub fn insert_hash(&mut self, hash: u32) {
        let bits = Self::bit_masks(hash);
        for (word, bit) in self.0.iter_mut().zip(bits) {
            *word |= bit;
        }
    }

    pub fn push_str(&mut self, s: &str) {
        self.insert_hash(hash_str(s));
    }

    pub fn contains_str(&self, s: &str) -> bool {
        self.may_contain(doc_bloom_hash(s))
    }

    pub fn may_contain(&self, hash: u32) -> bool {
        let bits = Self::bit_masks(hash);
        (self.0[0] & bits[0]) != 0
            && (self.0[1] & bits[1]) != 0
            && (self.0[2] & bits[2]) != 0
            && (self.0[3] & bits[3]) != 0
    }

    pub fn matches_mask(&self, required: [u64; 2]) -> bool {
        (self.0[0] & required[0]) == required[0] && (self.0[1] & required[1]) == required[1]
    }
}

const HASH64_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const HASH64_PRIME: u64 = 0x517c_c1b7_2722_0a95;

#[inline(never)]
pub fn hash_ascii_lower_64(s: &str) -> u64 {
    let mut rest = s.as_bytes();
    let mut hash = HASH64_OFFSET_BASIS;
    while let Some((chunk, next)) = rest.split_first_chunk::<4>() {
        let lower = swar_lower_u32(u32::from_le_bytes(*chunk));
        hash = (hash ^ u64::from(lower)).wrapping_mul(HASH64_PRIME);
        rest = next;
    }
    let mut tail = 0u32;
    for (index, &byte) in rest.iter().enumerate() {
        tail |= u32::from(byte.to_ascii_lowercase()) << (index * 8);
    }
    hash = (hash ^ u64::from(tail)).wrapping_mul(HASH64_PRIME);
    hash ^= s.len() as u64;
    hash = hash.wrapping_mul(HASH64_PRIME);
    hash ^ (hash >> 32)
}

pub fn hash_str(s: &str) -> u32 {
    // The 64-bit hash already folds its high half into the low 32 bits.
    hash_ascii_lower_64(s) as u32
}

pub(crate) fn doc_bloom_hash(s: &str) -> u32 {
    hash_str(s)
}

#[derive(Clone, Debug)]
pub struct DocBloom(Box<[u64; 256]>);

impl Default for DocBloom {
    fn default() -> Self {
        Self::new()
    }
}

impl DocBloom {
    pub fn new() -> Self {
        Self(Box::new([0u64; 256]))
    }

    /// Both bits land in one word, so insert and query touch a single cacheline.
    #[inline]
    fn bloom_mask(h: u64) -> (usize, u64) {
        let word_idx = (h as usize) & 255;
        let mask = (1u64 << ((h >> 8) & 63)) | (1u64 << ((h >> 14) & 63));
        (word_idx, mask)
    }

    pub fn insert_hash(&mut self, h: u64) {
        let (word_idx, mask) = Self::bloom_mask(h);
        self.0[word_idx] |= mask;
    }

    pub fn contains_hash(&self, h: u64) -> bool {
        let (word_idx, mask) = Self::bloom_mask(h);
        (self.0[word_idx] & mask) == mask
    }

    pub fn insert_str(&mut self, s: &str) {
        self.insert_hash(hash_ascii_lower_64(s));
    }

    pub fn contains_str(&self, s: &str) -> bool {
        self.contains_hash(hash_ascii_lower_64(s))
    }
}

#[inline]
const fn swar_lower_u32(word: u32) -> u32 {
    let high = word & 0x8080_8080;
    let low7 = word & 0x7f7f_7f7f;
    let ge_a = low7 + 0x3f3f_3f3f;
    let gt_z = low7 + 0x2525_2525;
    let upper = (ge_a & !gt_z & !high) & 0x8080_8080;
    word | (upper >> 2)
}

/// Accumulates token, class and state presence while walking a document.
pub struct PresenceScan {
    bloom: AncestorFilter,
    doc_bloom: DocBloom,
    class_freq: Box<[u16; 2048]>,
}

impl PresenceScan {
    fn new() -> Self {
        Self {
            bloom: AncestorFilter::new(),
            doc_bloom: DocBloom::new(),
            class_freq: Box::new([0u16; 2048]),
        }
    }

    /// Record a precomputed token hash in both bloom filters.
    #[inline]
    pub(crate) fn insert_hash(&mut self, hash: u64) -> u32 {
        let low = hash as u32;
        self.bloom.insert_hash(low);
        self.doc_bloom.insert_hash(hash);
        low
    }

    /// Hash one token once and record it in both bloom filters.
    #[inline]
    fn insert(&mut self, s: &str) -> u32 {
        self.insert_hash(hash_ascii_lower_64(s))
    }

    #[inline]
    pub(crate) fn insert_class_hash(&mut self, hash: u64) {
        let slot = (self.insert_hash(hash) as usize) & 2047;
        self.class_freq[slot] = self.class_freq[slot].saturating_add(1);
    }

    #[inline]
    fn insert_class(&mut self, class: &str) {
        self.insert_class_hash(hash_ascii_lower_64(class));
    }
}

#[derive(Clone, Debug)]
pub struct DocPresence {
    pub state_mask: ElementState,
    pub bloom: Option<AncestorFilter>,
    pub doc_bloom: Option<DocBloom>,
    pub class_freq: Box<[u16; 2048]>,
}

impl DocPresence {
    #[inline]
    pub fn class_frequency(&self, class: &str) -> u16 {
        self.class_freq[(hash_str(class) as usize) & 2047]
    }
}

/// String-walking fallback for DOMs that cannot hand out precomputed hashes.
#[cold]
fn scan_doc_presence_strings<D: crate::dom::DomView>(
    dom: &D,
    scan: &mut PresenceScan,
) -> (ElementState, bool) {
    let mut state_mask = ElementState::EMPTY;
    let mut bloom_ok = true;
    // Depth-first order keeps the pending stack at tree depth, not tree width.
    let mut stack = Vec::with_capacity(dom.node_count().clamp(8, 256));
    stack.push(dom.root());
    while let Some(node) = stack.pop() {
        // An element always has a tag name, so one lookup replaces is_element.
        if let Some(tag) = dom.tag_name(node) {
            state_mask = state_mask.union(dom.element_state(node));
            scan.insert(tag);
            if let Some(id) = dom.id_str(node) {
                scan.insert(id);
            }
            dom.for_each_class(node, &mut |class| scan.insert_class(class));
            bloom_ok = bloom_ok
                && dom.for_each_attr_name(node, |attr| {
                    scan.insert(attr);
                });
        }
        if let Some(sibling) = dom.next_sibling(node) {
            stack.push(sibling);
        }
        if let Some(child) = dom.first_child(node) {
            stack.push(child);
        }
    }
    (state_mask, bloom_ok)
}

#[inline(never)]
pub(crate) fn scan_doc_presence<D: crate::dom::DomView>(dom: &D) -> DocPresence {
    let mut scan = PresenceScan::new();
    let mut state = ElementState::EMPTY;
    let (state_mask, bloom_ok) = if dom.scan_presence_hashes(&mut scan, &mut state) {
        (state, true)
    } else {
        scan = PresenceScan::new();
        scan_doc_presence_strings(dom, &mut scan)
    };
    // `:visited` never matches, so history must not change presence work either.
    let state_mask = ElementState(state_mask.0 & !ElementState::VISITED.0);
    let bloom = bloom_ok.then_some(scan.bloom);
    let doc_bloom = bloom_ok.then_some(scan.doc_bloom);
    DocPresence {
        state_mask,
        bloom,
        doc_bloom,
        class_freq: scan.class_freq,
    }
}

pub(crate) fn selector_passes_presence(sel: &CompiledSelector, presence: &DocPresence) -> bool {
    if !presence.state_mask.contains(sel.required_states) {
        return false;
    }
    if presence
        .bloom
        .is_some_and(|bloom| !bloom.matches_mask(sel.doc_bloom_mask))
    {
        return false;
    }
    let Some(doc_bloom) = &presence.doc_bloom else {
        return true;
    };
    sel.ops.iter().all(|op| match op {
        SelectorOp::Id(id) | SelectorOp::Class(id) => doc_bloom.contains_str(id),
        SelectorOp::Tag { name, .. } if !name.is_empty() => doc_bloom.contains_str(name),
        _ => true,
    })
}

#[inline]
pub(crate) fn set_mask_bit(mask: &mut [u64; 2], hash: u32) {
    mask[0] |= 1u64 << (hash & 63);
    mask[1] |= 1u64 << ((hash >> 6) & 63);
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NamespaceMatch {
    Any,
    Unprefixed,
    None,
    Id(NamespaceId),
}

/// Selector name that stores a common table entry inline and boxes any other name.
/// Both variants fit in 16 bytes, keeping `SelectorOp` at 24 and `AttrSelector` at 40.
macro_rules! selector_name {
    ($name:ident, $table:ident) => {
        #[derive(Clone, Eq, PartialEq)]
        pub enum $name {
            Known(u8),
            Custom(Box<str>),
        }

        impl $name {
            pub fn new(value: &str) -> Self {
                match lookup_known($table, value) {
                    Some(index) => Self::Known(index),
                    None => Self::Custom(value.into()),
                }
            }

            pub fn as_str(&self) -> &str {
                match self {
                    Self::Known(index) => $table.get(usize::from(*index)).copied().unwrap_or(""),
                    Self::Custom(value) => value,
                }
            }
        }

        impl std::ops::Deref for $name {
            type Target = str;

            fn deref(&self) -> &str {
                self.as_str()
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                self.as_str()
            }
        }

        impl std::fmt::Debug for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                std::fmt::Debug::fmt(self.as_str(), f)
            }
        }

        impl From<&str> for $name {
            fn from(value: &str) -> Self {
                Self::new(value)
            }
        }

        impl From<String> for $name {
            fn from(value: String) -> Self {
                match lookup_known($table, &value) {
                    Some(index) => Self::Known(index),
                    None => Self::Custom(value.into_boxed_str()),
                }
            }
        }

        impl From<std::borrow::Cow<'_, str>> for $name {
            fn from(value: std::borrow::Cow<'_, str>) -> Self {
                match value {
                    std::borrow::Cow::Owned(owned) => Self::from(owned),
                    std::borrow::Cow::Borrowed(text) => Self::new(text),
                }
            }
        }
    };
}

selector_name!(TagName, TAG_NAMES);
selector_name!(AttrName, ATTR_NAMES);

impl TagName {
    /// The empty tag name used by namespace-only selectors; index 0 is `""`.
    pub const EMPTY: Self = Self::Known(0);
}

fn lookup_known(table: &[&str], name: &str) -> Option<u8> {
    let index = table.binary_search_by(|entry| (*entry).cmp(name)).ok()?;
    u8::try_from(index).ok()
}

/// Common HTML/SVG tag names, ASCII-lowercase and sorted for binary search.
static TAG_NAMES: &[&str] = &[
    "",
    "a",
    "abbr",
    "address",
    "area",
    "article",
    "aside",
    "audio",
    "b",
    "base",
    "blockquote",
    "body",
    "br",
    "button",
    "canvas",
    "caption",
    "circle",
    "cite",
    "code",
    "col",
    "data",
    "dd",
    "defs",
    "del",
    "details",
    "div",
    "dl",
    "dt",
    "ellipse",
    "em",
    "embed",
    "fieldset",
    "figcaption",
    "figure",
    "footer",
    "form",
    "g",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "head",
    "header",
    "hr",
    "html",
    "i",
    "iframe",
    "img",
    "input",
    "ins",
    "label",
    "legend",
    "li",
    "line",
    "link",
    "main",
    "map",
    "mark",
    "mask",
    "menu",
    "meta",
    "nav",
    "noscript",
    "object",
    "ol",
    "option",
    "output",
    "p",
    "path",
    "picture",
    "polygon",
    "polyline",
    "pre",
    "progress",
    "q",
    "rect",
    "s",
    "script",
    "section",
    "select",
    "small",
    "source",
    "span",
    "strong",
    "style",
    "sub",
    "summary",
    "sup",
    "svg",
    "symbol",
    "table",
    "tbody",
    "td",
    "template",
    "text",
    "textarea",
    "tfoot",
    "th",
    "thead",
    "time",
    "title",
    "tr",
    "track",
    "tspan",
    "u",
    "ul",
    "use",
    "var",
    "video",
    "wbr",
];

/// Common attribute names, ASCII-lowercase and sorted for binary search.
static ATTR_NAMES: &[&str] = &[
    "accept",
    "action",
    "alt",
    "aria-checked",
    "aria-controls",
    "aria-current",
    "aria-describedby",
    "aria-disabled",
    "aria-expanded",
    "aria-haspopup",
    "aria-hidden",
    "aria-label",
    "aria-live",
    "aria-pressed",
    "aria-selected",
    "autocomplete",
    "checked",
    "class",
    "colspan",
    "contenteditable",
    "data-color-mode",
    "data-state",
    "data-testid",
    "data-theme",
    "dir",
    "disabled",
    "for",
    "height",
    "hidden",
    "href",
    "id",
    "lang",
    "max",
    "method",
    "min",
    "multiple",
    "name",
    "open",
    "pattern",
    "placeholder",
    "readonly",
    "rel",
    "required",
    "role",
    "rowspan",
    "selected",
    "src",
    "step",
    "style",
    "tabindex",
    "target",
    "title",
    "type",
    "value",
    "width",
];

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AttrSelector {
    pub name: AttrName,
    pub op: AttrOp,
    pub value: Option<Box<str>>,
    pub case_insensitive: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AnPlusB {
    pub a: i32,
    pub b: i32,
}

impl AnPlusB {
    pub fn matches(&self, index: i32) -> bool {
        if self.a == 0 {
            return index == self.b;
        }
        let diff = i64::from(index) - i64::from(self.b);
        let a = i64::from(self.a);
        diff % a == 0 && diff / a >= 0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NthKind {
    Child,
    LastChild,
    OfType,
    LastOfType,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SelectorSlice(Box<[CompiledSelector]>);

impl SelectorSlice {
    pub(crate) fn from_vec(selectors: Vec<CompiledSelector>) -> Self {
        Self(selectors.into_boxed_slice())
    }

    pub fn as_slice(&self) -> &[CompiledSelector] {
        &self.0
    }
}

impl std::ops::Deref for SelectorSlice {
    type Target = [CompiledSelector];

    fn deref(&self) -> &[CompiledSelector] {
        &self.0
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LangTag(Box<str>);

impl LangTag {
    pub(crate) fn new(tag: String) -> Self {
        Self(tag.into_boxed_str())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NthSelector {
    pub kind: NthKind,
    pub anb: AnPlusB,
    pub of: Option<Box<SelectorSlice>>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PseudoClass {
    Root,
    Empty,
    FirstChild,
    LastChild,
    OnlyChild,
    FirstOfType,
    LastOfType,
    OnlyOfType,
    Scope,
    Host(Option<Box<SelectorSlice>>),
    HostContext(Box<SelectorSlice>),
    State(ElementState),
    AnyLink,
    Lang(Box<LangTag>),
    /// `Some(rtl)` for `:dir(ltr|rtl)`; `None` for another ident, which matches nothing.
    Dir(Option<bool>),
    Nth(Box<NthSelector>),
}

/// Branch list of an `:is()`-family op, with the ancestor bits every branch requires.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IsList {
    pub(crate) ancestor_mask: [u64; 2],
    pub(crate) with_self_mask: [u64; 2],
    /// Ancestor bits of each branch, so matching skips a branch; empty when no branch has any.
    pub(crate) branch_masks: Box<[[u64; 2]]>,
    branches: Box<[CompiledSelector]>,
}

impl IsList {
    pub(crate) fn new(branches: Box<[CompiledSelector]>) -> Self {
        let (ancestor_mask, with_self_mask) = parser::intersect_ancestor_masks(&branches);
        let mut masks: Vec<_> = branches
            .iter()
            .map(|branch| parser::ancestor_mask(&branch.ops))
            .collect();
        if masks.iter().all(|mask| *mask == [0, 0]) {
            masks = Vec::new();
        }
        Self {
            ancestor_mask,
            with_self_mask,
            branch_masks: masks.into_boxed_slice(),
            branches,
        }
    }
}

impl std::ops::Deref for IsList {
    type Target = [CompiledSelector];
    fn deref(&self) -> &[CompiledSelector] {
        &self.branches
    }
}

#[derive(Clone, Debug, Eq)]
pub enum SelectorOp {
    Universal,
    Tag { name: TagName, ns: NamespaceMatch },
    Id(Box<str>),
    Class(Box<str>),
    Attr(Box<AttrSelector>),
    Pseudo(PseudoClass),
    Part(Box<str>),
    Is(Arc<IsList>),
    Not(Box<[CompiledSelector]>),
    Has(Box<[CompiledSelector]>),
    Anchor,
    Combinator(Combinator),
}

impl PartialEq for SelectorOp {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (SelectorOp::Universal, SelectorOp::Universal)
            | (SelectorOp::Anchor, SelectorOp::Anchor) => true,
            (SelectorOp::Tag { name: a, ns: an }, SelectorOp::Tag { name: b, ns: bn }) => {
                a == b && an == bn
            }
            (SelectorOp::Id(a), SelectorOp::Id(b))
            | (SelectorOp::Class(a), SelectorOp::Class(b))
            | (SelectorOp::Part(a), SelectorOp::Part(b)) => a == b,
            (SelectorOp::Attr(a), SelectorOp::Attr(b)) => a == b,
            (SelectorOp::Pseudo(a), SelectorOp::Pseudo(b)) => a == b,
            (SelectorOp::Is(a), SelectorOp::Is(b)) => Arc::ptr_eq(a, b) || a == b,
            (SelectorOp::Not(a), SelectorOp::Not(b)) | (SelectorOp::Has(a), SelectorOp::Has(b)) => {
                a == b
            }
            (SelectorOp::Combinator(a), SelectorOp::Combinator(b)) => a == b,
            _ => false,
        }
    }
}

const _: () = assert!(core::mem::size_of::<SelectorOp>() <= 24);
const _: () = assert!(core::mem::size_of::<PseudoClass>() <= 16);
const _: () = assert!(core::mem::size_of::<AttrSelector>() <= 40);

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CompiledSelector {
    pub ops: Box<[SelectorOp]>,
    pub doc_bloom_mask: [u64; 2],
    pub flags: SelectorFeatureFlags,
    pub specificity: Specificity,
    // Index into ops of the winning rightmost key, or u32::MAX for universal.
    rightmost_op: u32,
    pub required_states: ElementState,
    pub pseudo_element: Option<PseudoElement>,
}

impl CompiledSelector {
    pub fn rightmost_key(&self) -> RightmostKeyRef<'_> {
        match self.ops.get(self.rightmost_op as usize) {
            Some(SelectorOp::Id(id)) => RightmostKeyRef::Id(&id[..]),
            Some(SelectorOp::Class(class)) => RightmostKeyRef::Class(&class[..]),
            Some(SelectorOp::Attr(attr)) => RightmostKeyRef::Attr(&attr.name[..]),
            Some(SelectorOp::Tag { name, .. }) if !name.is_empty() => {
                RightmostKeyRef::Tag(&name[..])
            }
            _ => RightmostKeyRef::Universal,
        }
    }

    #[inline(never)]
    pub fn extract_features(&self) -> InvalidationFeatures {
        let mut features = InvalidationFeatures::default();
        visit_selector_ops(&self.ops, &mut |op| match op {
            SelectorOp::Id(id) => features.ids.push(id.to_string()),
            SelectorOp::Attr(attr) => features.attrs.push(attr.name.to_string()),
            SelectorOp::Pseudo(PseudoClass::State(state)) => {
                features.states = features.states.union(*state);
            }
            SelectorOp::Pseudo(PseudoClass::AnyLink) => {
                let link = ElementState::LINK.union(ElementState::VISITED);
                features.states = features.states.union(link);
            }
            SelectorOp::Pseudo(PseudoClass::Nth(_)) => features.uses_structural = true,
            SelectorOp::Pseudo(pseudo) if is_structural_pseudo(pseudo) => {
                features.uses_structural = true;
            }
            SelectorOp::Has(_) => features.uses_has = true,
            _ => {}
        });
        features
    }

    pub fn for_each_attr_name(&self, f: &mut dyn FnMut(&str)) {
        visit_selector_ops(&self.ops, &mut |op| {
            if let SelectorOp::Attr(attr) = op {
                f(&attr.name);
            }
        });
    }

    pub fn for_each_id_name(&self, f: &mut dyn FnMut(&str)) {
        visit_selector_ops(&self.ops, &mut |op| {
            if let SelectorOp::Id(id) = op {
                f(id);
            }
        });
    }

    pub fn for_each_class_name(&self, f: &mut dyn FnMut(&str)) {
        visit_selector_ops(&self.ops, &mut |op| {
            if let SelectorOp::Class(class) = op {
                f(class);
            }
        });
    }
}

/// Nested selector lists owned by one op, so every walker descends the same edges.
pub(crate) fn nested_selector_list(op: &SelectorOp) -> Option<&[CompiledSelector]> {
    match op {
        SelectorOp::Is(list) => Some(&list.branches),
        SelectorOp::Not(list) | SelectorOp::Has(list) => Some(list),
        SelectorOp::Pseudo(PseudoClass::Nth(nth)) => nth.of.as_deref().map(SelectorSlice::as_slice),
        SelectorOp::Pseudo(PseudoClass::Host(Some(list)))
        | SelectorOp::Pseudo(PseudoClass::HostContext(list)) => Some(list.as_slice()),
        _ => None,
    }
}

/// Visits every op of `ops` depth-first, descending into nested selector lists.
#[inline(never)]
pub(crate) fn visit_selector_ops<'a>(
    ops: &'a [SelectorOp],
    visit: &mut impl FnMut(&'a SelectorOp),
) {
    let mut seen = FxHashSet::default();
    visit_selector_ops_inner(ops, visit, &mut seen);
}

fn visit_selector_ops_inner<'a>(
    ops: &'a [SelectorOp],
    visit: &mut impl FnMut(&'a SelectorOp),
    seen: &mut FxHashSet<usize>,
) {
    for op in ops {
        visit(op);
        if let Some(list) = nested_selector_list(op) {
            if matches!(op, SelectorOp::Is(_)) && !seen.insert(list.as_ptr() as usize) {
                continue;
            }
            for selector in list {
                visit_selector_ops_inner(&selector.ops, &mut *visit, seen);
            }
        }
    }
}

pub(crate) fn is_structural_pseudo(pseudo: &PseudoClass) -> bool {
    matches!(
        pseudo,
        PseudoClass::Root
            | PseudoClass::Empty
            | PseudoClass::FirstChild
            | PseudoClass::LastChild
            | PseudoClass::OnlyChild
            | PseudoClass::FirstOfType
            | PseudoClass::LastOfType
            | PseudoClass::OnlyOfType
    )
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SelectorList {
    pub selectors: Vec<CompiledSelector>,
}

#[derive(Clone, Debug, Default)]
pub struct MatchContext {
    pub scope_root: Option<NodeId>,
    pub ancestor_filter: Option<AncestorFilter>,
    pub doc_state_mask: Option<ElementState>,
    pub doc_bloom: Option<AncestorFilter>,
    /// The selector comes from a document sheet, where `:host` and `:host-context()` match nothing.
    pub document_sheet: bool,
}

const MAX_RIGHTMOST_KEYS: usize = 32;

fn collect_is_keys_ref<'a>(
    branches: &'a [CompiledSelector],
    presence: Option<&DocPresence>,
    out: &mut [RightmostKeyRef<'a>],
    seen: &mut FxHashSet<usize>,
) -> Option<usize> {
    let mut len = 0;
    for branch in branches {
        if len >= out.len() {
            return None;
        }
        let branch_len = collect_rightmost_refs(branch, presence, &mut out[len..], seen);
        let mut keep = len;
        let mut cursor = len;
        while cursor < len + branch_len {
            let key = out[cursor];
            if key == RightmostKeyRef::Universal {
                return None;
            }
            if !out[..keep].contains(&key) {
                out[keep] = key;
                keep += 1;
            }
            cursor += 1;
        }
        len = keep;
    }
    Some(len)
}

/// The subject class with the lowest `frequency`, for compounds that name several and no id.
pub(crate) fn rarest_rightmost_class(
    ops: &[SelectorOp],
    frequency: impl Fn(&str) -> u32,
) -> Option<&str> {
    let mut best: Option<(&str, u32)> = None;
    let mut classes = 0u32;
    for op in ops {
        match op {
            SelectorOp::Combinator(_) => break,
            SelectorOp::Id(_) => return None,
            SelectorOp::Class(class) => {
                classes += 1;
                let freq = frequency(class);
                let better = best.is_none_or(|(current, current_freq)| {
                    freq < current_freq || (freq == current_freq && class.len() > current.len())
                });
                if better {
                    best = Some((&class[..], freq));
                }
            }
            _ => {}
        }
    }
    if classes < 2 {
        return None;
    }
    best.map(|(class, _)| class)
}

#[inline(never)]
fn collect_rightmost_refs<'a>(
    sel: &'a CompiledSelector,
    presence: Option<&DocPresence>,
    out: &mut [RightmostKeyRef<'a>],
    seen: &mut FxHashSet<usize>,
) -> usize {
    if let Some(presence) = presence {
        if let Some(class) =
            rarest_rightmost_class(&sel.ops, |class| u32::from(presence.class_frequency(class)))
        {
            out[0] = RightmostKeyRef::Class(class);
            return 1;
        }
    }
    let key = sel.rightmost_key();
    if key != RightmostKeyRef::Universal {
        out[0] = key;
        return 1;
    }
    for op in sel.ops.iter() {
        if matches!(op, SelectorOp::Combinator(_)) {
            break;
        }
        let SelectorOp::Is(branches) = op else {
            continue;
        };
        if branches.is_empty() || !seen.insert(branches.as_ptr() as usize) {
            continue;
        }
        if let Some(len) = collect_is_keys_ref(branches, presence, out, seen) {
            return len;
        }
    }
    out[0] = RightmostKeyRef::Universal;
    1
}

pub fn for_each_rightmost_key_with_presence<'a>(
    sel: &'a CompiledSelector,
    presence: Option<&DocPresence>,
    mut visit: impl FnMut(RightmostKeyRef<'a>),
) {
    let mut keys = [RightmostKeyRef::Universal; MAX_RIGHTMOST_KEYS];
    let mut seen = FxHashSet::default();
    let len = collect_rightmost_refs(sel, presence, &mut keys, &mut seen);
    for key in &keys[..len] {
        visit(*key);
    }
}

pub fn for_each_rightmost_key<'a>(
    sel: &'a CompiledSelector,
    visit: impl FnMut(RightmostKeyRef<'a>),
) {
    for_each_rightmost_key_with_presence(sel, None, visit);
}

pub fn extract_rightmost_keys(sel: &CompiledSelector) -> Vec<RightmostKey> {
    let mut keys = [RightmostKeyRef::Universal; MAX_RIGHTMOST_KEYS];
    let mut seen = FxHashSet::default();
    let len = collect_rightmost_refs(sel, None, &mut keys, &mut seen);
    keys[..len].iter().map(|key| key.to_owned_key()).collect()
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SelectorParseError {
    UnexpectedEnd,
    UnexpectedToken,
    Empty,
    TooDeep,
    InvalidNth,
    UnknownPseudoClass,
    UnknownPseudoElement,
}

#[cfg(test)]
fn parse_one(input: &str) -> CompiledSelector {
    use crate::limits::StyleLimits;
    let mut list = parse_selector_list(input, &StyleLimits::default()).expect("parse");
    assert_eq!(list.selectors.len(), 1);
    list.selectors.remove(0)
}

#[cfg(test)]
mod presence_tests {
    use super::*;
    use crate::dom::{DomView, TestDom};

    fn passes(dom: &TestDom, input: &str) -> bool {
        let presence = scan_doc_presence(dom);
        selector_passes_presence(&parse_one(input), &presence)
    }

    fn doc() -> TestDom {
        let mut dom = TestDom::new();
        let div = dom.create_element("div");
        dom.set_attr(div, "class", "present");
        dom.append_child(dom.root(), div);
        dom
    }

    #[test]
    fn absent_states_are_pruned() {
        let dom = doc();
        for input in [":hover", ":focus-visible", ":disabled"] {
            assert!(!passes(&dom, input), "{input}");
        }
    }

    #[test]
    fn present_state_passes() {
        let mut dom = doc();
        let div = dom.first_child(dom.root()).expect("div");
        dom.set_state(div, ElementState::HOVER);
        assert!(passes(&dom, ":hover"));
        assert!(!passes(&dom, ":focus-visible"));
    }

    #[test]
    fn negated_missing_keeps_rule() {
        let dom = doc();
        assert!(passes(&dom, ":not(.missing)"));
    }

    #[test]
    fn any_branch_present_keeps_rule() {
        let dom = doc();
        assert!(passes(&dom, ":is(.present, .missing)"));
    }

    #[test]
    fn missing_ancestor_class_prunes_rule() {
        let dom = doc();
        assert!(!passes(&dom, ".missing .present"));
    }
}

#[cfg(test)]
mod rightmost_ref_tests {
    use super::*;
    use crate::dom::TestDom;

    fn assert_key(input: &str, expected: RightmostKeyRef<'_>) {
        assert_eq!(parse_one(input).rightmost_key(), expected, "{input}");
    }

    #[test]
    fn borrowed_rightmost_keys_match_owned() {
        for input in [".a", "#id", "div", "[href]", ":is(.a, .b)", "*"] {
            let selector = parse_one(input);
            let mut borrowed = Vec::new();
            for_each_rightmost_key(&selector, |key| borrowed.push(key.to_owned_key()));
            assert_eq!(
                borrowed.as_slice(),
                extract_rightmost_keys(&selector).as_slice(),
                "{input}"
            );
        }
    }

    #[test]
    fn wide_where_list_keeps_all_tag_keys() {
        let selector = parse_one(":where(h1, h2, h3, h4, h5, h6, p, ul, ol, li, pre, code)");
        let expected: Vec<RightmostKey> = [
            "h1", "h2", "h3", "h4", "h5", "h6", "p", "ul", "ol", "li", "pre", "code",
        ]
        .into_iter()
        .map(|tag| RightmostKey::Tag(tag.to_owned()))
        .collect();
        assert_eq!(
            extract_rightmost_keys(&selector).as_slice(),
            expected.as_slice()
        );
    }

    #[test]
    fn duplicate_rightmost_keys_deduplicate() {
        let selector = parse_one(":where(div a, p a, li a)");
        let keys = extract_rightmost_keys(&selector);
        assert_eq!(
            keys.as_slice(),
            [RightmostKey::Tag("a".to_owned())].as_slice()
        );
    }

    #[test]
    fn nested_is_lists_collect_keys_in_place() {
        let selector = parse_one(":is(:is(.a, .b), :is(.c, .d))");
        let keys = extract_rightmost_keys(&selector);
        let expected: Vec<RightmostKey> = ["a", "b", "c", "d"]
            .into_iter()
            .map(|name| RightmostKey::Class(name.to_owned()))
            .collect();
        assert_eq!(keys, expected);
        let deep = format!("{}:is(.a, .b){}", ":is(".repeat(20), ")".repeat(20));
        let keys = extract_rightmost_keys(&parse_one(&deep));
        let expected: Vec<RightmostKey> = ["a", "b"]
            .into_iter()
            .map(|name| RightmostKey::Class(name.to_owned()))
            .collect();
        assert_eq!(keys, expected);
        let wide = format!(
            ":is({}, .a0)",
            (0..MAX_RIGHTMOST_KEYS)
                .map(|i| format!(".a{i}"))
                .collect::<Vec<_>>()
                .join(", ")
        );
        let keys = extract_rightmost_keys(&parse_one(&wide));
        assert_eq!(keys.as_slice(), [RightmostKey::Universal].as_slice());
    }

    #[test]
    fn rarest_rightmost_class_wins_with_presence() {
        let mut presence = scan_doc_presence(&TestDom::new());
        presence.class_freq[(hash_str("dir") as usize) & 2047] = 500;
        presence.class_freq[(hash_str("atm_rare") as usize) & 2047] = 2;
        let selector = parse_one(".dir.atm_rare");
        let mut keys = Vec::new();
        for_each_rightmost_key_with_presence(&selector, Some(&presence), |key| {
            keys.push(key);
        });
        assert_eq!(keys.as_slice(), [RightmostKeyRef::Class("atm_rare")]);
    }

    #[test]
    fn first_rightmost_class_kept_without_presence() {
        let selector = parse_one(".a.b");
        let mut keys = Vec::new();
        for_each_rightmost_key(&selector, |key| keys.push(key));
        assert_eq!(keys.as_slice(), [RightmostKeyRef::Class("a")]);
    }

    #[test]
    fn rightmost_ranking_prefers_id_class_attr_tag() {
        assert_key("div.cls[data-x]#id", RightmostKeyRef::Id("id"));
        assert_key("div[data-x].cls", RightmostKeyRef::Class("cls"));
        assert_key("div[data-x]", RightmostKeyRef::Attr("data-x"));
        assert_key("div", RightmostKeyRef::Tag("div"));
    }

    #[test]
    fn rightmost_first_wins_ties_and_stops_at_combinator() {
        assert_key(".a.b", RightmostKeyRef::Class("a"));
        assert_key("#a#b", RightmostKeyRef::Id("a"));
        assert_key("div.foo span", RightmostKeyRef::Tag("span"));
        for input in ["*", ".anc *", ":hover", ":is(.a, .b)"] {
            assert_key(input, RightmostKeyRef::Universal);
        }
    }

    #[test]
    fn rightmost_key_borrows_from_ops_without_cloning() {
        for input in [".a", "#id", "div", "[href]"] {
            let selector = parse_one(input);
            let op_str = selector.ops.iter().find_map(|op| match op {
                SelectorOp::Id(value) => Some(&value[..]),
                SelectorOp::Class(value) => Some(&value[..]),
                SelectorOp::Attr(attr) => Some(&attr.name[..]),
                SelectorOp::Tag { name, .. } => Some(&name[..]),
                _ => None,
            });
            let op_str = op_str.unwrap_or_else(|| panic!("{input}: expected a keyed op"));
            let borrowed = match selector.rightmost_key() {
                RightmostKeyRef::Id(value)
                | RightmostKeyRef::Class(value)
                | RightmostKeyRef::Attr(value)
                | RightmostKeyRef::Tag(value) => value,
                RightmostKeyRef::Universal => panic!("{input}: unexpected universal key"),
            };
            assert_eq!(borrowed, op_str, "{input}");
            assert!(std::ptr::eq(borrowed.as_ptr(), op_str.as_ptr()), "{input}");
        }
    }

    #[test]
    fn selector_equality_still_tracks_ops() {
        assert_eq!(parse_one(".a.b"), parse_one(".a.b"));
        assert_ne!(parse_one(".a.b"), parse_one(".b.a"));
        assert_ne!(parse_one("#a"), parse_one(".a"));
        assert_eq!(parse_one("*"), parse_one("*"));
    }
}

#[cfg(test)]
mod anb_tests {
    use super::*;

    #[test]
    fn anb_matches_large_negative_b_without_overflow() {
        let even = AnPlusB { a: 2, b: i32::MIN };
        assert!(even.matches(2));
        assert!(!even.matches(1));
        let three = AnPlusB { a: 0, b: 3 };
        assert!(three.matches(3) && !three.matches(4));
    }
}

#[cfg(test)]
mod ancestor_filter_tests {
    use super::*;

    #[test]
    fn union_combines_masks() {
        let mut left = AncestorFilter::new();
        let mut right = AncestorFilter::new();
        let mut both = AncestorFilter::new();
        left.push_str("alpha");
        right.push_str("beta");
        both.push_str("alpha");
        both.push_str("beta");
        assert_eq!(left.union(right), both);
        assert_eq!(left.union(right), right.union(left));
    }
}
