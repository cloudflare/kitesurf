// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::dom::{ElementState, NamespaceId, NodeId};
use smallvec::SmallVec;

pub mod invalidation;
pub(crate) mod matcher;
mod parser;
mod prefilter;
#[cfg(test)]
mod tests;

pub use invalidation::{InvalidationScope, InvalidationSet, RuleFeatureSet};
pub use matcher::{
    matches_selector, matches_selector_list, matches_selector_with_has_cache, MatchCache,
};
pub use parser::parse_selector_list;
pub(crate) use parser::{parse_selector_list_with_namespaces, NamespaceMap};
pub use prefilter::{
    filter_selector_list_text, filter_selector_list_text_limits, selector_text_may_match,
    FilteredSelector,
};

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
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct AncestorFilter([u64; 2]);

impl AncestorFilter {
    pub fn new() -> Self {
        Self([0; 2])
    }

    #[inline]
    pub const fn union(self, other: Self) -> Self {
        Self([self.0[0] | other.0[0], self.0[1] | other.0[1]])
    }

    pub fn push_str(&mut self, s: &str) {
        set_mask_bit(&mut self.0, hash_str(s));
    }

    pub fn contains_str(&self, s: &str) -> bool {
        self.may_contain(doc_bloom_hash(s))
    }

    pub fn may_contain(&self, hash: u32) -> bool {
        let word = ((hash >> 6) & 1) as usize;
        (self.0[word] & (1u64 << (hash & 63))) != 0
    }

    pub fn matches_mask(&self, required: [u64; 2]) -> bool {
        (self.0[0] & required[0]) == required[0] && (self.0[1] & required[1]) == required[1]
    }
}

const HASH64_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const HASH64_PRIME: u64 = 0x517c_c1b7_2722_0a95;

pub fn hash_ascii_lower_64(s: &str) -> u64 {
    let bytes = s.as_bytes();
    let mut hash = HASH64_OFFSET_BASIS;
    let mut chunks = bytes.chunks_exact(4);
    for chunk in &mut chunks {
        let Ok(word) = <[u8; 4]>::try_from(chunk) else {
            break;
        };
        let lower = swar_lower_u32(u32::from_le_bytes(word));
        hash = (hash ^ u64::from(lower)).wrapping_mul(HASH64_PRIME);
    }
    let mut tail = 0u32;
    for (index, &byte) in chunks.remainder().iter().enumerate() {
        tail |= u32::from(byte.to_ascii_lowercase()) << (index * 8);
    }
    hash = (hash ^ u64::from(tail)).wrapping_mul(HASH64_PRIME);
    hash ^= bytes.len() as u64;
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

pub fn push_doc_bloom_str(filter: &mut AncestorFilter, s: &str) {
    set_mask_bit(&mut filter.0, doc_bloom_hash(s));
}

const DOC_BLOOM_MASK: usize = 16_383;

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

    fn bits(hash: u64) -> [usize; 2] {
        [
            hash as usize & DOC_BLOOM_MASK,
            (hash >> 14) as usize & DOC_BLOOM_MASK,
        ]
    }

    pub fn insert_hash(&mut self, h: u64) {
        for bit in Self::bits(h) {
            self.0[(bit >> 6) & 255] |= 1u64 << (bit & 63);
        }
    }

    pub fn contains_hash(&self, h: u64) -> bool {
        Self::bits(h)
            .into_iter()
            .all(|bit| (self.0[(bit >> 6) & 255] & (1u64 << (bit & 63))) != 0)
    }

    pub fn insert_str(&mut self, s: &str) {
        self.insert_hash(doc_bloom_hash64(s));
    }

    pub fn contains_str(&self, s: &str) -> bool {
        self.contains_hash(doc_bloom_hash64(s))
    }
}

