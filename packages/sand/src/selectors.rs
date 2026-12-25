// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::dom::{ElementState, NamespaceId, NodeId};
use smallvec::{smallvec, SmallVec};

pub mod invalidation;
mod matcher;
mod parser;
#[cfg(test)]
mod tests;

pub use invalidation::{InvalidationScope, InvalidationSet, RuleFeatureSet};
pub use matcher::{matches_selector, matches_selector_list};
pub use parser::parse_selector_list;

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
pub struct AncestorFilter([u64; 2]);

impl AncestorFilter {
    pub fn new() -> Self {
        Self([0; 2])
    }

    pub fn push_str(&mut self, s: &str) {
        set_mask_bit(&mut self.0, hash_str(s));
    }

    pub fn may_contain(&self, hash: u32) -> bool {
        let word = ((hash >> 6) & 1) as usize;
        (self.0[word] & (1u64 << (hash & 63))) != 0
    }

    pub fn matches_mask(&self, required: [u64; 2]) -> bool {
        (self.0[0] & required[0]) == required[0] && (self.0[1] & required[1]) == required[1]
    }
}

const FNV_OFFSET_BASIS: u32 = 0x811c_9dc5;
const FNV_PRIME: u32 = 0x0100_0193;

fn hash_step(mut hash: u32, bytes: &[u8]) -> u32 {
    for &byte in bytes {
        hash ^= u32::from(byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

pub fn hash_str(s: &str) -> u32 {
    hash_step(FNV_OFFSET_BASIS, s.as_bytes())
}

pub(crate) fn doc_bloom_hash(s: &str) -> u32 {
    let mut buf = [0u8; 64];
    let mut hash = FNV_OFFSET_BASIS;
    for chunk in s.as_bytes().chunks(buf.len()) {
        for (slot, &byte) in buf.iter_mut().zip(chunk) {
            *slot = byte.to_ascii_lowercase();
        }
        hash = hash_step(hash, &buf[..chunk.len()]);
    }
    hash
}

pub fn push_doc_bloom_str(filter: &mut AncestorFilter, s: &str) {
    set_mask_bit(&mut filter.0, doc_bloom_hash(s));
}

pub(crate) fn set_mask_bit(mask: &mut [u64; 2], hash: u32) {
    let word = ((hash >> 6) & 1) as usize;
    mask[word] |= 1u64 << (hash & 63);
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NamespaceMatch {
    Any,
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
        let diff = index - self.b;
        diff.checked_rem(self.a) == Some(0) && diff / self.a >= 0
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
    pub rightmost: RightmostKey,
    pub pseudo_element: Option<PseudoElement>,
    pub ancestor_hash_mask: [u64; 2],
    pub required_states: ElementState,
    pub doc_bloom_mask: [u64; 2],
    pub features: InvalidationFeatures,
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

fn collect_is_keys(branches: &[CompiledSelector]) -> Option<SmallVec<[RightmostKey; 4]>> {
    let mut keys = SmallVec::new();
    for branch in branches {
        let branch_keys = extract_rightmost_keys(branch);
        if branch_keys.contains(&RightmostKey::Universal) {
            return None;
        }
        if keys.len() + branch_keys.len() > 8 {
            return None;
        }
        keys.extend(branch_keys);
    }
    Some(keys)
}

pub fn extract_rightmost_keys(sel: &CompiledSelector) -> SmallVec<[RightmostKey; 4]> {
    if sel.rightmost != RightmostKey::Universal {
        return smallvec![sel.rightmost.clone()];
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
        if let Some(keys) = collect_is_keys(branches) {
            return keys;
        }
    }
    smallvec![RightmostKey::Universal]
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