fn doc_bloom_hash64(s: &str) -> u64 {
    hash_ascii_lower_64(s)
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

fn insert_presence(bloom: &mut AncestorFilter, doc_bloom: &mut DocBloom, s: &str) {
    let hash = hash_ascii_lower_64(s);
    set_mask_bit(&mut bloom.0, hash as u32);
    doc_bloom.insert_hash(hash);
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

pub fn scan_doc_presence<D: crate::dom::DomView>(dom: &D) -> DocPresence {
    let mut state_mask = ElementState::EMPTY;
    let mut bloom = AncestorFilter::new();
    let mut doc_bloom = DocBloom::new();
    let mut class_freq = Box::new([0u16; 2048]);
    let mut bloom_ok = true;
    let mut stack = vec![dom.root()];
    while let Some(node) = stack.pop() {
        if dom.is_element(node) {
            state_mask = state_mask.union(dom.element_state(node));
            if let Some(tag) = dom.tag_name(node) {
                insert_presence(&mut bloom, &mut doc_bloom, tag);
            }
            if let Some(id) = dom.id_str(node) {
                insert_presence(&mut bloom, &mut doc_bloom, id);
            }
            dom.for_each_class(node, &mut |class| {
                insert_presence(&mut bloom, &mut doc_bloom, class);
                let slot = (hash_str(class) as usize) & 2047;
                class_freq[slot] = class_freq[slot].saturating_add(1);
            });
            bloom_ok = bloom_ok
                && dom.for_each_attr_name(node, |attr| {
                    insert_presence(&mut bloom, &mut doc_bloom, attr);
                });
        }
        if let Some(child) = dom.first_child(node) {
            stack.push(child);
        }
        if let Some(sibling) = dom.next_sibling(node) {
            stack.push(sibling);
        }
    }
    let (bloom, doc_bloom) = if bloom_ok {
        (Some(bloom), Some(doc_bloom))
    } else {
        (None, None)
    };
    DocPresence {
        state_mask,
        bloom,
        doc_bloom,
        class_freq,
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
    sel.ops.iter().all(|op| op_passes_doc_bloom(op, doc_bloom))
}

fn op_passes_doc_bloom(op: &SelectorOp, doc_bloom: &DocBloom) -> bool {
    match op {
        SelectorOp::Id(id) => doc_bloom.contains_str(id),
        SelectorOp::Class(class) => doc_bloom.contains_str(class),
        SelectorOp::Tag { name, .. } if !name.is_empty() => doc_bloom.contains_str(name),
        _ => true,
    }
}

pub(crate) fn set_mask_bit(mask: &mut [u64; 2], hash: u32) {
    let word = ((hash >> 6) & 1) as usize;
    mask[word] |= 1u64 << (hash & 63);
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NamespaceMatch {
    Any,
    Unprefixed,
    None,
    Id(NamespaceId),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AttrSelector {
    pub name: String,
    pub op: AttrOp,
    pub value: String,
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
    Host(Option<Vec<CompiledSelector>>),
    HostContext(Vec<CompiledSelector>),
    State(ElementState),
    AnyLink,
    Lang(String),
    Nth {
        kind: NthKind,
        anb: AnPlusB,
        of: Option<Vec<CompiledSelector>>,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SelectorOp {
    Universal,
    Tag { name: String, ns: NamespaceMatch },
    Id(String),
    Class(String),
    Attr(AttrSelector),
    Pseudo(PseudoClass),
    Part(String),
    Is(Vec<CompiledSelector>),
    Not(Vec<CompiledSelector>),
    Has(Vec<CompiledSelector>),
    Anchor,
    Combinator(Combinator),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CompiledSelector {
    pub ops: Vec<SelectorOp>,
    pub specificity: Specificity,
    // Index into ops of the winning rightmost key, or u32::MAX for universal.
    rightmost_op: u32,
    pub pseudo_element: Option<PseudoElement>,
    pub ancestor_hash_mask: [u64; 2],
    pub required_states: ElementState,
    pub doc_bloom_mask: [u64; 2],
    pub flags: SelectorFeatureFlags,
}

impl CompiledSelector {
    pub fn rightmost_key(&self) -> RightmostKeyRef<'_> {
        match self.ops.get(self.rightmost_op as usize) {
            Some(SelectorOp::Id(id)) => RightmostKeyRef::Id(id),
            Some(SelectorOp::Class(class)) => RightmostKeyRef::Class(class),
            Some(SelectorOp::Attr(attr)) => RightmostKeyRef::Attr(&attr.name),
            Some(SelectorOp::Tag { name, .. }) if !name.is_empty() => RightmostKeyRef::Tag(name),
            _ => RightmostKeyRef::Universal,
        }
    }

    pub fn extract_features(&self) -> InvalidationFeatures {
        let mut features = InvalidationFeatures::default();
        walk_nested_ops(&self.ops, &mut |op| match op {
            SelectorOp::Id(id) => features.ids.push(id.clone()),
            SelectorOp::Attr(attr) => features.attrs.push(attr.name.clone()),
            SelectorOp::Pseudo(PseudoClass::State(state)) => {
                features.states = features.states.union(*state);
            }
            SelectorOp::Pseudo(PseudoClass::AnyLink) => {
                let link = ElementState::LINK.union(ElementState::VISITED);
                features.states = features.states.union(link);
            }
            SelectorOp::Pseudo(PseudoClass::Nth { .. }) => features.uses_structural = true,
            SelectorOp::Pseudo(pseudo) if is_structural_pseudo(pseudo) => {
                features.uses_structural = true;
            }
            SelectorOp::Has(_) => features.uses_has = true,
            _ => {}
        });
        features
    }

    pub fn for_each_attr_name(&self, f: &mut impl FnMut(&str)) {
        walk_nested_ops(&self.ops, &mut |op| {
            if let SelectorOp::Attr(attr) = op {
                f(&attr.name);
            }
        });
    }

    pub fn for_each_id_name(&self, f: &mut impl FnMut(&str)) {
        walk_nested_ops(&self.ops, &mut |op| {
            if let SelectorOp::Id(id) = op {
                f(id);
            }
        });
    }

    pub fn for_each_class_name(&self, f: &mut impl FnMut(&str)) {
        walk_nested_ops(&self.ops, &mut |op| {
            if let SelectorOp::Class(class) = op {
                f(class);
            }
        });
    }
}

fn walk_nested_ops(ops: &[SelectorOp], visit: &mut impl FnMut(&SelectorOp)) {
    for op in ops {
        visit(op);
        match op {
            SelectorOp::Is(list) | SelectorOp::Not(list) | SelectorOp::Has(list) => {
                walk_selector_ops(list, visit);
            }
            SelectorOp::Pseudo(PseudoClass::Nth { of: Some(list), .. }) => {
                walk_selector_ops(list, visit);
            }
            SelectorOp::Pseudo(PseudoClass::Host(Some(list)))
            | SelectorOp::Pseudo(PseudoClass::HostContext(list)) => {
                walk_selector_ops(list, visit);
            }
            _ => {}
        }
    }
}

fn walk_selector_ops(list: &[CompiledSelector], visit: &mut impl FnMut(&SelectorOp)) {
    for selector in list {
        walk_nested_ops(&selector.ops, visit);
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
    pub scope_limit_matches: Option<bool>,
    pub ancestor_filter: Option<AncestorFilter>,
    pub doc_state_mask: Option<ElementState>,
    pub doc_bloom: Option<AncestorFilter>,
}

const MAX_RIGHTMOST_KEYS: usize = 32;

fn collect_is_keys_ref<'a>(
    branches: &'a [CompiledSelector],
    presence: Option<&DocPresence>,
    out: &mut [RightmostKeyRef<'a>; MAX_RIGHTMOST_KEYS],
) -> Option<usize> {
    let mut len = 0;
    for branch in branches {
        let mut branch_keys = [RightmostKeyRef::Universal; MAX_RIGHTMOST_KEYS];
        let branch_len = collect_rightmost_refs(branch, presence, &mut branch_keys);
        len = append_unique_keys(out, len, &branch_keys[..branch_len])?;
    }
    Some(len)
}

fn append_unique_keys<'a>(
    out: &mut [RightmostKeyRef<'a>],
    mut len: usize,
    keys: &[RightmostKeyRef<'a>],
) -> Option<usize> {
    for &key in keys {
        if key == RightmostKeyRef::Universal {
            return None;
        }
        if out[..len].contains(&key) {
            continue;
        }
        if len == out.len() {
            return None;
        }
        out[len] = key;
        len += 1;
    }
    Some(len)
}

fn rarest_rightmost_class<'a>(ops: &'a [SelectorOp], presence: &DocPresence) -> Option<&'a str> {
    let mut best: Option<(&'a str, u16)> = None;
    let mut classes = 0u32;
    for op in ops {
        match op {
            SelectorOp::Combinator(_) => break,
            SelectorOp::Id(_) => return None,
            SelectorOp::Class(class) => {
                classes += 1;
                let freq = presence.class_frequency(class);
                let better = best.is_none_or(|(current, current_freq)| {
                    freq < current_freq || (freq == current_freq && class.len() > current.len())
                });
                if better {
                    best = Some((class.as_str(), freq));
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

fn collect_rightmost_refs<'a>(
    sel: &'a CompiledSelector,
    presence: Option<&DocPresence>,
    out: &mut [RightmostKeyRef<'a>; MAX_RIGHTMOST_KEYS],
) -> usize {
    if let Some(presence) = presence {
        if let Some(class) = rarest_rightmost_class(&sel.ops, presence) {
            out[0] = RightmostKeyRef::Class(class);
            return 1;
        }
    }
    let key = sel.rightmost_key();
    if key != RightmostKeyRef::Universal {
        out[0] = key;
        return 1;
    }
    for op in &sel.ops {
        if matches!(op, SelectorOp::Combinator(_)) {
            break;
        }
        let SelectorOp::Is(branches) = op else {
            continue;
        };
        if branches.is_empty() {
            continue;
        }
        if let Some(len) = collect_is_keys_ref(branches, presence, out) {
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
    let len = collect_rightmost_refs(sel, presence, &mut keys);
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

pub fn extract_rightmost_keys(sel: &CompiledSelector) -> SmallVec<[RightmostKey; 4]> {
    let mut keys = [RightmostKeyRef::Universal; MAX_RIGHTMOST_KEYS];
    let len = collect_rightmost_refs(sel, None, &mut keys);
    keys[..len].iter().map(|key| key.to_owned_key()).collect()
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SelectorParseError {
    UnexpectedEnd,
    UnexpectedToken,
    Empty,
    TooDeep,
    TooManyOps,
    InvalidNth,
    UnknownPseudoClass,
    UnknownPseudoElement,
}

#[cfg(test)]
mod presence_tests {
    use super::*;
    use crate::dom::{DomView, TestDom};
    use crate::limits::StyleLimits;

    fn compile(input: &str) -> CompiledSelector {
        let mut list = parse_selector_list(input, &StyleLimits::default()).expect("parse");
        assert_eq!(list.selectors.len(), 1);
        list.selectors.remove(0)
    }

    fn passes(dom: &TestDom, input: &str) -> bool {
        let presence = scan_doc_presence(dom);
        selector_passes_presence(&compile(input), &presence)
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
    use crate::limits::StyleLimits;

    fn parse_one(input: &str) -> CompiledSelector {
        let mut list = parse_selector_list(input, &StyleLimits::default()).expect("parse");
        assert_eq!(list.selectors.len(), 1);
        list.selectors.remove(0)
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
        let tags: Vec<String> = extract_rightmost_keys(&selector)
            .into_iter()
            .map(|key| match key {
                RightmostKey::Tag(name) => name,
                other => panic!("expected tag key, got {other:?}"),
            })
            .collect();
        assert_eq!(
            tags,
            ["h1", "h2", "h3", "h4", "h5", "h6", "p", "ul", "ol", "li", "pre", "code"]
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
        assert_eq!(
            parse_one("div.cls[data-x]#id").rightmost_key(),
            RightmostKeyRef::Id("id")
        );
        assert_eq!(
            parse_one("div[data-x].cls").rightmost_key(),
            RightmostKeyRef::Class("cls")
        );
        assert_eq!(
            parse_one("div[data-x]").rightmost_key(),
            RightmostKeyRef::Attr("data-x")
        );
        assert_eq!(
            parse_one("div").rightmost_key(),
            RightmostKeyRef::Tag("div")
        );
    }

    #[test]
    fn rightmost_first_wins_ties_and_stops_at_combinator() {
        assert_eq!(
            parse_one(".a.b").rightmost_key(),
            RightmostKeyRef::Class("a")
        );
        assert_eq!(parse_one("#a#b").rightmost_key(), RightmostKeyRef::Id("a"));
        assert_eq!(
            parse_one("div.foo span").rightmost_key(),
            RightmostKeyRef::Tag("span")
        );
        for input in ["*", ".anc *", ":hover", ":is(.a, .b)"] {
            assert_eq!(
                parse_one(input).rightmost_key(),
                RightmostKeyRef::Universal,
                "{input}"
            );
        }
    }

    #[test]
    fn rightmost_key_borrows_from_ops_without_cloning() {
        for input in [".a", "#id", "div", "[href]"] {
            let selector = parse_one(input);
            let op_str = selector.ops.iter().find_map(|op| match op {
                SelectorOp::Id(value) => Some(value.as_str()),
                SelectorOp::Class(value) => Some(value.as_str()),
                SelectorOp::Attr(attr) => Some(attr.name.as_str()),
                SelectorOp::Tag { name, .. } => Some(name.as_str()),
                _ => None,
            });
            let Some(op_str) = op_str else {
                panic!("{input}: expected a keyed op")
            };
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
