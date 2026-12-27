// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![forbid(unsafe_code)]

use std::borrow::Cow;
use std::cell::{OnceCell, RefCell};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;

use crate::atom::{next_hash_seed, seeded_hash, AtomId, AtomTable};
use crate::conditional::{eval_media_query_list, eval_supports_condition};
use crate::cssom::container::{compile_container_query, CompiledContainerQuery};
use crate::cssom::PropertyRegistry;
use crate::dom::{DomView, ElementState, MediaEnv, MediaType, NodeId};
use crate::ingest::IngestGate;
use crate::limits::StyleLimits;
use crate::properties::shorthand::{expand_shorthand_borrowed_into, BorrowedSink};
use crate::properties::{
    expand_shorthand_into, lookup_property, lookup_shorthand, parse_css_wide, property_meta,
    shorthand_longhands, CssWideKeyword, ExpandedDecl, PropertyId, ShorthandId,
};
use crate::selectors::matcher::eval_attr_matcher;
use crate::selectors::{
    filter_selector_list_text, filter_selector_list_text_limits,
    for_each_rightmost_key_with_presence, hash_str, matches_selector_list,
    parse_selector_list_with_namespaces, parse_selector_list_with_namespaces_into, set_mask_bit,
    AncestorFilter, AttrOp, AttrSelector, Combinator, CompiledSelector, DocPresence,
    FilteredSelector, MatchContext, NamespaceMap, InvalidationScope, InvalidationSet,
    NamespaceMatch, NthKind, PseudoClass, PseudoElement, RightmostKeyRef, RuleFeatureSet,
    SelectorList, SelectorOp, Specificity,
};
use crate::syntax::{
    parse_declaration_list, parse_stylesheet, scan_leading_namespaces, scan_stylesheet_fast,
    scan_stylesheet_fast_streaming_filtered, AtRule, FastRule, RawDecl, Rule, Span, StyleRule,
    Stylesheet, Token,
};
use crate::values::color::serialize::push_i32;

#[path = "compiled_val.rs"]
pub mod compiled_val;

pub use compiled_val::{compile_value, CompiledValue};

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[repr(u8)]
pub enum Origin {
    UserAgent = 0,
    PresentationalHint = 1,
    Author = 2,
    Inline = 3,
}

/// Packed cascade sort key: band | layer | specificity | scope | order.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct CascadeKey(u128);

impl CascadeKey {
    pub const fn new(
        origin: Origin,
        important: bool,
        layer_rank: u16,
        scope_hops: u16,
        specificity: Specificity,
        source_order: u32,
    ) -> Self {
        let origin_band: u128 = match (important, origin) {
            (false, Origin::UserAgent) => 0,
            (false, Origin::PresentationalHint) => 1,
            (false, Origin::Author) => 2,
            (false, Origin::Inline) => 3,
            (true, Origin::Author) => 4,
            (true, Origin::Inline) => 5,
            (true, Origin::PresentationalHint) => 6,
            (true, Origin::UserAgent) => 7,
        };
        let layer_key = (if important { !layer_rank } else { layer_rank }) as u128;
        let scope_proximity = (u16::MAX - scope_hops) as u128;
        let specificity = (specificity.0 & 0x3fff_ffff) as u128;
        Self(
            (origin_band << 94)
                | (layer_key << 78)
                | (specificity << 48)
                | (scope_proximity << 32)
                | source_order as u128,
        )
    }

    #[inline]
    pub const fn origin_band(self) -> u8 {
        ((self.0 >> 94) & 0x7) as u8
    }

    #[inline]
    pub const fn layer_key(self) -> u16 {
        ((self.0 >> 78) & 0xffff) as u16
    }

    #[inline]
    pub const fn scope_proximity(self) -> u16 {
        ((self.0 >> 32) & 0xffff) as u16
    }

    #[inline]
    pub const fn specificity(self) -> u32 {
        ((self.0 >> 48) & 0x3fff_ffff) as u32
    }

    #[inline]
    pub const fn source_order(self) -> u32 {
        self.0 as u32
    }
}

/// Text in a shared declaration arena, addressed by byte offset and length.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TextSpan {
    pub start: u32,
    pub len: u32,
}

impl TextSpan {
    /// Text this span addresses in `arena`, or `None` when out of range.
    #[inline]
    pub fn get(self, arena: &str) -> Option<&str> {
        let start = self.start as usize;
        let end = start.checked_add(self.len as usize)?;
        arena.get(start..end)
    }
}

/// Appends `text` to a declaration arena; `None` when the arena cannot hold it.
pub(crate) fn push_text(arena: &mut String, text: &str) -> Option<TextSpan> {
    let start = u32::try_from(arena.len()).ok()?;
    let len = u32::try_from(text.len()).ok()?;
    let end = start.checked_add(len)?;
    if end as usize > arena.capacity() {
        arena.reserve_exact(text.len().max(arena.capacity() / 3));
    }
    arena.push_str(text);
    Some(TextSpan { start, len })
}

#[derive(Clone, Debug)]
pub struct IndexedDecl {
    pub property: PropertyId,
    /// Custom property name id; meaningful only for `PropertyId::Custom`.
    pub custom_id: u32,
    /// Value text in the owning declaration arena.
    pub value: TextSpan,
    pub important: bool,
    pub pending_shorthand: Option<ShorthandId>,
    pub compiled: CompiledValue,
}

/// Shared text arena and custom property names for expanded declarations.
pub struct CustomNameSink<'a> {
    names: &'a mut Vec<TextSpan>,
    arena: &'a mut String,
    base: u32,
}

impl<'a> CustomNameSink<'a> {
    pub(crate) fn new(names: &'a mut Vec<TextSpan>, base: u32, arena: &'a mut String) -> Self {
        Self { names, arena, base }
    }

    /// Stores declaration value text; `None` when the arena is full.
    fn store(&mut self, text: &str) -> Option<TextSpan> {
        push_text(self.arena, text)
    }

    fn push(&mut self, name: &str) -> Option<u32> {
        let span = push_text(self.arena, name)?;
        let index = u32::try_from(self.names.len()).ok()?;
        let id = self.base.checked_add(index)?;
        self.names.push(span);
        Some(id)
    }
}

/// Custom property names in declaration-id order: index names, then lazy ones.
#[derive(Clone, Copy, Default)]
pub struct CustomNames<'a> {
    pub eager: &'a [TextSpan],
    pub lazy: &'a [TextSpan],
    pub eager_arena: &'a str,
    pub lazy_arena: &'a str,
}

impl<'a> CustomNames<'a> {
    /// Name for a declaration id, or `None` when the id is out of range.
    #[inline]
    pub fn get(&self, id: u32) -> Option<&'a str> {
        let eager_len = self.eager.len();
        let index = id as usize;
        let (span, arena) = if index < eager_len {
            (self.eager.get(index)?, self.eager_arena)
        } else {
            (self.lazy.get(index - eager_len)?, self.lazy_arena)
        };
        span.get(arena)
    }
}

const SIMPLE_CLASS_FLAG: u8 = 1;
const SIMPLE_TAG_FLAG: u8 = 2;
const SIMPLE_ID_FLAG: u8 = 4;

#[derive(Clone, Debug, Default)]
pub struct ScopeMatcher {
    pub simple_atom_flags: Vec<u8>,
    pub complex: SelectorList,
    pub bloom_mask: [u64; 2],
}

impl ScopeMatcher {
    fn set_simple_atom(&mut self, atom: AtomId, flag: u8) {
        let index = atom.as_u32() as usize;
        if index >= self.simple_atom_flags.len() {
            self.simple_atom_flags.resize(index + 1, 0);
        }
        if let Some(slot) = self.simple_atom_flags.get_mut(index) {
            *slot |= flag;
        }
    }
}

#[derive(Clone, Debug)]
pub struct ScopeDef {
    pub root: SelectorList,
    pub limit: Option<SelectorList>,
    pub root_matcher: ScopeMatcher,
    pub limit_matcher: Option<ScopeMatcher>,
    pub root_bloom_mask: [u64; 2],
    pub limit_bloom_mask: [u64; 2],
}

/// Hot per-rule match fields; kept compact so candidate filtering stays in cache.
#[derive(Clone, Debug)]
pub struct IndexedRule {
    pub selector: CompiledSelector,
    pub requires_state: ElementState,
}

/// Cold per-rule metadata kept parallel to `RuleIndex::rules`.
#[derive(Clone, Debug)]
pub struct RuleMeta {
    pub origin: Origin,
    pub layer_rank: u16,
    pub source_order: u32,
    pub decl_start: u32,
    pub decl_len: u32,
    pub raw_decl_start: u32,
    pub raw_decl_len: u32,
    pub raw_decl_sheet: u16,
    pub scope_id: u32,
    pub container_query_id: u32,
    pub flags: u8,
}

const _: () = assert!(std::mem::size_of::<RuleMeta>() <= 36);

impl RuleMeta {
    /// Sentinel for an absent `scope_id` or `container_query_id`.
    pub const NONE: u32 = u32::MAX;
    const BLOOM_SAFE: u8 = 1 << 0;
    const HAS_CONTENT_DECL: u8 = 1 << 1;
    const IS_TRIVIAL_SINGLE: u8 = 1 << 2;

    /// Lazily compiled declaration span as `(sheet, start, end)`.
    pub(crate) fn raw_decl(&self) -> Option<(u16, u32, u32)> {
        if self.raw_decl_len == 0 {
            return None;
        }
        let end = self.raw_decl_start.checked_add(self.raw_decl_len)?;
        Some((self.raw_decl_sheet, self.raw_decl_start, end))
    }

    pub(crate) fn scope_id(&self) -> Option<u32> {
        (self.scope_id != Self::NONE).then_some(self.scope_id)
    }

    pub(crate) fn container_query_id(&self) -> Option<u32> {
        (self.container_query_id != Self::NONE).then_some(self.container_query_id)
    }

    pub fn bloom_safe(&self) -> bool {
        self.flags & Self::BLOOM_SAFE != 0
    }

    pub fn has_content_decl(&self) -> bool {
        self.flags & Self::HAS_CONTENT_DECL != 0
    }

    pub fn is_trivial_single(&self) -> bool {
        self.flags & Self::IS_TRIVIAL_SINGLE != 0
    }
}

/// Compact per-rule presence data tested before touching the larger rule record.
#[derive(Clone, Copy, Debug, Default)]
pub struct RuleFilter {
    pub ancestor_mask: [u64; 2],
    pub requires_state: ElementState,
    pub flags: u8,
}

impl IndexedRule {
    fn new(
        selector: CompiledSelector,
        ctx: &RuleCtx<'_>,
        order: u32,
        range: (u32, u32),
        has_content: bool,
        raw: Option<(u16, u32, u32)>,
        container_query_id: u32,
    ) -> (Self, RuleMeta) {
        let mut flags = 0u8;
        if !selector.flags.has_attrs && ctx.scope_id.is_none() {
            flags |= RuleMeta::BLOOM_SAFE;
        }
        if selector_is_trivial_single(&selector, ctx) {
            flags |= RuleMeta::IS_TRIVIAL_SINGLE;
        }
        if has_content {
            flags |= RuleMeta::HAS_CONTENT_DECL;
        }
        let (raw_decl_start, raw_decl_len, raw_decl_sheet) = match raw {
            Some((sheet, start, end)) => (start, end.saturating_sub(start), sheet),
            None => (0, 0, 0),
        };
        let requires_state = rightmost_compound_state(&selector.ops);
        let rule = Self {
            selector,
            requires_state,
        };
        let meta = RuleMeta {
            origin: ctx.origin,
            layer_rank: ctx.layer_rank,
            source_order: order,
            decl_start: range.0,
            decl_len: range.1,
            raw_decl_start,
            raw_decl_len,
            raw_decl_sheet,
            scope_id: ctx.scope_id.unwrap_or(RuleMeta::NONE),
            container_query_id,
            flags,
        };
        (rule, meta)
    }
}

impl RuleFilter {
    pub const TRIVIAL: u8 = 1 << 0;
    pub const CONTAINER: u8 = 1 << 1;
    pub const ANCESTOR: u8 = 1 << 2;
    pub const SCOPED: u8 = 1 << 3;

    fn from_parts(rule: &IndexedRule, meta: &RuleMeta) -> Self {
        let ancestor_mask = rule.selector.ancestor_hash_mask;
        let mut flags = 0u8;
        if meta.is_trivial_single() {
            flags |= Self::TRIVIAL;
        }
        if meta.container_query_id().is_some() {
            flags |= Self::CONTAINER;
        }
        if ancestor_mask != [0, 0] {
            flags |= Self::ANCESTOR;
        }
        if meta.scope_id().is_some() {
            flags |= Self::SCOPED;
        }
        Self {
            ancestor_mask,
            requires_state: rule.requires_state,
            flags,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct BucketEntry {
    hash: u32,
    atom: AtomId,
    start: u32,
}

/// String-keyed ranges into `RuleBuckets::bucket_rules`, one hash probe per lookup.
#[derive(Clone, Debug)]
pub struct BucketRanges {
    seed: u64,
    entries: Vec<BucketEntry>,
    slots: Vec<u32>,
    ctrl: Vec<u8>,
    end: u32,
}

impl Default for BucketRanges {
    fn default() -> Self {
        Self::new(Vec::new(), 0, next_hash_seed())
    }
}

impl BucketRanges {
    fn new(entries: Vec<BucketEntry>, end: u32, seed: u64) -> Self {
        let mut slots = Vec::new();
        let mut ctrl = Vec::new();
        if !entries.is_empty() {
            let mut cap = 8usize;
            while cap < entries.len().saturating_mul(2) {
                cap *= 2;
            }
            slots = vec![0u32; cap];
            ctrl = vec![0u8; cap + 8];
            let mask = cap - 1;
            for (index, entry) in entries.iter().enumerate() {
                let pos = Self::insert_slot(&mut slots, entry.hash as usize, mask);
                if let Some(slot) = slots.get_mut(pos) {
                    *slot = index as u32 + 1;
                }
                Self::set_ctrl(&mut ctrl, cap, pos, Self::h2_tag(entry.hash));
            }
        }
        Self {
            seed,
            entries,
            slots,
            ctrl,
            end,
        }
    }

    fn insert_slot(slots: &mut [u32], start: usize, mask: usize) -> usize {
        let mut pos = start & mask;
        while matches!(slots.get(pos), Some(&slot) if slot != 0) {
            pos = (pos + 1) & mask;
        }
        pos
    }

    fn set_ctrl(ctrl: &mut [u8], cap: usize, pos: usize, tag: u8) {
        if let Some(byte) = ctrl.get_mut(pos) {
            *byte = tag;
        }
        if pos >= 8 {
            return;
        }
        if let Some(byte) = ctrl.get_mut(cap + pos) {
            *byte = tag;
        }
    }

    #[inline(always)]
    const fn h2_tag(hash: u32) -> u8 {
        0x80 | ((hash >> 25) as u8)
    }

    #[inline(always)]
    fn load_group(&self, pos: usize) -> u64 {
        let Some(src) = self.ctrl.get(pos..pos + 8) else {
            return 0;
        };
        let mut bytes = [0u8; 8];
        bytes.copy_from_slice(src);
        u64::from_le_bytes(bytes)
    }

    #[inline(always)]
    fn probe_slot_range(
        &self,
        slot_index: usize,
        hash: u32,
        atoms: &AtomTable,
        key: &str,
    ) -> Option<(u32, u32)> {
        let slot = *self.slots.get(slot_index)?;
        if slot == 0 {
            return None;
        }
        let index = (slot - 1) as usize;
        let entry = self.entries.get(index)?;
        if entry.hash != hash || atoms.resolve(entry.atom) != key {
            return None;
        }
        let end = match self.entries.get(index + 1) {
            Some(next) => next.start,
            None => self.end,
        };
        Some((entry.start, end))
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn lookup<'a>(&self, atoms: &AtomTable, key: &str, bucket_rules: &'a [u32]) -> &'a [u32] {
        let (start, end) = self.lookup_range(atoms, key);
        bucket_rules
            .get(start as usize..end as usize)
            .unwrap_or(&[])
    }

    /// Returns the `(start, end)` range in `bucket_rules`, or `(0, 0)` on a miss.
    pub fn lookup_range(&self, atoms: &AtomTable, key: &str) -> (u32, u32) {
        if self.slots.is_empty() {
            return (0, 0);
        }
        let hash = seeded_hash(self.seed, key);
        let mask = self.slots.len() - 1;
        let h2 = Self::h2_tag(hash);
        let mut pos = hash as usize & mask;
        loop {
            let word = self.load_group(pos);
            let mut hits = match_byte(word, h2);
            while hits != 0 {
                let lane = (hits.trailing_zeros() >> 3) as usize;
                hits &= hits - 1;
                let slot_index = (pos + lane) & mask;
                if let Some(range) = self.probe_slot_range(slot_index, hash, atoms, key) {
                    return range;
                }
            }
            if match_byte(word, 0) != 0 {
                return (0, 0);
            }
            pos = (pos + 8) & mask;
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct RuleBuckets {
    pub id_ranges: BucketRanges,
    pub class_ranges: BucketRanges,
    pub tag_ranges: BucketRanges,
    pub attr_ranges: BucketRanges,
    pub universal: Vec<u32>,
    pub universal_unconditional: Vec<u32>,
    pub universal_anc: Vec<(u32, [u64; 2])>,
    pub by_attr: Vec<u32>,
    pub root_rules: Vec<u32>,
    pub bucket_rules: Vec<u32>,
}

impl RuleBuckets {
    #[inline]
    pub fn rules_for_id(&self, atoms: &AtomTable, id: &str) -> &[u32] {
        self.rules_for(atoms, &self.id_ranges, id)
    }

    #[inline]
    pub fn rules_for_class(&self, atoms: &AtomTable, class: &str) -> &[u32] {
        self.rules_for(atoms, &self.class_ranges, class)
    }

    #[inline]
    pub fn rules_for_tag(&self, atoms: &AtomTable, tag_lower: &str) -> &[u32] {
        self.rules_for(atoms, &self.tag_ranges, tag_lower)
    }

    #[inline]
    pub fn rules_for_attr(&self, atoms: &AtomTable, attr_lower: &str) -> &[u32] {
        self.rules_for(atoms, &self.attr_ranges, attr_lower)
    }

    #[inline]
    pub fn tag_range_for(&self, atoms: &AtomTable, tag_lower: &str) -> (u32, u32) {
        self.tag_ranges.lookup_range(atoms, tag_lower)
    }

    #[inline]
    pub fn class_range_for(&self, atoms: &AtomTable, class: &str) -> (u32, u32) {
        self.class_ranges.lookup_range(atoms, class)
    }

    #[inline]
    pub fn id_range_for(&self, atoms: &AtomTable, id: &str) -> (u32, u32) {
        self.id_ranges.lookup_range(atoms, id)
    }

    pub fn universal_rules(&self) -> &[u32] {
        &self.universal
    }

    /// Universal rules with no scope, container or state predicates.
    pub fn universal_unconditional_rules(&self) -> &[u32] {
        &self.universal_unconditional
    }

    pub fn universal_anc_rules(&self) -> &[(u32, [u64; 2])] {
        &self.universal_anc
    }

    pub fn is_empty(&self) -> bool {
        self.bucket_rules.is_empty()
            && self.universal.is_empty()
            && self.universal_unconditional.is_empty()
            && self.universal_anc.is_empty()
            && self.by_attr.is_empty()
            && self.root_rules.is_empty()
    }

    /// Releases spare capacity once the buckets are packed.
    pub fn shrink_to_fit(&mut self) {
        self.universal.shrink_to_fit();
        self.universal_unconditional.shrink_to_fit();
        self.universal_anc.shrink_to_fit();
        self.by_attr.shrink_to_fit();
        self.root_rules.shrink_to_fit();
        self.bucket_rules.shrink_to_fit();
    }

    fn rules_for<'a>(&'a self, atoms: &AtomTable, ranges: &BucketRanges, key: &str) -> &'a [u32] {
        ranges.lookup(atoms, key, &self.bucket_rules)
    }
}

/// An attribute with more distinct tests than this is shared by its whole value instead.
const MAX_TESTS_PER_ATTR: usize = 128;

/// Tests that selectors make on one attribute, as indices into `attr_predicates`.
#[derive(Clone, Debug, Default)]
pub struct AttrTests {
    pub preds: SmallVec<[u32; 4]>,
    pub by_value: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AttrPredicate {
    pub attr: AtomId,
    pub op: AttrOp,
    pub value: String,
    pub case_insensitive: bool,
}

const MAX_STRUCTURAL_PAIRS: usize = 8;

#[derive(Clone, Copy)]
enum StructuralKey {
    Id(AtomId),
    Class(AtomId),
    Tag(AtomId),
}

#[derive(Clone, Debug, Default)]
pub struct StructuralCond {
    pub unconditional: bool,
    pub pairs: SmallVec<[([u64; 2], [u64; 2]); 4]>,
}

impl StructuralCond {
    fn record(&mut self, anc: [u64; 2], sib: [u64; 2]) {
        if self.unconditional || self.pairs.contains(&(anc, sib)) {
            return;
        }
        if self.pairs.len() >= MAX_STRUCTURAL_PAIRS {
            self.unconditional = true;
            return;
        }
        self.pairs.push((anc, sib));
    }

    fn matches(&self, anc: AncestorFilter, sib: AncestorFilter) -> bool {
        self.unconditional
            || self.pairs.iter().any(|&(a, s)| {
                (a == [0, 0] || anc.matches_mask(a)) && (s == [0, 0] || sib.matches_mask(s))
            })
    }
}

static NEXT_RULE_INDEX_ID: AtomicU64 = AtomicU64::new(1);

fn next_rule_index_id() -> u64 {
    NEXT_RULE_INDEX_ID.fetch_add(1, Ordering::Relaxed)
}

#[derive(Clone, Debug, Default)]
pub struct RuleIndex {
    pub(crate) id: u64,
    pub rules: Vec<IndexedRule>,
    pub(crate) rule_meta: Vec<RuleMeta>,
    pub(crate) rule_filters: Vec<RuleFilter>,
    pub(crate) doc_presence_filtered: bool,
    pub decls: Vec<IndexedDecl>,
    /// Shared text arena for eager declaration values and custom names.
    pub decl_arena: String,
    pub custom_names: Vec<TextSpan>,
    pub atoms: AtomTable,
    pub normal: RuleBuckets,
    pub pseudo_buckets: [RuleBuckets; 3],
    pub lazy_decl_arena: String,
    pub scopes: Vec<ScopeDef>,
    /// Side table of `@container` conditions referenced by `RuleMeta::container_query_id`.
    pub(crate) container_queries: Vec<CompiledContainerQuery>,
    pub has_structural_rules: bool,
    pub has_attr_rules: bool,
    feature_set: OnceCell<RuleFeatureSet>,
    feature_set_enabled: bool,
    /// Token scratch reused while lazily compiling declaration blocks.
    decl_tokens: RefCell<Vec<Token>>,
    pub properties: PropertyRegistry,
    pub referenced_attrs: FxHashSet<String>,
    pub referenced_ids: FxHashSet<AtomId>,
    pub attr_predicates: Vec<AttrPredicate>,
    pub attr_tests: FxHashMap<AtomId, AttrTests>,
    /// Whether sharing keys hash the matching tests because a 64-bit mask cannot hold them.
    pub attr_key_hashed: bool,
    pub structural_tags: FxHashMap<AtomId, StructuralCond>,
    pub structural_classes: FxHashMap<AtomId, StructuralCond>,
    pub structural_attrs: FxHashSet<AtomId>,
    pub ancestor_classes: FxHashSet<AtomId>,
    pub ancestor_tags: FxHashSet<AtomId>,
    pub has_ancestor_attr_or_state: bool,
    pub structural_parent_classes: FxHashSet<AtomId>,
    pub structural_parent_ids: FxHashSet<AtomId>,
    pub structural_parent_tags: FxHashSet<AtomId>,
    pub has_structural_parent_exact: bool,
    pub has_non_rightmost_structural: bool,
    pub structural_ancestor_classes: FxHashSet<AtomId>,
    pub structural_ancestor_ids: FxHashSet<AtomId>,
    pub structural_ancestor_tags: FxHashSet<AtomId>,
    pub has_structural_ancestor_exact: bool,
    pub structural_ancestor_masks: Vec<[u64; 2]>,
    pub structural_sibling_masks: Vec<[u64; 2]>,
    pub has_sibling_cond: bool,
    pub has_unscoped_structural: bool,
    pub has_unscoped_nth_or_sib: bool,
    pub has_universal_pos_pseudo: bool,
    pub has_scope_rules: bool,
    pub has_lang_rules: bool,
    pub has_namespace_rules: bool,
    pub has_container_rules: bool,
    pub has_non_inherited_inherit_keyword: bool,
    pub has_pseudo_rules: bool,
    pub pseudo_has_content: [bool; 3],
    pub(crate) has_lazy_rules: bool,
    pub(crate) author_rule_count: u16,
    pub(crate) track_ancestor_filter: bool,
}

impl RuleIndex {
    /// Releases spare capacity once the index is built; Worker RAM is tight.
    fn shrink_to_fit(&mut self) {
        self.rules.shrink_to_fit();
        self.rule_meta.shrink_to_fit();
        self.rule_filters.shrink_to_fit();
        self.decls.shrink_to_fit();
        self.decl_arena.shrink_to_fit();
        self.lazy_decl_arena.shrink_to_fit();
        self.custom_names.shrink_to_fit();
        self.scopes.shrink_to_fit();
        self.container_queries.shrink_to_fit();
        self.attr_predicates.shrink_to_fit();
        self.referenced_attrs.shrink_to_fit();
        self.referenced_ids.shrink_to_fit();
        self.attr_tests.shrink_to_fit();
        self.normal.shrink_to_fit();
        for bucket in &mut self.pseudo_buckets {
            bucket.shrink_to_fit();
        }
    }

    pub fn rules_for_id(&self, id: &str) -> &[u32] {
        self.normal.rules_for_id(&self.atoms, id)
    }

    pub fn rules_for_class(&self, class: &str) -> &[u32] {
        self.normal.rules_for_class(&self.atoms, class)
    }

    pub fn rules_for_tag(&self, tag_lower: &str) -> &[u32] {
        self.normal.rules_for_tag(&self.atoms, tag_lower)
    }

    pub fn rules_for_attr(&self, attr_lower: &str) -> &[u32] {
        self.normal.rules_for_attr(&self.atoms, attr_lower)
    }

    pub fn universal_rules(&self) -> &[u32] {
        self.normal.universal_rules()
    }

    pub fn universal_unconditional_rules(&self) -> &[u32] {
        self.normal.universal_unconditional_rules()
    }

    /// Whether any indexed selector references the attribute `name`.
    pub fn is_referenced_attr(&self, name: &str) -> bool {
        with_ascii_lower(name, |lower| self.referenced_attrs.contains(lower))
    }

    /// Whether `name` blocks structural sharing.
    pub fn is_referenced_attr_for_sharing(&self, name: &str) -> bool {
        self.is_referenced_attr(name)
    }

    /// Tests that selectors make on the attribute `name`, if any.
    pub fn attr_tests_for_name(&self, name: &str) -> Option<&AttrTests> {
        self.attr_tests.get(&self.atoms.get_ascii_lower(name)?)
    }

    /// Evaluate a stored attribute predicate against an actual attribute value.
    pub fn eval_attr_pred(&self, pred_idx: u32, actual: &str) -> bool {
        let Some(pred) = self.attr_predicates.get(pred_idx as usize) else {
            return false;
        };
        if pred.op == AttrOp::Exists {
            return true;
        }
        eval_attr_matcher(pred.op, &pred.value, pred.case_insensitive, actual)
    }

    /// Whether `tag` participates in structural selectors under these filters.
    pub fn is_structural_tag_for(
        &self,
        tag: &str,
        anc: AncestorFilter,
        sib: AncestorFilter,
    ) -> bool {
        with_ascii_lower(tag, |lower| {
            self.atoms
                .get(lower)
                .and_then(|atom| self.structural_tags.get(&atom))
                .is_some_and(|cond| cond.matches(anc, sib))
        })
    }

    /// Whether `class` participates in structural selectors under these filters.
    pub fn is_structural_class_for(
        &self,
        class: &str,
        anc: AncestorFilter,
        sib: AncestorFilter,
    ) -> bool {
        self.atoms
            .get(class)
            .and_then(|atom| self.structural_classes.get(&atom))
            .is_some_and(|cond| cond.matches(anc, sib))
    }

    /// Whether `name` is referenced by a structural selector.
    pub fn is_structural_attr_for(&self, name: &str) -> bool {
        with_ascii_lower(name, |lower| {
            self.atoms
                .get(lower)
                .is_some_and(|atom| self.structural_attrs.contains(&atom))
        })
    }

    pub fn is_structural_ancestor_tag(&self, tag: &str) -> bool {
        self.atoms
            .get_ascii_lower(tag)
            .is_some_and(|atom| self.structural_ancestor_tags.contains(&atom))
    }

    pub fn is_structural_ancestor_id(&self, id: &str) -> bool {
        self.atoms
            .get(id)
            .is_some_and(|atom| self.structural_ancestor_ids.contains(&atom))
    }

    pub fn is_structural_ancestor_class(&self, class: &str) -> bool {
        self.atoms
            .get(class)
            .is_some_and(|atom| self.structural_ancestor_classes.contains(&atom))
    }

    pub fn is_structural_parent_tag(&self, tag: &str) -> bool {
        self.atoms
            .get_ascii_lower(tag)
            .is_some_and(|atom| self.structural_parent_tags.contains(&atom))
    }

    pub fn is_structural_parent_id(&self, id: &str) -> bool {
        self.atoms
            .get(id)
            .is_some_and(|atom| self.structural_parent_ids.contains(&atom))
    }

    pub fn is_structural_parent_class(&self, cls: &str) -> bool {
        self.atoms
            .get(cls)
            .is_some_and(|atom| self.structural_parent_classes.contains(&atom))
    }

    /// Whether any indexed selector references the id `id`.
    pub fn is_referenced_id(&self, id: &str, quirks: bool) -> bool {
        let contains = |key: &str| {
            self.atoms
                .get(key)
                .is_some_and(|atom| self.referenced_ids.contains(&atom))
        };
        if quirks {
            with_ascii_lower(id, contains)
        } else {
            contains(id)
        }
    }

    /// Match a scope prelude matcher at `node` without scanning its simple branches.
    pub fn matches_scope_matcher<D: DomView>(
        &self,
        dom: &D,
        node: NodeId,
        matcher: &ScopeMatcher,
        filter: AncestorFilter,
        quirks: bool,
    ) -> bool {
        if !dom.is_element(node) {
            return false;
        }
        if scope_matcher_simple(dom, node, matcher, &self.atoms, quirks) {
            return true;
        }
        let complex = &matcher.complex.selectors;
        let plain = complex.iter().all(|s| !s.flags.has_attrs);
        let ctx = MatchContext {
            ancestor_filter: plain.then_some(filter),
            ..MatchContext::default()
        };
        matches_selector_list(dom, node, &matcher.complex, &ctx).is_some()
    }

    /// Invalidation feature set, collected lazily on the first post-load mutation.
    pub fn feature_set(&self) -> &RuleFeatureSet {
        self.feature_set.get_or_init(|| self.collect_feature_set())
    }

    fn collect_feature_set(&self) -> RuleFeatureSet {
        let mut set = RuleFeatureSet::default();
        if !self.feature_set_enabled {
            return set;
        }
        set.collect_selectors(self.rules.iter().map(|rule| &rule.selector));
        for rule in &self.rules {
            collect_nested_broad_features(&mut set, &rule.selector.ops);
        }
        for scope in &self.scopes {
            collect_broad_list(&mut set, &scope.root);
            if let Some(limit) = &scope.limit {
                collect_broad_list(&mut set, limit);
            }
        }
        let lang = InvalidationScope {
            self_dirty: true,
            descendants: true,
            siblings: false,
            document: false,
        };
        add_feature_scope(&mut set.attrs, "lang", lang);
        set
    }

    pub fn release_invalidation(&mut self) {
        self.feature_set = OnceCell::from(RuleFeatureSet::default());
    }

    /// Whether any registered `@property` opts out of inheritance.
    pub fn has_non_inheriting_properties(&self) -> bool {
        self.properties.iter().any(|reg| !reg.inherits)
    }

    pub fn compile_lazy_decls(
        &self,
        raw: (u16, u32, u32),
        limits: &StyleLimits,
        scratch: &mut Vec<ExpandedDecl>,
        out: &mut Vec<IndexedDecl>,
        custom: &mut CustomNameSink<'_>,
    ) {
        let (sheet_idx, start, end) = raw;
        if sheet_idx != 0 {
            return;
        }
        let Some(slice) = self.lazy_decl_arena.get(start as usize..end as usize) else {
            return;
        };
        let mut tokens = self.decl_tokens.borrow_mut();
        parse_declarations_fast(slice, limits, &mut tokens, scratch, out, custom);
        tokens.clear();
        if tokens.capacity() > MAX_RETAINED_TOKENS {
            tokens.shrink_to(SHRUNK_RETAINED_TOKENS);
        }
    }
}

const fn broad_scope() -> InvalidationScope {
    InvalidationScope {
        self_dirty: false,
        descendants: false,
        siblings: false,
        document: true,
    }
}

fn add_feature_scope(
    map: &mut FxHashMap<String, InvalidationSet>,
    name: &str,
    scope: InvalidationScope,
) {
    let set = map.entry(name.to_owned()).or_default();
    set.scope.self_dirty |= scope.self_dirty;
    set.scope.descendants |= scope.descendants;
    set.scope.siblings |= scope.siblings;
    set.scope.document |= scope.document;
}

fn collect_broad_selector(set: &mut RuleFeatureSet, selector: &CompiledSelector) {
    let scope = broad_scope();
    selector.for_each_class_name(&mut |name| {
        add_feature_scope(&mut set.classes, name, scope);
    });
    selector.for_each_id_name(&mut |name| {
        add_feature_scope(&mut set.ids, name, scope);
    });
    selector.for_each_attr_name(&mut |name| {
        add_feature_scope(&mut set.attrs, name, scope);
    });
}

fn collect_broad_list(set: &mut RuleFeatureSet, list: &SelectorList) {
    for selector in &list.selectors {
        collect_broad_selector(set, selector);
    }
}

fn collect_nested_broad_features(set: &mut RuleFeatureSet, ops: &[SelectorOp]) {
    for op in ops {
        match op {
            SelectorOp::Has(list) => {
                for selector in list.iter() {
                    collect_broad_selector(set, selector);
                }
            }
            SelectorOp::Pseudo(PseudoClass::Host(Some(list)))
            | SelectorOp::Pseudo(PseudoClass::HostContext(list)) => {
                for selector in list.iter() {
                    collect_broad_selector(set, selector);
                }
            }
            SelectorOp::Pseudo(PseudoClass::Nth(nth)) => {
                if let Some(list) = &nth.of {
                    for selector in list.iter() {
                        collect_broad_selector(set, selector);
                    }
                }
            }
            SelectorOp::Is(list) | SelectorOp::Not(list) => {
                for selector in list.iter() {
                    collect_nested_broad_features(set, &selector.ops);
                }
            }
            _ => {}
        }
    }
}

const IMPORTANT: &str = "important";
/// Token scratch kept between compiles; one giant rule must not pin a big buffer.
const MAX_RETAINED_TOKENS: usize = 512;
const SHRUNK_RETAINED_TOKENS: usize = 256;
// Declaration byte classes: 0 ordinary, 1 slow-parser fallback, 2 ';', 3 ':'.
#[rustfmt::skip]
const DECL_FALLBACK_BYTES: [u8; 256] = {
    let mut table = [0u8; 256];
    table[b'"' as usize] = 1; table[b'\'' as usize] = 1;
    table[b'{' as usize] = 1; table[b'}' as usize] = 1;
    table[b'\\' as usize] = 1; table[b'/' as usize] = 1;
    table[b'(' as usize] = 1; table[b'[' as usize] = 1;
    table[b']' as usize] = 1; table[b'!' as usize] = 1; table[b';' as usize] = 2;
    table[b':' as usize] = 3;
    table
};

fn parse_declarations_fast(
    decl_text: &str,
    limits: &StyleLimits,
    tokens: &mut Vec<Token>,
    scratch: &mut Vec<ExpandedDecl>,
    out: &mut Vec<IndexedDecl>,
    custom: &mut CustomNameSink<'_>,
) {
    let simple = !decl_text
        .bytes()
        .any(|b| DECL_FALLBACK_BYTES[b as usize] == 1);
    if simple && limits.max_tokens >= decl_text.len() {
        scan_declarations_fast(decl_text, limits, scratch, out, custom);
        return;
    }
    let parsed = crate::syntax::parser::parse_declaration_list_into(decl_text, limits, tokens);
    for decl in &parsed {
        let name = decl.name_span.slice(decl_text);
        let value = decl.value_span.slice(decl_text);
        expand_raw_decl_into(name, value, decl.important, limits, scratch, out, custom);
    }
}

// Splits a block that has no fallback bytes into declarations in one byte pass.
#[inline(never)]
fn scan_declarations_fast(
    decl_text: &str,
    limits: &StyleLimits,
    scratch: &mut Vec<ExpandedDecl>,
    out: &mut Vec<IndexedDecl>,
    custom: &mut CustomNameSink<'_>,
) {
    let bytes = decl_text.as_bytes();
    let mut name_start = 0usize;
    let mut colon = usize::MAX;
    for (index, &byte) in bytes.iter().enumerate() {
        let class = DECL_FALLBACK_BYTES[byte as usize];
        if class == 0 {
            continue;
        }
        if class == 2 {
            if colon != usize::MAX {
                let name = decl_text.get(name_start..colon).unwrap_or("");
                let raw = decl_text.get(colon + 1..index).unwrap_or("");
                emit_fast_decl(name, raw, limits, scratch, out, custom);
            }
            name_start = index + 1;
            colon = usize::MAX;
        } else if colon == usize::MAX {
            colon = index;
        }
    }
    if colon != usize::MAX {
        let name = decl_text.get(name_start..colon).unwrap_or("");
        let raw = decl_text.get(colon + 1..).unwrap_or("");
        emit_fast_decl(name, raw, limits, scratch, out, custom);
    }
}

#[inline]
fn emit_fast_decl(
    name: &str,
    raw_value: &str,
    limits: &StyleLimits,
    scratch: &mut Vec<ExpandedDecl>,
    out: &mut Vec<IndexedDecl>,
    custom: &mut CustomNameSink<'_>,
) {
    let (value, important) = strip_trailing_important(raw_value);
    expand_raw_decl_into(
        trim_css(name),
        value,
        important,
        limits,
        scratch,
        out,
        custom,
    );
}

/// CSS whitespace trim: ASCII fast path for slices that need no trimming.
#[inline]
fn trim_css(text: &str) -> &str {
    match (text.as_bytes().first(), text.as_bytes().last()) {
        (Some(&first), Some(&last)) if first > b' ' && last > b' ' => text,
        _ => text.trim_ascii(),
    }
}

/// Leading CSS whitespace trim; non-ASCII runs keep the Unicode trim.
#[inline]
fn trim_css_start(text: &str) -> &str {
    let rest = match text.as_bytes().first() {
        None => return text,
        Some(&first) if first > b' ' && first < 0x80 => return text,
        Some(&first) if first >= 0x80 => return text.trim_start(),
        Some(_) => text.trim_ascii_start(),
    };
    if rest.as_bytes().first().is_some_and(|&byte| byte >= 0x80) {
        return rest.trim_start();
    }
    rest
}

fn strip_trailing_important(raw: &str) -> (&str, bool) {
    let trimmed = trim_css(raw);
    if trimmed.len() <= IMPORTANT.len() {
        return (trimmed, false);
    }
    let tail_start = trimmed.len() - IMPORTANT.len();
    let tail = trimmed.as_bytes().get(tail_start..).unwrap_or(&[]);
    let ends_t = tail.last().is_some_and(|&b| b == b't' || b == b'T');
    if !ends_t || !tail.eq_ignore_ascii_case(IMPORTANT.as_bytes()) {
        return (trimmed, false);
    }
    let head = trimmed.get(..tail_start).unwrap_or("");
    let Some(value) = trim_css(head).strip_suffix('!') else {
        return (trimmed, false);
    };
    (trim_css(value), true)
}

pub fn build_rule_index<M: MediaEnv>(
    ua_css: &str,
    author_sheets: &[&str],
    media: &M,
    limits: &StyleLimits,
) -> RuleIndex {
    build_rule_index_with_presence(ua_css, author_sheets, media, limits, None)
}

pub fn build_rule_index_with_presence<M: MediaEnv>(
    ua_css: &str,
    author_sheets: &[&str],
    media: &M,
    limits: &StyleLimits,
    presence: Option<&DocPresence>,
) -> RuleIndex {
    build_rule_index_dyn(ua_css, author_sheets, media, limits, presence)
}

fn build_rule_index_dyn(
    ua_css: &str,
    author_sheets: &[&str],
    media: &dyn MediaEnv,
    limits: &StyleLimits,
    presence: Option<&DocPresence>,
) -> RuleIndex {
    let mut index = RuleIndex::default();
    let mut builder = Builder {
        media,
        limits,
        gate: IngestGate::new(limits),
        presence,
        index: &mut index,
        atoms: AtomTable::default(),
        normal_buckets: BucketBuilder::default(),
        pseudo_buckets: std::array::from_fn(|_| BucketBuilder::default()),
        layers: Vec::new(),
        layer_index: FxHashMap::default(),
        layer_roots: Vec::new(),
        source_order: 0,
        scratch_shorthand: Vec::new(),
        sel_scratch: String::new(),
        sel_flat: String::new(),
        selector_scratch: Vec::new(),
        decl_tokens: Vec::new(),
        namespaces: NamespaceMap::default(),
    };
    builder.add_sheet(ua_css, Origin::UserAgent);
    for sheet in author_sheets {
        builder.add_sheet(sheet, Origin::Author);
    }
    builder.finish();
    index
}

pub fn expand_raw_decl(
    name: &str,
    value: &str,
    important: bool,
    limits: &StyleLimits,
    out: &mut Vec<IndexedDecl>,
    custom: &mut CustomNameSink<'_>,
) {
    let mut scratch = Vec::new();
    expand_raw_decl_into(name, value, important, limits, &mut scratch, out, custom);
}

fn push_decl(
    out: &mut Vec<IndexedDecl>,
    property: PropertyId,
    custom_id: u32,
    value: &str,
    important: bool,
    pending_shorthand: Option<ShorthandId>,
    sink: &mut CustomNameSink<'_>,
) {
    let compiled = if pending_shorthand.is_none() {
        compile_value(property, value)
    } else {
        CompiledValue::Raw
    };
    let value = if compiled_needs_raw_value(property, compiled) {
        let Some(span) = sink.store(value) else {
            return;
        };
        span
    } else {
        TextSpan::default()
    };
    out.push(IndexedDecl {
        property,
        custom_id,
        value,
        important,
        pending_shorthand,
        compiled,
    });
}

/// Pushes borrowed shorthand longhands into the index with `push_decl`.
struct ExpandedSink<'a, 'b, 'c> {
    out: &'a mut Vec<IndexedDecl>,
    custom: &'b mut CustomNameSink<'c>,
    important: bool,
}

impl<'x, 'a, 'b, 'c> BorrowedSink<'x> for ExpandedSink<'a, 'b, 'c> {
    fn emit(&mut self, property: PropertyId, value: Cow<'x, str>) {
        let (out, custom, important) = (&mut *self.out, &mut *self.custom, self.important);
        push_decl(out, property, 0, &value, important, None, custom);
    }
}

/// Whether the raw value is still needed after a non-Raw compile.
fn compiled_needs_raw_value(property: PropertyId, compiled: CompiledValue) -> bool {
    use CompiledValue::*;
    if property == PropertyId::Custom {
        return true;
    }
    match compiled {
        Raw | RawNoVar => true,
        Wide(_) | None | Normal | EmptyContent | MinContent | MaxContent | FitContent | Auto
        | Num(_) | Int(_) | Color(_) | CurrentColor | Display(_) | Position(_) | Float(_)
        | Clear(_) | BoxSizing(_) | WritingMode(_) | TextOrientation(_) | Direction(_)
        | Overflow(_) | TextAlign(_) | WhiteSpace(_) | TextWrap(_) | WordBreak(_)
        | OverflowWrap(_) | LineBreak(_) | BorderStyle(_) | Visibility(_) | BlendMode(_)
        | FlexDirection(_) | FlexWrap(_) | Align(_) | TableLayout(_) | BorderCollapse(_)
        | CaptionSide(_) | ListStyle(_) | FontStyle(_) | FontFamily(_) | GridAutoFlow(_) => false,
        Px(_) | Pct(_) | Em(_) | Rem(_) | Vw(_) | Vh(_) => {
            length_needs_raw_value(property, compiled)
        }
    }
}

fn length_needs_raw_value(property: PropertyId, compiled: CompiledValue) -> bool {
    use CompiledValue::*;
    match property {
        PropertyId::FontSize => false,
        PropertyId::LineHeight => match compiled {
            Px(v) | Pct(v) | Em(v) | Rem(v) | Vw(v) | Vh(v) => v < 0.0 || v.is_nan(),
            _ => false,
        },
        PropertyId::BorderSpacing | PropertyId::ColumnWidth | PropertyId::OutlineOffset => {
            !matches!(compiled, Px(v) if v >= 0.0)
        }
        PropertyId::LetterSpacing | PropertyId::WordSpacing => !matches!(compiled, Px(_)),
        PropertyId::BorderTopWidth
        | PropertyId::BorderRightWidth
        | PropertyId::BorderBottomWidth
        | PropertyId::BorderLeftWidth
        | PropertyId::BorderBlockStartWidth
        | PropertyId::BorderBlockEndWidth
        | PropertyId::BorderInlineStartWidth
        | PropertyId::BorderInlineEndWidth
        | PropertyId::OutlineWidth => !matches!(compiled, Px(v) if v >= 0.0),
        _ => false,
    }
}

pub(crate) fn expand_raw_decl_into(
    name: &str,
    value: &str,
    important: bool,
    limits: &StyleLimits,
    scratch: &mut Vec<ExpandedDecl>,
    out: &mut Vec<IndexedDecl>,
    custom: &mut CustomNameSink<'_>,
) {
    let (name, value) = (trim_css(name), trim_css(value));
    if name.starts_with("--") {
        let Some(custom_id) = custom.push(name) else {
            return;
        };
        push_decl(
            out,
            PropertyId::Custom,
            custom_id,
            value,
            important,
            None,
            custom,
        );
        return;
    }
    if name.is_empty() || value.is_empty() {
        return;
    }
    if let Some(property) = lookup_property(name) {
        push_decl(out, property, 0, value, important, None, custom);
        return;
    }
    if let Some(shorthand) = lookup_shorthand(name) {
        if contains_substitution(value) {
            if let Some((_, longhands)) = shorthand_longhands(name) {
                for &property in longhands {
                    push_decl(out, property, 0, value, important, Some(shorthand), custom);
                }
                return;
            }
        }
        let handled = {
            let mut sink = ExpandedSink {
                out: &mut *out,
                custom: &mut *custom,
                important,
            };
            expand_shorthand_borrowed_into(shorthand, value, limits, &mut sink)
        };
        if handled {
            return;
        }
        scratch.clear();
        expand_shorthand_into(shorthand, value, limits, scratch);
        for item in scratch.drain(..) {
            push_decl(out, item.property, 0, &item.value, important, None, custom);
        }
    }
}

#[inline(always)]
fn match_byte(word: u64, byte: u8) -> u64 {
    let repeated = (byte as u64).wrapping_mul(0x0101_0101_0101_0101);
    let x = word ^ repeated;
    x.wrapping_sub(0x0101_0101_0101_0101) & !x & 0x8080_8080_8080_8080
}

fn substitution_at(bytes: &[u8], paren: usize) -> bool {
    if paren < 3 || bytes.get(paren) != Some(&b'(') {
        return false;
    }
    let name = &bytes[paren - 3..paren];
    name.eq_ignore_ascii_case(b"var") || name.eq_ignore_ascii_case(b"env")
}

#[inline(never)]
pub(crate) fn contains_substitution(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() < 4 {
        return false;
    }
    let mut pos = 3usize;
    let mut chunks = bytes[3..].chunks_exact(8);
    for chunk in &mut chunks {
        let mut buf = [0u8; 8];
        buf.copy_from_slice(chunk);
        let mut hits = match_byte(u64::from_le_bytes(buf), b'(');
        while hits != 0 {
            let lane = (hits.trailing_zeros() >> 3) as usize;
            hits &= hits - 1;
            if substitution_at(bytes, pos + lane) {
                return true;
            }
        }
        pos += 8;
    }
    for (offset, &byte) in chunks.remainder().iter().enumerate() {
        if byte == b'(' && substitution_at(bytes, pos + offset) {
            return true;
        }
    }
    false
}

const NO_LAYER: u16 = u16::MAX;
const MAX_LAYER_NODES: usize = NO_LAYER as usize - 1;

struct LayerNode {
    atom: AtomId,
    children: Vec<u32>,
    rank: u16,
}

enum ParsedScopeList {
    Parsed(SelectorList),
    Absent,
    Invalid,
}

#[derive(Clone)]
struct ContainerQuery {
    prelude: String,
    compiled: CompiledContainerQuery,
}

struct RuleCtx<'a> {
    origin: Origin,
    layer_rank: u16,
    parent: Option<&'a str>,
    scope_id: Option<u32>,
    container_query: Option<ContainerQuery>,
}

impl<'a> RuleCtx<'a> {
    fn new(
        origin: Origin,
        layer_rank: u16,
        parent: Option<&'a str>,
        scope_id: Option<u32>,
        container_query: Option<ContainerQuery>,
    ) -> Self {
        Self {
            origin,
            layer_rank,
            parent,
            scope_id,
            container_query,
        }
    }
}

macro_rules! forward_media_env {
    ($($name:ident -> $ret:ty),* $(,)?) => {
        $(fn $name(&self) -> $ret {
            (**self).$name()
        })*
    };
}

/// Forwards every `MediaEnv` hook through a trait object so the builder and
/// the media query evaluator compile once per module, not once per env.
impl MediaEnv for &dyn MediaEnv {
    forward_media_env!(
        viewport_width -> f32, viewport_height -> f32, device_pixel_ratio -> f32,
        media_type -> MediaType, prefers_dark_color_scheme -> bool, prefers_reduced_motion -> bool,
    );
}

struct Builder<'a> {
    media: &'a dyn MediaEnv,
    limits: &'a StyleLimits,
    gate: IngestGate<'a>,
    presence: Option<&'a DocPresence>,
    index: &'a mut RuleIndex,
    atoms: AtomTable,
    normal_buckets: BucketBuilder,
    pseudo_buckets: [BucketBuilder; 3],
    layers: Vec<LayerNode>,
    layer_index: FxHashMap<AtomId, u32>,
    layer_roots: Vec<u32>,
    source_order: u32,
    scratch_shorthand: Vec<ExpandedDecl>,
    sel_scratch: String,
    sel_flat: String,
    selector_scratch: Vec<CompiledSelector>,
    decl_tokens: Vec<Token>,
    namespaces: NamespaceMap,
}

#[derive(Default)]
struct BucketBuilder {
    ids: FxHashMap<AtomId, u32>,
    classes: FxHashMap<AtomId, u32>,
    tags: FxHashMap<AtomId, u32>,
    attrs: FxHashMap<AtomId, u32>,
    /// One list per map key: (rule index, next link), heads stored one-based in the maps.
    links: Vec<(u32, u32)>,
    universal: Vec<u32>,
    universal_unconditional: Vec<u32>,
    universal_anc: Vec<(u32, [u64; 2])>,
    by_attr: Vec<u32>,
    root_rules: Vec<u32>,
}

impl BucketBuilder {
    /// Reserves link storage for a known rule-count hint from the scanner.
    fn reserve_rules(&mut self, rules: usize) {
        self.links.reserve(rules);
        self.by_attr.reserve(rules);
        // Reserve only this batch: adding len() again reallocates on every call.
        let hint = rules.min(64);
        if hint >= 4 {
            self.ids.reserve(hint);
            self.classes.reserve(hint);
            self.tags.reserve(hint);
            self.attrs.reserve(hint);
        }
        self.universal.reserve(hint / 2);
        self.universal_unconditional.reserve(hint / 4);
        self.universal_anc.reserve(hint / 4);
        self.root_rules.reserve(hint / 8);
    }

    fn push(
        &mut self,
        atoms: &mut AtomTable,
        key: RightmostKeyRef<'_>,
        idx: u32,
        ancestor_mask: [u64; 2],
    ) {
        let (map, atom) = match key {
            RightmostKeyRef::Id(id) => (&mut self.ids, atoms.intern(id)),
            RightmostKeyRef::Class(class) => (&mut self.classes, atoms.intern(class)),
            RightmostKeyRef::Tag(tag) => (&mut self.tags, atoms.intern_ascii_lowercase(tag)),
            RightmostKeyRef::Attr(attr) => {
                self.by_attr.push(idx);
                (&mut self.attrs, atoms.intern_ascii_lowercase(attr))
            }
            RightmostKeyRef::Universal => {
                self.push_universal(idx, ancestor_mask);
                return;
            }
        };
        let head = map.entry(atom).or_insert(0);
        let stored = self.links.len() as u32 + 1;
        self.links.push((idx, *head));
        *head = stored;
    }

    fn push_universal(&mut self, idx: u32, ancestor_mask: [u64; 2]) {
        if ancestor_mask == [0, 0] {
            self.universal.push(idx);
        } else {
            self.universal_anc.push((idx, ancestor_mask));
        }
    }

    fn finish_into(&mut self, atoms: &AtomTable, out: &mut RuleBuckets) {
        let mut scratch = Vec::new();
        // Every link becomes one rule entry, so one reserve covers all four maps.
        out.bucket_rules.reserve(self.links.len());
        let maps = [
            std::mem::take(&mut self.ids),
            std::mem::take(&mut self.classes),
            std::mem::take(&mut self.tags),
            std::mem::take(&mut self.attrs),
        ];
        let [id_ranges, class_ranges, tag_ranges, attr_ranges] = maps
            .map(|map| pack_buckets(map, &self.links, atoms, &mut out.bucket_rules, &mut scratch));
        out.id_ranges = id_ranges;
        out.class_ranges = class_ranges;
        out.tag_ranges = tag_ranges;
        out.attr_ranges = attr_ranges;
        out.universal = std::mem::take(&mut self.universal);
        out.universal_unconditional = std::mem::take(&mut self.universal_unconditional);
        out.universal_anc = std::mem::take(&mut self.universal_anc);
        out.by_attr = std::mem::take(&mut self.by_attr);
        out.root_rules = std::mem::take(&mut self.root_rules);
    }
}

/// At-rule prefilter for the fast stylesheet scanner.
#[inline(never)]
fn keep_at_rule(name: &str, prelude: &str, media: &dyn MediaEnv, limits: &StyleLimits) -> bool {
    let name = trim_css(name).trim_start_matches('@');
    let prelude = trim_css(prelude);
    if name.eq_ignore_ascii_case("media") {
        return eval_media_query_list(prelude, &media, limits);
    }
    if name.eq_ignore_ascii_case("supports") {
        return eval_supports_condition(prelude, limits);
    }
    ["layer", "container", "scope", "property"]
        .iter()
        .any(|kept| name.eq_ignore_ascii_case(kept))
}

fn lower_at_name(raw: &str) -> String {
    trim_css(raw).trim_start_matches('@').to_ascii_lowercase()
}

static DEFAULT_UA_SCAN: OnceLock<Vec<FastRule>> = OnceLock::new();

/// Cached scan of the default UA sheet when `limits` cannot truncate it.
fn default_ua_rules(limits: &StyleLimits) -> Option<&'static [FastRule]> {
    let src = crate::ua_defaults::DEFAULT_HTML_UA_CSS;
    if limits.max_nesting_depth == 0 || limits.max_tokens < src.len() {
        return None;
    }
    let rules = DEFAULT_UA_SCAN.get_or_init(|| {
        let defaults = StyleLimits::default();
        let mut keep_at = |_: &str, _: &str| true;
        scan_stylesheet_fast(src, &defaults, &mut keep_at)
    });
    Some(rules.as_slice())
}

impl Builder<'_> {
    fn add_sheet(&mut self, src: &str, origin: Origin) {
        let media = self.media;
        let limits = self.limits;
        self.gate = IngestGate::new(limits);
        let src = self.gate.bound_sheet(src);
        let mut media_cache: FxHashMap<String, bool> = FxHashMap::default();
        let mut keep_at = |name: &str, prelude: &str| {
            if !trim_css(name)
                .trim_start_matches('@')
                .eq_ignore_ascii_case("media")
            {
                return keep_at_rule(name, prelude, media, limits);
            }
            let key = trim_css(prelude);
            if let Some(&verdict) = media_cache.get(key) {
                return verdict;
            }
            let verdict = keep_at_rule(name, prelude, media, limits);
            media_cache.insert(key.to_owned(), verdict);
            verdict
        };
        self.namespaces = NamespaceMap::default();
        for prelude in scan_leading_namespaces(src, limits) {
            self.namespaces.declare(prelude.slice(src));
        }
        self.reserve_sheet(src.len());
        let ctx = RuleCtx::new(origin, u16::MAX, None, None, None);
        let ua = crate::ua_defaults::DEFAULT_HTML_UA_CSS;
        let is_default_ua = src.len() == ua.len() && src.as_ptr() == ua.as_ptr();
        let cached = if is_default_ua {
            default_ua_rules(limits)
        } else {
            None
        };
        if let Some(rules) = cached {
            for rule in rules {
                self.add_fast_rule_checked(rule, src, &ctx, 0);
            }
            return;
        }
        scan_stylesheet_fast_streaming_filtered(src, limits, &mut keep_at, |rule| {
            self.add_fast_rule_checked(&rule, src, &ctx, 0);
        });
    }

    /// Reserves per-sheet index storage up front, capped to avoid over-allocation.
    fn reserve_sheet(&mut self, src_len: usize) {
        if src_len < 16 {
            return;
        }
        let hint = (src_len / 64).clamp(4, 4096);
        self.index.rules.reserve(hint);
        self.index.rule_meta.reserve(hint);
        self.index.rule_filters.reserve(hint);
        self.index.decls.reserve(hint.saturating_mul(4).min(4096));
        self.index.custom_names.reserve(hint / 4);
        self.index.decl_arena.reserve((src_len / 2).min(64 * 1024));
        self.index
            .lazy_decl_arena
            .reserve((src_len / 2).min(64 * 1024));
        self.normal_buckets.reserve_rules(hint);
        for buckets in &mut self.pseudo_buckets {
            buckets.reserve_rules(hint / 4);
        }
    }

    fn add_fast_rule_checked(
        &mut self,
        rule: &FastRule,
        src: &str,
        ctx: &RuleCtx<'_>,
        depth: usize,
    ) {
        if !self.gate.try_rule() {
            return;
        }
        if !self.try_add_property_rule(rule, src) {
            self.add_fast_rule(rule, src, ctx, depth);
        }
    }

    #[inline(never)]
    fn try_add_property_rule(&mut self, rule: &FastRule, src: &str) -> bool {
        let FastRule::At {
            name,
            prelude,
            block: Some(block),
            ..
        } = rule
        else {
            return false;
        };
        let at_name = trim_css(name.slice(src)).trim_start_matches('@');
        if !at_name.eq_ignore_ascii_case("property") {
            return false;
        }
        let mut decls = parse_declaration_list(block.slice(src), self.limits);
        let base = block.start;
        for decl in &mut decls {
            decl.name_span.start += base;
            decl.name_span.end += base;
            decl.value_span.start += base;
            decl.value_span.end += base;
        }
        let sheet = Stylesheet {
            rules: vec![Rule::At(AtRule {
                name_span: *name,
                prelude_span: *prelude,
                block_span: Some(*block),
                nested_rules: Vec::new(),
                decl_start: 0,
                decl_len: decls.len() as u32,
            })],
            decls,
            truncated: false,
        };
        self.index.properties.register_from_stylesheet(src, &sheet);
        true
    }

    fn add_fast_rule(&mut self, rule: &FastRule, src: &str, ctx: &RuleCtx<'_>, depth: usize) {
        match rule {
            FastRule::LeafStyle { selector, decls } => {
                self.add_leaf_style(*selector, *decls, src, ctx);
            }
            FastRule::NestedStyle { rule_span } => {
                self.add_nested_style(*rule_span, src, ctx, depth);
            }
            FastRule::At {
                name,
                prelude,
                block,
                nested,
            } => self.add_fast_at(*name, *prelude, *block, nested, src, ctx, depth),
        }
    }

    #[cold]
    #[inline(never)]
    fn add_nested_style(&mut self, rule_span: Span, src: &str, ctx: &RuleCtx<'_>, depth: usize) {
        if !self.gate.try_nesting(depth + 1) {
            return;
        }
        let text = rule_span.slice(src);
        let sheet = parse_stylesheet(text, self.limits);
        self.add_rules(&sheet.rules, text, &sheet.decls, ctx);
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn add_fast_at(
        &mut self,
        name: Span,
        prelude: Span,
        block: Option<Span>,
        nested: &[FastRule],
        src: &str,
        ctx: &RuleCtx<'_>,
        depth: usize,
    ) {
        let name = trim_css(name.slice(src)).trim_start_matches('@');
        let prelude = trim_css(prelude.slice(src));
        if name.eq_ignore_ascii_case("media") || name.eq_ignore_ascii_case("supports") {
            return self.add_fast_children(nested, src, ctx, depth);
        }
        let child = if name.eq_ignore_ascii_case("layer") {
            self.enter_layer(prelude, block.is_some(), ctx)
        } else if name.eq_ignore_ascii_case("container") {
            match self.container_ctx(prelude, ctx) {
                Some(child) => Some(child),
                None => return,
            }
        } else if name.eq_ignore_ascii_case("scope") {
            match self.scope_ctx(prelude, ctx) {
                Some(child) => Some(child),
                None => return,
            }
        } else {
            return;
        };
        let ctx = child.as_ref().unwrap_or(ctx);
        self.add_fast_children(nested, src, ctx, depth);
    }

    fn add_fast_children(
        &mut self,
        nested: &[FastRule],
        src: &str,
        ctx: &RuleCtx<'_>,
        depth: usize,
    ) {
        if !self.gate.try_nesting(depth + 1) {
            return;
        }
        for rule in nested {
            self.add_fast_rule(rule, src, ctx, depth + 1);
        }
    }

    #[inline(never)]
    fn add_leaf_style(&mut self, selector: Span, decls: Span, src: &str, ctx: &RuleCtx<'_>) {
        let raw_sel = trim_css(selector.slice(src));
        if !self.gate.try_selector_bytes(raw_sel.len()) {
            return;
        }
        if let Some(presence) = self.presence {
            if let Some(name) = simple_class_or_id(raw_sel) {
                if presence
                    .doc_bloom
                    .as_ref()
                    .is_some_and(|bloom| !bloom.contains_str(name))
                {
                    return;
                }
            }
        }
        let flattened = match ctx.parent {
            Some(parent) => {
                if !flatten_nested_selector_into(parent, raw_sel, &mut self.sel_flat) {
                    return;
                }
                Some(self.sel_flat.as_str())
            }
            None => None,
        };
        if raw_sel.as_bytes().contains(&b'|') {
            let raw_text = flattened.unwrap_or(raw_sel);
            let prepared = prepare_selector(Cow::Borrowed(raw_text), ctx.scope_id.is_some());
            if parse_selector_list_with_namespaces(&prepared, self.limits, &self.namespaces)
                .is_err()
            {
                return;
            }
        }
        let selector_text: Cow<'_, str> = if let Some(text) = flattened {
            Cow::Borrowed(text)
        } else if let Some(presence) = self.presence {
            self.sel_scratch.clear();
            match filter_selector_list_text(raw_sel, presence, &mut self.sel_scratch) {
                FilteredSelector::Dead => return,
                FilteredSelector::AllAlive => Cow::Borrowed(raw_sel),
                FilteredSelector::Filtered => Cow::Borrowed(self.sel_scratch.as_str()),
            }
        } else {
            Cow::Borrowed(raw_sel)
        };
        let selector_text = prepare_selector(selector_text, ctx.scope_id.is_some());
        if !self.gate.try_selector_bytes(selector_text.len()) {
            return;
        }
        if !parse_selectors_into(
            &selector_text,
            self.limits,
            &self.namespaces,
            self.presence,
            &mut self.selector_scratch,
        ) {
            return;
        }
        let decl_text = decls.slice(src);
        if self.selector_scratch.is_empty() || trim_css(decl_text).is_empty() {
            return;
        }
        let has_pseudo = self.selector_scratch.iter().any(|s| {
            matches!(
                s.pseudo_element,
                Some(PseudoElement::Before | PseudoElement::After | PseudoElement::Marker)
            )
        });
        let has_content = has_pseudo && decl_block_may_have_content(decl_text);
        let Some(raw) = self.push_raw_decl(decl_text) else {
            self.add_leaf_eager(ctx, decl_text, has_content);
            return;
        };
        self.push_rules(ctx, (0, 0), has_content, Some(raw));
    }

    #[cold]
    #[inline(never)]
    fn add_rules(&mut self, rules: &[Rule], src: &str, decls: &[RawDecl], ctx: &RuleCtx<'_>) {
        for rule in rules {
            match rule {
                Rule::Style(style) => self.add_style(style, src, decls, ctx),
                Rule::At(at) => self.add_at(at, src, decls, ctx),
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn add_style(&mut self, rule: &StyleRule, src: &str, decls: &[RawDecl], ctx: &RuleCtx<'_>) {
        let raw = trim_css(rule.selector_span.slice(src));
        let Some(selector_text) = nested_selector_text(ctx, raw) else {
            return;
        };
        let selector_text = prepare_selector(selector_text, ctx.scope_id.is_some());
        if !self.gate.try_selector_bytes(selector_text.len()) {
            return;
        }
        if !parse_selectors_into(
            &selector_text,
            self.limits,
            &self.namespaces,
            self.presence,
            &mut self.selector_scratch,
        ) {
            return;
        }
        if !self.selector_scratch.is_empty() && rule.decl_len > 0 {
            let start = self.index.decls.len() as u32;
            let lo = rule.decl_start as usize;
            let hi = rule.decl_start.saturating_add(rule.decl_len) as usize;
            let limits = self.limits;
            let scratch = &mut self.scratch_shorthand;
            let mut sink =
                CustomNameSink::new(&mut self.index.custom_names, 0, &mut self.index.decl_arena);
            let out = &mut self.index.decls;
            for raw in decls.get(lo..hi).unwrap_or(&[]) {
                if !self.gate.try_decl() {
                    break;
                }
                let name = raw.name_span.slice(src);
                let value = raw.value_span.slice(src);
                expand_raw_decl_into(name, value, raw.important, limits, scratch, out, &mut sink);
            }
            let len = (self.index.decls.len() as u32).saturating_sub(start);
            if len > 0 {
                let expanded = self.index.decls.get(start as usize..).unwrap_or(&[]);
                let has_content = expanded.iter().any(|d| d.property == PropertyId::Content);
                self.push_rules(ctx, (start, len), has_content, None);
            }
        }
        let child = RuleCtx::new(
            ctx.origin,
            ctx.layer_rank,
            Some(selector_text.as_ref()),
            ctx.scope_id,
            ctx.container_query.clone(),
        );
        self.add_rules(&rule.nested_rules, src, decls, &child);
    }

    #[cold]
    #[inline(never)]
    fn add_at(&mut self, at: &AtRule, src: &str, decls: &[RawDecl], ctx: &RuleCtx<'_>) {
        let name = lower_at_name(at.name_span.slice(src));
        let prelude = trim_css(at.prelude_span.slice(src));
        match name.as_str() {
            "media" if eval_media_query_list(prelude, &self.media, self.limits) => {}
            "supports" if eval_supports_condition(prelude, self.limits) => {}
            "layer" => return self.add_layer(at, src, decls, ctx),
            "container" => return self.add_container(at, src, decls, ctx),
            "scope" => {
                let Some(child) = self.scope_ctx(prelude, ctx) else {
                    return;
                };
                self.add_rules(&at.nested_rules, src, decls, &child);
                return;
            }
            _ => return,
        }
        self.add_rules(&at.nested_rules, src, decls, ctx);
    }

    #[cold]
    #[inline(never)]
    fn container_ctx<'a>(&self, prelude: &str, ctx: &RuleCtx<'a>) -> Option<RuleCtx<'a>> {
        let text = match ctx.container_query.as_ref().map(|q| q.prelude.as_str()) {
            Some(parent) if !parent.is_empty() && !prelude.is_empty() => {
                let mut joined = String::with_capacity(parent.len() + 5 + prelude.len());
                joined.push_str(parent);
                joined.push_str(" and ");
                joined.push_str(prelude);
                joined
            }
            Some(parent) if !parent.is_empty() => parent.to_owned(),
            _ => prelude.to_owned(),
        };
        let compiled = compile_container_query(&text, self.limits);
        Some(RuleCtx::new(
            ctx.origin,
            ctx.layer_rank,
            ctx.parent,
            ctx.scope_id,
            Some(ContainerQuery {
                prelude: text,
                compiled,
            }),
        ))
    }

    #[cold]
    #[inline(never)]
    fn scope_ctx<'a>(&mut self, prelude: &str, ctx: &RuleCtx<'a>) -> Option<RuleCtx<'a>> {
        let scope_id = self.resolve_scope(prelude, ctx.scope_id)?;
        Some(RuleCtx::new(
            ctx.origin,
            ctx.layer_rank,
            ctx.parent,
            Some(scope_id),
            ctx.container_query.clone(),
        ))
    }

    #[cold]
    #[inline(never)]
    fn add_container(&mut self, at: &AtRule, src: &str, decls: &[RawDecl], ctx: &RuleCtx<'_>) {
        let prelude = trim_css(at.prelude_span.slice(src));
        let Some(child) = self.container_ctx(prelude, ctx) else {
            return;
        };
        self.add_rules(&at.nested_rules, src, decls, &child);
    }

    fn push_raw_decl(&mut self, decl_text: &str) -> Option<(u16, u32, u32)> {
        let buf = &mut self.index.lazy_decl_arena;
        let start = u32::try_from(buf.len()).ok()?;
        let len = u32::try_from(decl_text.len()).ok()?;
        let end = start.checked_add(len)?;
        buf.push_str(decl_text);
        Some((0, start, end))
    }

    #[cold]
    #[inline(never)]
    fn add_leaf_eager(&mut self, ctx: &RuleCtx<'_>, decl_text: &str, has_content: bool) {
        let start = self.index.decls.len() as u32;
        {
            let limits = self.limits;
            let scratch = &mut self.scratch_shorthand;
            let tokens = &mut self.decl_tokens;
            let mut custom =
                CustomNameSink::new(&mut self.index.custom_names, 0, &mut self.index.decl_arena);
            let out = &mut self.index.decls;
            parse_declarations_fast(decl_text, limits, tokens, scratch, out, &mut custom);
            tokens.clear();
            if tokens.capacity() > MAX_RETAINED_TOKENS {
                tokens.shrink_to(SHRUNK_RETAINED_TOKENS);
            }
        }
        let added = (self.index.decls.len() as u32).saturating_sub(start);
        let mut len = 0u32;
        while len < added && self.gate.try_decl() {
            len += 1;
        }
        if len < added {
            self.index.decls.truncate(start as usize + len as usize);
        }
        let has_content = has_content
            && self
                .index
                .decls
                .get(start as usize..)
                .unwrap_or(&[])
                .iter()
                .any(|d| d.property == PropertyId::Content);
        if len > 0 {
            self.push_rules(ctx, (start, len), has_content, None);
        }
    }

    fn ensure_layer(
        &mut self,
        parent: Option<u16>,
        name: Option<&str>,
        origin: Origin,
    ) -> Option<u16> {
        let next = self.layers.len();
        if name.is_none() && next >= MAX_LAYER_NODES {
            return None;
        }
        let segment = match name {
            Some(name) => name.to_owned(),
            None => {
                let mut id = String::new();
                id.push('#');
                push_i32(&mut id, next as i32);
                id
            }
        };
        let parent_text = parent
            .and_then(|index| self.layers.get(index as usize))
            .map(|node| self.atoms.resolve(node.atom));
        let mut path = String::with_capacity(parent_text.map_or(8, str::len) + segment.len() + 1);
        match parent_text {
            Some(text) => path.push_str(text),
            None => push_i32(&mut path, i32::from(origin as u8)),
        }
        path.push('.');
        path.push_str(&segment);
        let atom = self.atoms.intern(&path);
        if let Some(&index) = self.layer_index.get(&atom) {
            return Some(index as u16);
        }
        let index = self.push_layer_node(atom, parent)?;
        self.layer_index.insert(atom, u32::from(index));
        Some(index)
    }

    fn push_layer_node(&mut self, atom: AtomId, parent: Option<u16>) -> Option<u16> {
        let next = self.layers.len();
        if next >= MAX_LAYER_NODES {
            return None;
        }
        let index = next as u32;
        self.layers.push(LayerNode {
            atom,
            children: Vec::new(),
            rank: 0,
        });
        match parent.and_then(|node| self.layers.get_mut(node as usize)) {
            Some(parent_node) => parent_node.children.push(index),
            None => self.layer_roots.push(index),
        }
        Some(index as u16)
    }

    #[inline(never)]
    fn enter_layer<'a>(
        &mut self,
        prelude: &str,
        has_block: bool,
        ctx: &RuleCtx<'a>,
    ) -> Option<RuleCtx<'a>> {
        let parent = (ctx.layer_rank != NO_LAYER).then_some(ctx.layer_rank);
        if !has_block {
            for name in prelude.split(',').map(trim_css) {
                if !name.is_empty() {
                    let _ = self.ensure_layer(parent, Some(name), ctx.origin);
                }
            }
            return None;
        }
        let name = (!prelude.is_empty()).then_some(prelude);
        let layer = self.ensure_layer(parent, name, ctx.origin)?;
        Some(RuleCtx::new(
            ctx.origin,
            layer,
            ctx.parent,
            ctx.scope_id,
            ctx.container_query.clone(),
        ))
    }

    #[inline(never)]
    fn add_layer(&mut self, at: &AtRule, src: &str, decls: &[RawDecl], ctx: &RuleCtx<'_>) {
        let prelude = trim_css(at.prelude_span.slice(src));
        let Some(child) = self.enter_layer(prelude, at.block_span.is_some(), ctx) else {
            return;
        };
        self.add_rules(&at.nested_rules, src, decls, &child);
    }

    #[cold]
    #[inline(never)]
    fn resolve_scope(&mut self, prelude: &str, inherited: Option<u32>) -> Option<u32> {
        if prelude.is_empty() {
            return inherited;
        }
        let (root_text, rest) = take_paren_group(prelude)?;
        let root = match self.parse_scope_list(root_text) {
            ParsedScopeList::Parsed(list) => list,
            _ => return None,
        };
        let rest = trim_css(rest);
        let mut limit = None;
        if !rest.is_empty() {
            let keyword = rest.get(..2)?;
            if !keyword.eq_ignore_ascii_case("to") {
                return None;
            }
            let (limit_text, trailing) = take_paren_group(trim_css_start(rest.get(2..)?))?;
            if !trim_css(trailing).is_empty() {
                return None;
            }
            limit = match self.parse_scope_list(limit_text) {
                ParsedScopeList::Parsed(list) => Some(list),
                ParsedScopeList::Absent => None,
                ParsedScopeList::Invalid => return None,
            };
        }
        let root_matcher = self.build_scope_matcher(&root);
        let limit_matcher = limit.as_ref().map(|list| self.build_scope_matcher(list));
        let root_bloom_mask = root_matcher.bloom_mask;
        let limit_bloom_mask = limit_matcher.as_ref().map_or([0; 2], |m| m.bloom_mask);
        let id = self.index.scopes.len() as u32;
        self.index.scopes.push(ScopeDef {
            root,
            limit,
            root_matcher,
            limit_matcher,
            root_bloom_mask,
            limit_bloom_mask,
        });
        Some(id)
    }

    #[cold]
    #[inline(never)]
    fn parse_scope_list(&mut self, text: &str) -> ParsedScopeList {
        let (limits, namespaces) = (self.limits, &self.namespaces);
        let parse = |text: &str| match parse_selector_list_with_namespaces(text, limits, namespaces)
        {
            Ok(list) => ParsedScopeList::Parsed(list),
            Err(_) => ParsedScopeList::Invalid,
        };
        let Some(presence) = self.presence else {
            return parse(text);
        };
        if text.as_bytes().contains(&b'|') && matches!(parse(text), ParsedScopeList::Invalid) {
            return ParsedScopeList::Invalid;
        }
        self.sel_scratch.clear();
        match filter_selector_list_text_limits(text, presence, limits, &mut self.sel_scratch) {
            FilteredSelector::Dead => match parse(text) {
                ParsedScopeList::Parsed(_) => ParsedScopeList::Absent,
                other => other,
            },
            FilteredSelector::AllAlive => parse(text),
            FilteredSelector::Filtered => parse(&self.sel_scratch),
        }
    }

    #[cold]
    #[inline(never)]
    fn build_scope_matcher(&mut self, list: &SelectorList) -> ScopeMatcher {
        let mut matcher = ScopeMatcher {
            bloom_mask: bloom_intersection(&list.selectors),
            ..ScopeMatcher::default()
        };
        for selector in &list.selectors {
            let simple = selector.pseudo_element.is_none();
            match &selector.ops[..] {
                [SelectorOp::Class(class)] if simple => {
                    let atom = self.atoms.intern(class);
                    matcher.set_simple_atom(atom, SIMPLE_CLASS_FLAG);
                }
                [SelectorOp::Tag { name, ns }]
                    if simple && matches!(ns, NamespaceMatch::Any | NamespaceMatch::Unprefixed) =>
                {
                    let atom = self.atoms.intern_ascii_lowercase(name);
                    matcher.set_simple_atom(atom, SIMPLE_TAG_FLAG);
                }
                [SelectorOp::Id(id)] if simple => {
                    let atom = self.atoms.intern(id);
                    matcher.set_simple_atom(atom, SIMPLE_ID_FLAG);
                }
                _ => matcher.complex.selectors.push(selector.clone()),
            }
        }
        matcher
    }

    /// Interns the context's `@container` condition once per rule block.
    fn intern_container_query(&mut self, ctx: &RuleCtx<'_>) -> u32 {
        let Some(query) = ctx.container_query.as_ref() else {
            return RuleMeta::NONE;
        };
        let Ok(id) = u32::try_from(self.index.container_queries.len()) else {
            return RuleMeta::NONE;
        };
        if id == RuleMeta::NONE {
            return RuleMeta::NONE;
        }
        self.index.container_queries.push(query.compiled.clone());
        id
    }

    fn push_rules(
        &mut self,
        ctx: &RuleCtx<'_>,
        range: (u32, u32),
        content: bool,
        raw: Option<(u16, u32, u32)>,
    ) {
        if self.selector_scratch.is_empty() {
            return;
        }
        let container_query_id = self.intern_container_query(ctx);
        let mut list = std::mem::take(&mut self.selector_scratch);
        self.index.rules.reserve(list.len());
        self.index.rule_meta.reserve(list.len());
        self.normal_buckets.reserve_rules(list.len());
        let order = self.source_order;
        self.source_order = self.source_order.wrapping_add(1);
        for selector in list.drain(..) {
            let (rule, meta) = IndexedRule::new(
                selector,
                ctx,
                order,
                range,
                content,
                raw,
                container_query_id,
            );
            let idx = self.index.rules.len() as u32;
            self.index.rules.push(rule);
            self.index.rule_meta.push(meta);
            self.bucket_at(idx);
        }
        self.selector_scratch = list;
    }

    #[inline(never)]
    fn bucket_at(&mut self, idx: u32) {
        let rules = std::mem::take(&mut self.index.rules);
        let metas = std::mem::take(&mut self.index.rule_meta);
        self.bucket_indexed(idx, &rules, &metas);
        self.index.rules = rules;
        self.index.rule_meta = metas;
    }

    fn bucket_indexed(&mut self, idx: u32, rules: &[IndexedRule], metas: &[RuleMeta]) {
        let (Some(rule), Some(meta)) = (rules.get(idx as usize), metas.get(idx as usize)) else {
            return;
        };
        let has_attrs = rule.selector.flags.has_attrs;
        self.index.has_structural_rules |=
            rule.selector.flags.uses_structural || rule.selector.flags.uses_has;
        self.index.has_scope_rules |= meta.scope_id().is_some();
        self.index.has_container_rules |= meta.container_query_id().is_some();
        self.record_referenced_names(&rule.selector);
        self.classify_structural(&rule.selector);
        self.record_ancestor_keys(&rule.selector.ops, false);
        self.classify_attr_sharing(&rule.selector.ops);
        let pseudo_slot = pseudo_slot_for(rule.selector.pseudo_element);
        let ancestor_mask = rule.selector.ancestor_hash_mask;
        let root_only = is_root_or_host_only(&rule.selector);
        if pseudo_slot.is_some() || root_only || is_unconditional_universal(rule, meta) {
            self.bucket_special(idx, rule, meta, pseudo_slot, ancestor_mask, root_only);
        } else {
            let presence = self.presence;
            let Self {
                index,
                atoms,
                normal_buckets,
                ..
            } = self;
            for_each_rightmost_key_with_presence(&rule.selector, presence, |key| {
                normal_buckets.push(atoms, key, idx, ancestor_mask);
            });
            index.has_attr_rules |= has_attrs || !normal_buckets.by_attr.is_empty();
        }
    }

    #[inline(never)]
    fn record_referenced_names(&mut self, selector: &CompiledSelector) {
        let Self { index, atoms, .. } = self;
        if selector.flags.has_attrs {
            selector.for_each_attr_name(&mut |attr| {
                with_ascii_lower(attr, |lower| {
                    if !index.referenced_attrs.contains(lower) {
                        index.referenced_attrs.insert(lower.to_owned());
                    }
                });
            });
        }
        selector.for_each_id_name(&mut |id| {
            index.referenced_ids.insert(atoms.intern(id));
            if id.bytes().any(|b| b.is_ascii_uppercase()) {
                let lower = atoms.intern_ascii_lowercase(id);
                index.referenced_ids.insert(lower);
            }
        });
    }

    #[cold]
    #[inline(never)]
    fn bucket_special(
        &mut self,
        idx: u32,
        rule: &IndexedRule,
        meta: &RuleMeta,
        pseudo_slot: Option<usize>,
        ancestor_mask: [u64; 2],
        root_only: bool,
    ) {
        if let Some(slot) = pseudo_slot {
            if meta.has_content_decl() {
                if let Some(flag) = self.index.pseudo_has_content.get_mut(slot) {
                    *flag = true;
                }
            }
        }
        let presence = self.presence;
        let has_attrs = rule.selector.flags.has_attrs;
        let unconditional_universal = is_unconditional_universal(rule, meta);
        let Self {
            index,
            atoms,
            normal_buckets,
            pseudo_buckets,
            ..
        } = self;
        let target = match pseudo_slot {
            Some(slot) => match pseudo_buckets.get_mut(slot) {
                Some(bucket) => bucket,
                None => normal_buckets,
            },
            None => normal_buckets,
        };
        if root_only {
            target.root_rules.push(idx);
        } else {
            for_each_rightmost_key_with_presence(&rule.selector, presence, |key| {
                target.push(atoms, key, idx, ancestor_mask);
            });
            if unconditional_universal {
                target.universal_unconditional.push(idx);
            }
        }
        index.has_attr_rules |= has_attrs || !target.by_attr.is_empty();
    }

    #[inline(never)]
    fn classify_structural(&mut self, sel: &CompiledSelector) {
        let ops = &sel.ops;
        let mut index = 0;
        while index < ops.len() {
            let start = index;
            while index < ops.len() && !matches!(ops.get(index), Some(SelectorOp::Combinator(_))) {
                index += 1;
            }
            let next_sib = matches!(
                ops.get(index),
                Some(SelectorOp::Combinator(
                    Combinator::NextSibling | Combinator::SubsequentSibling
                ))
            );
            let sibling_mask = if next_sib {
                let next_start = index + 1;
                let rest = ops.get(next_start..).unwrap_or(&[]);
                let next_end = rest
                    .iter()
                    .position(|op| matches!(op, SelectorOp::Combinator(_)))
                    .unwrap_or(rest.len());
                sibling_hash_mask(rest.get(..next_end).unwrap_or(&[]))
            } else {
                [0, 0]
            };
            let ancestors = ops.get(index..).unwrap_or(&[]);
            let mask = compound_ancestor_mask(ancestors);
            let is_non_rightmost = start > 0;
            let Some(compound) = ops.get(start..index) else {
                break;
            };
            self.classify_compound(
                compound,
                next_sib,
                is_non_rightmost,
                mask,
                sibling_mask,
                ancestors,
            );
            if index < ops.len() {
                index += 1;
            }
        }
    }

    fn classify_compound(
        &mut self,
        compound: &[SelectorOp],
        touches_sib: bool,
        is_non_rightmost: bool,
        ancestor_hash_mask: [u64; 2],
        sibling_mask: [u64; 2],
        ancestors: &[SelectorOp],
    ) {
        let (pos_only, mut hard) = compound_hard_flags(compound);
        hard |= touches_sib;
        if is_non_rightmost && hard {
            self.index.has_non_rightmost_structural = true;
        }
        if !pos_only && !hard {
            return;
        }
        if pos_only && !hard {
            self.index.has_universal_pos_pseudo = true;
            return;
        }
        if self.record_scope_keys(compound, ancestor_hash_mask, sibling_mask) {
            return;
        }
        if sibling_mask != [0, 0] {
            self.record_sibling_mask(sibling_mask);
            return;
        }
        if self.record_ancestor_key(ancestors) {
            return;
        }
        if ancestor_hash_mask != [0, 0] {
            self.record_ancestor_mask(ancestor_hash_mask);
            return;
        }
        self.index.has_unscoped_nth_or_sib = true;
    }

    fn record_scope_keys(&mut self, compound: &[SelectorOp], anc: [u64; 2], sib: [u64; 2]) -> bool {
        if compound.iter().any(has_direct_scope) {
            self.record_compound_scope(compound, anc, sib);
            return true;
        }
        for op in compound {
            let SelectorOp::Is(list) = op else {
                continue;
            };
            if self.record_list_scope_keys(list, anc, sib) {
                return true;
            }
        }
        false
    }

    fn record_list_scope_keys(
        &mut self,
        list: &[CompiledSelector],
        anc: [u64; 2],
        sib: [u64; 2],
    ) -> bool {
        if list.is_empty() {
            return false;
        }
        let mut all = true;
        for branch in list {
            let compound = rightmost_compound(&branch.ops);
            if !self.record_scope_keys(compound, anc, sib) {
                all = false;
            }
        }
        all
    }

    fn record_compound_scope(&mut self, compound: &[SelectorOp], anc: [u64; 2], sib: [u64; 2]) {
        let (mut class, mut tag, mut attr) = (None, None, None);
        for op in compound {
            match op {
                SelectorOp::Id(_) => return,
                SelectorOp::Attr(sel) if !is_class_or_style_attr(&sel.name[..]) => {
                    attr = attr.or(Some(&sel.name[..]));
                }
                SelectorOp::Class(name) => class = class.or(Some(&name[..])),
                SelectorOp::Tag { name, .. } if !name.is_empty() => {
                    tag = tag.or(Some(&name[..]));
                }
                _ => {}
            }
        }
        if sib != [0, 0] {
            self.index.has_sibling_cond = true;
        }
        if let Some(name) = class {
            let atom = self.atoms.intern(name);
            self.index
                .structural_classes
                .entry(atom)
                .or_default()
                .record(anc, sib);
        } else if let Some(name) = tag {
            let atom = self.atoms.intern_ascii_lowercase(name);
            self.index
                .structural_tags
                .entry(atom)
                .or_default()
                .record(anc, sib);
        } else if let Some(name) = attr {
            let atom = self.atoms.intern_ascii_lowercase(name);
            self.index.structural_attrs.insert(atom);
        }
    }

    fn record_ancestor_mask(&mut self, mask: [u64; 2]) {
        record_mask(
            &mut self.index.structural_ancestor_masks,
            MAX_STRUCTURAL_ANCESTOR_MASKS,
            mask,
            &mut self.index.has_unscoped_nth_or_sib,
        );
    }

    fn record_ancestor_key(&mut self, ops: &[SelectorOp]) -> bool {
        let Some(pos) = ops.iter().position(|op| {
            matches!(
                op,
                SelectorOp::Combinator(Combinator::Child | Combinator::Descendant)
            )
        }) else {
            return false;
        };
        let is_child = matches!(
            ops.get(pos),
            Some(SelectorOp::Combinator(Combinator::Child))
        );
        let parent = rightmost_compound(ops.get(pos + 1..).unwrap_or(&[]));
        let parent_key = if is_child {
            self.pick_structural_key(parent.iter())
        } else {
            None
        };
        if let Some(key) = parent_key {
            self.insert_parent_key(key);
            return true;
        }
        self.record_descendant_key(ops)
    }

    fn pick_structural_key<'a>(
        &mut self,
        ops: impl Iterator<Item = &'a SelectorOp>,
    ) -> Option<StructuralKey> {
        let mut id = None;
        let mut best_class: Option<(&'a str, u16)> = None;
        let mut tag = None;
        for op in ops {
            match op {
                SelectorOp::Id(value) => id = id.or(Some(&value[..])),
                SelectorOp::Class(value) => {
                    let freq = self.presence.map_or(0, |p| p.class_frequency(value));
                    if best_class.is_none_or(|(_, best)| freq < best) {
                        best_class = Some((&value[..], freq));
                    }
                }
                SelectorOp::Tag { name, .. } if !name.is_empty() => {
                    tag = tag.or(Some(&name[..]));
                }
                _ => {}
            }
        }
        if let Some(id) = id {
            return Some(StructuralKey::Id(self.atoms.intern(id)));
        }
        if let Some((class, _)) = best_class {
            return Some(StructuralKey::Class(self.atoms.intern(class)));
        }
        tag.map(|tag| StructuralKey::Tag(self.atoms.intern_ascii_lowercase(tag)))
    }

    fn insert_parent_key(&mut self, key: StructuralKey) {
        match key {
            StructuralKey::Id(atom) => self.index.structural_parent_ids.insert(atom),
            StructuralKey::Class(atom) => self.index.structural_parent_classes.insert(atom),
            StructuralKey::Tag(atom) => self.index.structural_parent_tags.insert(atom),
        };
        self.index.has_structural_parent_exact = true;
    }

    fn record_descendant_key(&mut self, ops: &[SelectorOp]) -> bool {
        let mut in_ancestors = false;
        let iter = ops.iter().filter(|op| match op {
            SelectorOp::Combinator(Combinator::Child | Combinator::Descendant) => {
                in_ancestors = true;
                false
            }
            SelectorOp::Combinator(_) => {
                in_ancestors = false;
                false
            }
            _ => in_ancestors,
        });
        let Some(key) = self.pick_structural_key(iter) else {
            return false;
        };
        match key {
            StructuralKey::Id(atom) => self.index.structural_ancestor_ids.insert(atom),
            StructuralKey::Class(atom) => self.index.structural_ancestor_classes.insert(atom),
            StructuralKey::Tag(atom) => self.index.structural_ancestor_tags.insert(atom),
        };
        self.index.has_structural_ancestor_exact = true;
        true
    }

    fn record_sibling_mask(&mut self, mask: [u64; 2]) {
        self.index.has_sibling_cond = true;
        record_mask(
            &mut self.index.structural_sibling_masks,
            MAX_STRUCTURAL_SIBLING_MASKS,
            mask,
            &mut self.index.has_unscoped_nth_or_sib,
        );
    }

    #[inline(never)]
    fn classify_attr_sharing(&mut self, ops: &[SelectorOp]) {
        for op in ops {
            match op {
                SelectorOp::Attr(attr) => self.record_attr_sharing(attr),
                SelectorOp::Tag { ns, .. }
                    if !matches!(ns, NamespaceMatch::Any | NamespaceMatch::Unprefixed) =>
                {
                    self.index.has_namespace_rules = true;
                }
                SelectorOp::Pseudo(PseudoClass::Lang(_)) => {
                    self.index.has_lang_rules = true;
                }
                SelectorOp::Is(list) | SelectorOp::Not(list) | SelectorOp::Has(list) => {
                    for branch in list.iter() {
                        self.classify_attr_sharing(&branch.ops);
                    }
                }
                SelectorOp::Pseudo(PseudoClass::Host(Some(list)))
                | SelectorOp::Pseudo(PseudoClass::HostContext(list)) => {
                    for branch in list.iter() {
                        self.classify_attr_sharing(&branch.ops);
                    }
                }
                SelectorOp::Pseudo(PseudoClass::Nth(nth)) => {
                    if let Some(list) = &nth.of {
                        for branch in list.iter() {
                            self.classify_attr_sharing(&branch.ops);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn record_attr_sharing(&mut self, attr: &AttrSelector) {
        let atom = self.atoms.intern_ascii_lowercase(&attr.name);
        let value = attr.value.as_deref().unwrap_or("");
        let known = &mut self.index.attr_predicates;
        let tests = self.index.attr_tests.entry(atom).or_default();
        let duplicate = tests.preds.iter().any(|&idx| {
            known.get(idx as usize).is_some_and(|pred| {
                pred.op == attr.op
                    && pred.case_insensitive == attr.case_insensitive
                    && pred.value == value
            })
        });
        if tests.by_value || duplicate {
            return;
        }
        if tests.preds.len() >= MAX_TESTS_PER_ATTR {
            tests.by_value = true;
            return;
        }
        tests.preds.push(known.len() as u32);
        known.push(AttrPredicate {
            attr: atom,
            op: attr.op,
            value: value.to_owned(),
            case_insensitive: attr.case_insensitive,
        });
        self.index.attr_key_hashed = known.len() > 64;
    }

    #[inline(never)]
    fn record_ancestor_keys(&mut self, ops: &[SelectorOp], nested: bool) {
        let mut in_ancestors = nested;
        for op in ops {
            match op {
                SelectorOp::Combinator(kind) if !nested => {
                    in_ancestors = matches!(kind, Combinator::Child | Combinator::Descendant);
                }
                SelectorOp::Combinator(_) => {}
                _ if in_ancestors => self.record_ancestor_op(op),
                // A list on the element itself can still name ancestors: ":where(.a > .b)".
                SelectorOp::Is(list) | SelectorOp::Not(list) => {
                    for branch in list.iter() {
                        self.record_ancestor_keys(&branch.ops, false);
                    }
                }
                SelectorOp::Pseudo(
                    PseudoClass::Host(Some(list)) | PseudoClass::HostContext(list),
                ) => {
                    for branch in list.iter() {
                        self.record_ancestor_keys(&branch.ops, true);
                    }
                }
                _ => {}
            }
        }
    }

    fn record_ancestor_op(&mut self, op: &SelectorOp) {
        match op {
            SelectorOp::Class(name) => {
                let atom = self.atoms.intern(name);
                self.index.ancestor_classes.insert(atom);
            }
            SelectorOp::Tag { name, .. } if !name.is_empty() => {
                let atom = self.atoms.intern_ascii_lowercase(name);
                self.index.ancestor_tags.insert(atom);
            }
            SelectorOp::Attr(_)
            | SelectorOp::Pseudo(
                PseudoClass::State(_) | PseudoClass::AnyLink | PseudoClass::Lang(_),
            ) => self.index.has_ancestor_attr_or_state = true,
            SelectorOp::Is(list) | SelectorOp::Not(list) | SelectorOp::Has(list) => {
                for branch in list.iter() {
                    self.record_ancestor_keys(&branch.ops, true);
                }
            }
            SelectorOp::Pseudo(PseudoClass::Host(Some(list)) | PseudoClass::HostContext(list)) => {
                for branch in list.iter() {
                    self.record_ancestor_keys(&branch.ops, true);
                }
            }
            SelectorOp::Pseudo(PseudoClass::Nth(nth)) => {
                if let Some(list) = &nth.of {
                    for branch in list.iter() {
                        self.record_ancestor_keys(&branch.ops, true);
                    }
                }
            }
            _ => {}
        }
    }

    fn finish(self) {
        let Self {
            index,
            atoms,
            mut normal_buckets,
            mut pseudo_buckets,
            presence,
            mut layers,
            layer_roots,
            limits,
            mut decl_tokens,
            mut scratch_shorthand,
            ..
        } = self;
        index.id = next_rule_index_id();
        index.atoms = atoms;
        assign_layer_ranks(&mut layers, &layer_roots);
        for meta in &mut index.rule_meta {
            if meta.layer_rank != NO_LAYER {
                meta.layer_rank = layers
                    .get(meta.layer_rank as usize)
                    .map_or(NO_LAYER, |node| node.rank);
            }
        }
        let atoms = &index.atoms;
        normal_buckets.finish_into(atoms, &mut index.normal);
        drop(normal_buckets);
        for (builder, out) in pseudo_buckets
            .iter_mut()
            .zip(index.pseudo_buckets.iter_mut())
        {
            builder.finish_into(atoms, out);
        }
        drop(pseudo_buckets);
        index.has_pseudo_rules = index.pseudo_buckets.iter().any(|bucket| !bucket.is_empty());
        index.has_unscoped_structural = index.has_unscoped_nth_or_sib;
        let mut track_ancestor_filter = !index.ancestor_tags.is_empty()
            || !index.ancestor_classes.is_empty()
            || index.has_ancestor_attr_or_state
            || !index.structural_ancestor_masks.is_empty()
            || !index.structural_ancestor_classes.is_empty()
            || !index.structural_ancestor_tags.is_empty()
            || !index.structural_ancestor_ids.is_empty()
            || index.has_structural_ancestor_exact
            || !index.scopes.is_empty()
            || !index.normal.universal_anc_rules().is_empty();
        let mut has_lazy_rules = false;
        let mut author_rule_count = 0u16;
        let mut rule_filters = Vec::with_capacity(index.rules.len());
        for (rule, meta) in index.rules.iter().zip(index.rule_meta.iter()) {
            has_lazy_rules |= meta.raw_decl().is_some();
            if meta.origin == Origin::Author {
                author_rule_count = author_rule_count.saturating_add(1);
            }
            if !track_ancestor_filter && selector_has_ancestor_mask(&rule.selector) {
                track_ancestor_filter = true;
            }
            rule_filters.push(RuleFilter::from_parts(rule, meta));
        }
        index.rule_filters = rule_filters;
        index.has_lazy_rules = has_lazy_rules;
        index.author_rule_count = author_rule_count;
        index.track_ancestor_filter = track_ancestor_filter;
        index.doc_presence_filtered = presence.is_some();
        index.feature_set_enabled = presence.is_none();
        index.has_non_inherited_inherit_keyword =
            scan_non_inherited_inherit(index, limits, &mut decl_tokens, &mut scratch_shorthand);
        index.shrink_to_fit();
    }
}

fn scan_non_inherited_inherit(
    index: &RuleIndex,
    limits: &StyleLimits,
    tokens: &mut Vec<Token>,
    scratch: &mut Vec<ExpandedDecl>,
) -> bool {
    index.rule_meta.iter().any(|meta| {
        if meta.origin == Origin::UserAgent {
            return false;
        }
        if let Some((_, start, end)) = meta.raw_decl() {
            let Some(text) = index.lazy_decl_arena.get(start as usize..end as usize) else {
                return false;
            };
            if !contains_substitution(text)
                && !text
                    .as_bytes()
                    .windows(7)
                    .any(|window| window.eq_ignore_ascii_case(b"inherit"))
            {
                return false;
            }
            let mut names = Vec::new();
            let mut arena = String::new();
            let mut custom = CustomNameSink::new(&mut names, 0, &mut arena);
            let mut out = Vec::new();
            parse_declarations_fast(text, limits, tokens, scratch, &mut out, &mut custom);
            tokens.clear();
            return decls_parent_dependent(&out, &arena);
        }
        let start = meta.decl_start as usize;
        let end = start.saturating_add(meta.decl_len as usize);
        index
            .decls
            .get(start..end)
            .is_some_and(|decls| decls_parent_dependent(decls, &index.decl_arena))
    })
}

fn decls_parent_dependent(decls: &[IndexedDecl], arena: &str) -> bool {
    decls.iter().any(|decl| {
        let value = decl.value.get(arena).unwrap_or("");
        decl_is_parent_dependent(decl.property, decl.compiled, value)
    })
}

pub(crate) fn decl_is_parent_dependent(
    property: PropertyId,
    compiled: CompiledValue,
    value: &str,
) -> bool {
    if property_meta(property).inherited {
        return false;
    }
    match compiled {
        CompiledValue::Wide(CssWideKeyword::Inherit) => true,
        CompiledValue::Raw | CompiledValue::RawNoVar => {
            parse_css_wide(value) == Some(CssWideKeyword::Inherit) || contains_substitution(value)
        }
        _ => false,
    }
}

fn selector_has_ancestor_mask(selector: &CompiledSelector) -> bool {
    if selector.ancestor_hash_mask != [0, 0] {
        return true;
    }
    selector.ops.iter().any(|op| match op {
        SelectorOp::Is(list) | SelectorOp::Not(list) | SelectorOp::Has(list) => {
            list.iter().any(selector_has_ancestor_mask)
        }
        SelectorOp::Pseudo(PseudoClass::Nth(nth)) => nth
            .of
            .as_deref()
            .is_some_and(|list| list.iter().any(selector_has_ancestor_mask)),
        SelectorOp::Pseudo(PseudoClass::Host(Some(list)))
        | SelectorOp::Pseudo(PseudoClass::HostContext(list)) => {
            list.iter().any(selector_has_ancestor_mask)
        }
        _ => false,
    })
}

fn assign_layer_ranks(layers: &mut [LayerNode], roots: &[u32]) {
    let mut next_rank = 0u16;
    for &root in roots {
        next_rank = rank_layer_subtree(layers, root, next_rank);
    }
}

fn rank_layer_subtree(layers: &mut [LayerNode], node: u32, mut next: u16) -> u16 {
    let children = layers
        .get_mut(node as usize)
        .map(|entry| std::mem::take(&mut entry.children))
        .unwrap_or_default();
    for child in children {
        next = rank_layer_subtree(layers, child, next);
    }
    if let Some(entry) = layers.get_mut(node as usize) {
        entry.rank = next;
        next = next.saturating_add(1);
    }
    next
}

/// Records a structural hash mask, flagging overflow once the cap is reached.
fn record_mask(list: &mut Vec<[u64; 2]>, max: usize, mask: [u64; 2], overflow: &mut bool) {
    if list.contains(&mask) {
        return;
    }
    if list.len() < max {
        list.push(mask);
        return;
    }
    *overflow = true;
}

fn is_class_or_style_attr(name: &str) -> bool {
    name.eq_ignore_ascii_case("class") || name.eq_ignore_ascii_case("style")
}

fn has_direct_scope(op: &SelectorOp) -> bool {
    match op {
        SelectorOp::Class(_) | SelectorOp::Id(_) => true,
        SelectorOp::Tag { name, .. } => !name.is_empty(),
        SelectorOp::Attr(attr) => !is_class_or_style_attr(&attr.name[..]),
        SelectorOp::Pseudo(PseudoClass::Root) => true,
        _ => false,
    }
}

fn hash_scope_op(op: &SelectorOp, mask: &mut [u64; 2]) {
    match op {
        SelectorOp::Id(id) => set_mask_bit(mask, hash_str(id)),
        SelectorOp::Class(class) => set_mask_bit(mask, hash_str(class)),
        SelectorOp::Tag { name, .. } if !name.is_empty() => {
            with_ascii_lower(name, |lower| set_mask_bit(mask, hash_str(lower)));
        }
        _ => {}
    }
}

fn sibling_hash_mask(compound: &[SelectorOp]) -> [u64; 2] {
    let mut mask = [0u64; 2];
    for op in compound {
        hash_scope_op(op, &mut mask);
    }
    mask
}

fn compound_ancestor_mask(ops: &[SelectorOp]) -> [u64; 2] {
    let mut mask = [0u64; 2];
    let mut in_ancestors = false;
    for op in ops {
        match op {
            SelectorOp::Combinator(Combinator::Child | Combinator::Descendant) => {
                in_ancestors = true;
            }
            SelectorOp::Combinator(_) => in_ancestors = false,
            _ if in_ancestors => hash_scope_op(op, &mut mask),
            _ => {}
        }
    }
    mask
}

fn rightmost_compound(ops: &[SelectorOp]) -> &[SelectorOp] {
    let end = ops
        .iter()
        .position(|op| matches!(op, SelectorOp::Combinator(_)))
        .unwrap_or(ops.len());
    ops.get(..end).unwrap_or(&[])
}

fn pseudo_slot_for(pseudo: Option<PseudoElement>) -> Option<usize> {
    match pseudo {
        Some(PseudoElement::Before) => Some(0),
        Some(PseudoElement::After) => Some(1),
        Some(PseudoElement::Marker) => Some(2),
        _ => None,
    }
}

fn is_unconditional_universal(rule: &IndexedRule, meta: &RuleMeta) -> bool {
    meta.scope_id().is_none()
        && meta.container_query_id().is_none()
        && rule.requires_state.is_empty()
        && rule.selector.ops.len() == 1
        && matches!(rule.selector.ops.first(), Some(SelectorOp::Universal))
}

#[inline(never)]
fn is_root_or_host_only(sel: &CompiledSelector) -> bool {
    let compound = rightmost_compound(&sel.ops);
    let has_root = |ops: &[SelectorOp]| {
        rightmost_compound(ops)
            .iter()
            .any(|op| matches!(op, SelectorOp::Pseudo(PseudoClass::Root)))
    };
    let root = has_root(&sel.ops)
        || compound.iter().any(|op| match op {
            SelectorOp::Is(branches) => {
                !branches.is_empty() && branches.iter().all(|branch| has_root(&branch.ops))
            }
            _ => false,
        });
    let host = compound
        .iter()
        .any(|op| matches!(op, SelectorOp::Pseudo(PseudoClass::Host(_))));
    let context = compound
        .iter()
        .any(|op| matches!(op, SelectorOp::Pseudo(PseudoClass::HostContext(_))));
    root || (host && !context)
}

fn is_child_nth(kind: &NthKind) -> bool {
    matches!(kind, NthKind::Child | NthKind::LastChild)
}

fn is_pos_only_pseudo(pseudo: &PseudoClass) -> bool {
    match pseudo {
        PseudoClass::FirstChild
        | PseudoClass::LastChild
        | PseudoClass::OnlyChild
        | PseudoClass::Empty
        | PseudoClass::Root => true,
        PseudoClass::Nth(nth) => {
            nth.of.is_none() && is_child_nth(&nth.kind) && nth.anb.a == 0 && nth.anb.b == 1
        }
        _ => false,
    }
}

fn is_hard_pseudo(pseudo: &PseudoClass) -> bool {
    match pseudo {
        PseudoClass::FirstOfType | PseudoClass::LastOfType | PseudoClass::OnlyOfType => true,
        PseudoClass::Nth(nth) if nth.of.is_some() => true,
        PseudoClass::Nth(nth) => {
            let trivial = (nth.anb.a == 0 && nth.anb.b == 1) || (nth.anb.a == 1 && nth.anb.b <= 1);
            !(is_child_nth(&nth.kind) && trivial)
        }
        _ => false,
    }
}

fn list_has_hard(list: &[CompiledSelector]) -> (bool, bool) {
    let mut pos_only = false;
    let mut hard = false;
    for selector in list {
        let (sel_pos, sel_hard) = compound_hard_flags(&selector.ops);
        pos_only |= sel_pos;
        hard |= sel_hard;
    }
    (pos_only, hard)
}

fn compound_hard_flags(ops: &[SelectorOp]) -> (bool, bool) {
    let mut pos_only = false;
    let mut hard = false;
    for op in ops {
        match op {
            SelectorOp::Combinator(Combinator::NextSibling | Combinator::SubsequentSibling) => {
                hard = true;
            }
            SelectorOp::Pseudo(pseudo) => {
                pos_only |= is_pos_only_pseudo(pseudo);
                hard |= is_hard_pseudo(pseudo);
            }
            SelectorOp::Has(_) => hard = true,
            SelectorOp::Is(list) | SelectorOp::Not(list) => {
                let (list_pos, list_hard) = list_has_hard(list);
                pos_only |= list_pos;
                hard |= list_hard;
            }
            _ => {}
        }
    }
    (pos_only, hard)
}

fn pack_buckets(
    pending: FxHashMap<AtomId, u32>,
    links: &[(u32, u32)],
    atoms: &AtomTable,
    bucket_rules: &mut Vec<u32>,
    scratch: &mut Vec<u32>,
) -> BucketRanges {
    let seed = next_hash_seed();
    let mut entries = Vec::with_capacity(pending.len());
    for (atom, head) in pending {
        scratch.clear();
        let mut link = head;
        while link != 0 {
            let Some(&(idx, next)) = links.get((link - 1) as usize) else {
                break;
            };
            scratch.push(idx);
            link = next;
        }
        let start = bucket_rules.len() as u32;
        bucket_rules.extend(scratch.iter().rev().copied());
        entries.push(BucketEntry {
            hash: seeded_hash(seed, atoms.resolve(atom)),
            atom,
            start,
        });
    }
    BucketRanges::new(entries, bucket_rules.len() as u32, seed)
}

#[inline(never)]
fn parse_selectors_into(
    text: &str,
    limits: &StyleLimits,
    namespaces: &crate::selectors::NamespaceMap,
    presence: Option<&DocPresence>,
    out: &mut Vec<CompiledSelector>,
) -> bool {
    if parse_selector_list_with_namespaces_into(text, limits, namespaces, out).is_err() {
        return false;
    }
    out.retain(keep_supported_pseudo);
    if let Some(presence) = presence {
        out.retain(|selector| crate::selectors::selector_passes_presence(selector, presence));
    }
    true
}

fn keep_supported_pseudo(selector: &CompiledSelector) -> bool {
    matches!(
        selector.pseudo_element,
        None | Some(PseudoElement::Before | PseudoElement::After | PseudoElement::Marker)
    )
}

fn bloom_intersection(selectors: &[CompiledSelector]) -> [u64; 2] {
    selectors
        .iter()
        .map(|selector| selector.doc_bloom_mask)
        .reduce(|[a0, a1], [b0, b1]| [a0 & b0, a1 & b1])
        .unwrap_or([0; 2])
}

fn is_content_boundary(byte: u8) -> bool {
    matches!(byte, b';' | b'{' | b'/') || byte.is_ascii_whitespace()
}

#[cold]
#[inline(never)]
fn decl_block_may_have_content(src: &str) -> bool {
    if src.contains("/*") || src.contains('\\') {
        return true;
    }
    let bytes = src.as_bytes();
    (0..bytes.len().saturating_sub(6)).any(|offset| {
        let prev_ok = offset == 0 || is_content_boundary(bytes[offset - 1]);
        if !prev_ok || !bytes[offset..offset + 7].eq_ignore_ascii_case(b"content") {
            return false;
        }
        let mut pos = offset + 7;
        while bytes.get(pos).is_some_and(|b| b.is_ascii_whitespace()) {
            pos += 1;
        }
        bytes.get(pos) == Some(&b':')
    })
}

fn simple_class_or_id(raw: &str) -> Option<&str> {
    let bytes = raw.as_bytes();
    let first = *bytes.first()?;
    if first != b'.' && first != b'#' {
        return None;
    }
    let name = raw.get(1..)?;
    let mut chars = name.bytes();
    let start = chars.next()?;
    if !is_css_ident_byte(start) || start.is_ascii_digit() {
        return None;
    }
    if !chars.all(is_css_ident_byte) {
        return None;
    }
    Some(name)
}

fn is_css_ident_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_' || byte >= 0x80
}

fn atom_flag_matches(atoms: &AtomTable, flags: &[u8], flag: u8, value: &str, quirks: bool) -> bool {
    if flags.is_empty() {
        return false;
    }
    if !quirks {
        return atoms
            .get(value)
            .and_then(|atom| flags.get(atom.as_u32() as usize))
            .is_some_and(|bits| bits & flag != 0);
    }
    flags.iter().enumerate().any(|(index, &bits)| {
        bits & flag != 0
            && atoms
                .resolve(AtomId(index as u32))
                .eq_ignore_ascii_case(value)
    })
}

fn scope_matcher_simple<D: DomView>(
    dom: &D,
    node: NodeId,
    matcher: &ScopeMatcher,
    atoms: &AtomTable,
    quirks: bool,
) -> bool {
    let tag_hit = dom.tag_name(node).is_some_and(|tag| {
        with_ascii_lower(tag, |lower| {
            atom_flag_matches(
                atoms,
                &matcher.simple_atom_flags,
                SIMPLE_TAG_FLAG,
                lower,
                false,
            )
        })
    });
    let id_hit = dom.id_str(node).is_some_and(|id| {
        atom_flag_matches(
            atoms,
            &matcher.simple_atom_flags,
            SIMPLE_ID_FLAG,
            id,
            quirks,
        )
    });
    let mut class_hit = false;
    dom.for_each_class(node, &mut |class| {
        class_hit |= atom_flag_matches(
            atoms,
            &matcher.simple_atom_flags,
            SIMPLE_CLASS_FLAG,
            class,
            quirks,
        );
    });
    tag_hit || id_hit || class_hit
}

pub(crate) fn with_ascii_lower<R>(text: &str, f: impl FnOnce(&str) -> R) -> R {
    if !text.bytes().any(|b| b.is_ascii_uppercase()) {
        return f(text);
    }
    let bytes = text.as_bytes();
    if bytes.len() <= 64 {
        let mut buf = [0u8; 64];
        for (slot, &byte) in buf.iter_mut().zip(bytes) {
            *slot = byte.to_ascii_lowercase();
        }
        if let Ok(lower) = std::str::from_utf8(&buf[..bytes.len()]) {
            return f(lower);
        }
    }
    f(&text.to_ascii_lowercase())
}

fn selector_is_trivial_single(selector: &CompiledSelector, ctx: &RuleCtx<'_>) -> bool {
    let plain = selector.pseudo_element.is_none()
        && ctx.scope_id.is_none()
        && ctx.container_query.is_none();
    plain
        && matches!(
            &selector.ops[..],
            [SelectorOp::Class(_)]
                | [SelectorOp::Id(_)]
                | [SelectorOp::Universal]
                | [SelectorOp::Tag {
                    ns: NamespaceMatch::Any | NamespaceMatch::Unprefixed,
                    ..
                }]
        )
}

fn rightmost_compound_state(ops: &[SelectorOp]) -> ElementState {
    ops.iter()
        .take_while(|op| !matches!(op, SelectorOp::Combinator(_)))
        .filter_map(|op| match op {
            SelectorOp::Pseudo(PseudoClass::State(bits)) => Some(*bits),
            _ => None,
        })
        .fold(ElementState::EMPTY, ElementState::union)
}

pub(crate) fn take_paren_group(s: &str) -> Option<(&str, &str)> {
    s.strip_prefix('(')?;
    let (mut depth, mut quote) = (1u32, 0u8);
    for (index, &byte) in s.as_bytes().iter().enumerate().skip(1) {
        if quote != 0 {
            quote = if byte == quote { 0 } else { quote };
            continue;
        }
        match byte {
            b'"' | b'\'' => quote = byte,
            b'(' => depth += 1,
            b')' if depth == 1 => return Some((s.get(1..index)?, s.get(index + 1..)?)),
            b')' => depth -= 1,
            _ => {}
        }
    }
    None
}

const MAX_FLATTENED_PARTS: usize = 1024;
const MAX_FLATTENED_SELECTOR_BYTES: usize = 1 << 20;
const MAX_STRUCTURAL_ANCESTOR_MASKS: usize = 256;
const MAX_STRUCTURAL_SIBLING_MASKS: usize = 256;

fn nested_selector_text<'t>(ctx: &RuleCtx<'_>, raw: &'t str) -> Option<Cow<'t, str>> {
    match ctx.parent {
        Some(parent) => flatten_nested_selector(parent, raw).map(Cow::Owned),
        None => Some(Cow::Borrowed(raw)),
    }
}

fn prepare_selector<'t>(text: Cow<'t, str>, scoped: bool) -> Cow<'t, str> {
    if scoped {
        Cow::Owned(scope_selector_text(&text))
    } else {
        text
    }
}

fn scope_selector_text(text: &str) -> String {
    let mut out = String::new();
    for (index, part) in split_commas(text).into_iter().enumerate() {
        if index > 0 {
            out.push_str(", ");
        }
        let (rewritten, anchored) = rewrite_nesting(part);
        if !anchored {
            out.push_str(":where(:scope) ");
        }
        out.push_str(&rewritten);
    }
    out
}

fn rewrite_nesting(part: &str) -> (String, bool) {
    let bytes = part.as_bytes();
    let mut out = String::with_capacity(part.len() + 8);
    let (mut anchored, mut bracket, mut quote) = (false, 0u32, 0u8);
    let mut i = 0usize;
    while let Some(&b) = bytes.get(i) {
        let Some(ch) = part.get(i..).and_then(|s| s.chars().next()) else {
            break;
        };
        if quote != 0 {
            if b == quote {
                quote = 0;
            }
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        match b {
            b'"' | b'\'' => {
                quote = b;
                out.push(ch);
            }
            b'[' => {
                bracket += 1;
                out.push('[');
            }
            b']' => {
                bracket = bracket.saturating_sub(1);
                out.push(']');
            }
            b'&' if bracket == 0 => {
                out.push_str(":scope");
                anchored = true;
            }
            b':' if bracket == 0 => {
                anchored |= bytes
                    .get(i..i + 6)
                    .is_some_and(|w| w.eq_ignore_ascii_case(b":scope"));
                out.push(':');
            }
            _ => out.push(ch),
        }
        i += ch.len_utf8();
    }
    (out, anchored)
}

fn flatten_nested_selector(parent: &str, child: &str) -> Option<String> {
    let mut out = String::new();
    if !flatten_nested_selector_into(parent, child, &mut out) {
        return None;
    }
    Some(out)
}

fn flatten_nested_selector_into(parent: &str, child: &str, out: &mut String) -> bool {
    let (parents, children) = (split_commas(parent), split_commas(child));
    let mut total = 0usize;
    let mut parts = 0usize;
    for p in &parents {
        for c in &children {
            if parts >= MAX_FLATTENED_PARTS {
                break;
            }
            if parts > 0 {
                total += 2;
            }
            let (replaced, has_amp) = scan_flattened_child(p, c, |_| {});
            total += if has_amp {
                replaced
            } else {
                p.len() + 1 + c.len()
            };
            if total > MAX_FLATTENED_SELECTOR_BYTES {
                return false;
            }
            parts += 1;
        }
    }
    out.clear();
    out.reserve(total);
    let mut parts = 0usize;
    for p in &parents {
        for c in &children {
            if parts >= MAX_FLATTENED_PARTS {
                break;
            }
            if parts > 0 {
                out.push_str(", ");
            }
            let (_, has_amp) = scan_flattened_child(p, c, |_| {});
            if has_amp {
                scan_flattened_child(p, c, |segment| out.push_str(segment));
            } else {
                out.push_str(p);
                out.push(' ');
                out.push_str(c);
            }
            parts += 1;
        }
    }
    true
}

// Copies strings, escapes and comments verbatim and replaces bare `&` with `parent`.
fn scan_flattened_child(parent: &str, child: &str, mut emit: impl FnMut(&str)) -> (usize, bool) {
    let bytes = child.as_bytes();
    let mut len = 0usize;
    let mut has_amp = false;
    let mut segment = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let byte = bytes[i];
        if byte == b'\\' {
            i = next_char_index(child, i + 1);
        } else if byte == b'"' || byte == b'\'' {
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i = next_char_index(child, i + 1);
                } else if bytes[i] == byte {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
        } else if byte == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            while i < bytes.len() {
                if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
                    i += 2;
                    break;
                }
                i += 1;
            }
        } else if byte == b'&' {
            if segment < i {
                let text = child.get(segment..i).unwrap_or("");
                emit(text);
                len += text.len();
            }
            emit(parent);
            len += parent.len();
            has_amp = true;
            i += 1;
            segment = i;
        } else {
            i += 1;
        }
    }
    if segment < bytes.len() {
        let text = child.get(segment..).unwrap_or("");
        emit(text);
        len += text.len();
    }
    (len, has_amp)
}

fn next_char_index(text: &str, index: usize) -> usize {
    match text.get(index..).and_then(|rest| rest.chars().next()) {
        Some(ch) => index + ch.len_utf8(),
        None => text.len(),
    }
}

fn split_commas(s: &str) -> Vec<&str> {
    let (mut parts, mut start, mut depth, mut quote) = (Vec::new(), 0usize, 0i32, 0u8);
    for (index, &byte) in s.as_bytes().iter().enumerate() {
        if quote != 0 {
            quote = if byte == quote { 0 } else { quote };
            continue;
        }
        match byte {
            b'"' | b'\'' => quote = byte,
            b'(' | b'[' => depth += 1,
            b')' | b']' => depth -= 1,
            b',' if depth == 0 => {
                parts.push(trim_css(s.get(start..index).unwrap_or("")));
                start = index + 1;
            }
            _ => {}
        }
    }
    parts.push(trim_css(s.get(start..).unwrap_or("")));
    parts
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom::DefaultMediaEnv;
    use crate::selectors::RightmostKeyRef;

    fn pending(name: &str, value: &str) -> (Vec<IndexedDecl>, String) {
        let limits = StyleLimits::default();
        let mut out = Vec::new();
        let mut names = Vec::new();
        let mut arena = String::new();
        let mut sink = CustomNameSink::new(&mut names, 0, &mut arena);
        expand_raw_decl(name, value, false, &limits, &mut out, &mut sink);
        (out, arena)
    }

    /// Declaration fields with each value text resolved from its arena.
    fn decl_views(
        decls: &[IndexedDecl],
        arena: &str,
    ) -> Vec<(PropertyId, String, bool, Option<ShorthandId>, CompiledValue)> {
        decls
            .iter()
            .map(|decl| {
                let value = decl.value.get(arena).unwrap_or("").to_owned();
                (
                    decl.property,
                    value,
                    decl.important,
                    decl.pending_shorthand,
                    decl.compiled,
                )
            })
            .collect()
    }

    fn index_for(css: &str) -> RuleIndex {
        build_rule_index(
            "",
            &[css],
            &DefaultMediaEnv::default(),
            &StyleLimits::default(),
        )
    }

    fn lazy_decls(index: &RuleIndex, raw: (u16, u32, u32)) -> String {
        let limits = StyleLimits::default();
        let mut scratch = Vec::new();
        let mut out = Vec::new();
        let mut names = Vec::new();
        let mut arena = String::new();
        let mut sink = CustomNameSink::new(&mut names, 0, &mut arena);
        index.compile_lazy_decls(raw, &limits, &mut scratch, &mut out, &mut sink);
        let names: Vec<&str> = names
            .iter()
            .map(|span| span.get(&arena).unwrap_or(""))
            .collect();
        format!("{:?} / {names:?}", decl_views(&out, &arena))
    }

    #[test]
    fn flatten_nested_selector_limits_size_and_preserves_strings() {
        let long = format!(".{}", "a".repeat(1000));
        let child = "& ".repeat(2000);
        assert!(flatten_nested_selector(&long, &child).is_none());
        assert_eq!(
            flatten_nested_selector(".card", r#"[href*="a&b"]"#).as_deref(),
            Some(r#".card [href*="a&b"]"#)
        );
        assert_eq!(
            flatten_nested_selector(".card", r#"& [href*="a&b"]"#).as_deref(),
            Some(r#".card [href*="a&b"]"#)
        );
        assert_eq!(
            flatten_nested_selector(".card", r#".a\&b"#).as_deref(),
            Some(r#".card .a\&b"#)
        );
        assert_eq!(
            flatten_nested_selector(".card", "&:hover").as_deref(),
            Some(".card:hover")
        );
    }

    #[test]
    fn lazy_decls_reuse_the_token_buffer() {
        let css = ".a { content: \"a;b\"; width: calc(1px + 2px) } .b { color: rgb(1, 2, 3) }";
        let index = index_for(css);
        let raws: Vec<(u16, u32, u32)> = index
            .rule_meta
            .iter()
            .filter_map(|meta| meta.raw_decl())
            .collect();
        assert_eq!(raws.len(), 2);
        let first = lazy_decls(&index, raws[0]);
        let second = lazy_decls(&index, raws[1]);
        assert!(first.contains("Content") && second.contains("Color"));
        assert_eq!(lazy_decls(&index, raws[0]), first);
        assert_eq!(lazy_decls(&index, raws[1]), second);
    }

    #[test]
    fn fast_declarations_match_parser() {
        let src = "color: red !important; margin: 10px 20px; --x: 1; display: flex ! IMPORTANT ;";
        let limits = StyleLimits::default();
        let (mut fast, mut t, mut slow) = (Vec::new(), Vec::new(), Vec::new());
        let (mut fa, mut fb) = (Vec::new(), Vec::new());
        let (mut ra, mut rb) = (String::new(), String::new());
        let mut tokens = Vec::new();
        let mut a = CustomNameSink::new(&mut fa, 0, &mut ra);
        let mut b = CustomNameSink::new(&mut fb, 0, &mut rb);
        parse_declarations_fast(src, &limits, &mut tokens, &mut t, &mut fast, &mut a);
        for decl in crate::syntax::parse_declaration_list(src, &limits) {
            let name = decl.name_span.slice(src);
            let value = decl.value_span.slice(src);
            let important = decl.important;
            expand_raw_decl_into(name, value, important, &limits, &mut t, &mut slow, &mut b);
        }
        assert_eq!(decl_views(&fast, &ra), decl_views(&slow, &rb));
    }

    fn declarations_fast(src: &str) -> (Vec<IndexedDecl>, String) {
        let limits = StyleLimits::default();
        let mut tokens = Vec::new();
        let mut tmp = Vec::new();
        let mut out = Vec::new();
        let mut names = Vec::new();
        let mut arena = String::new();
        let mut sink = CustomNameSink::new(&mut names, 0, &mut arena);
        parse_declarations_fast(src, &limits, &mut tokens, &mut tmp, &mut out, &mut sink);
        (out, arena)
    }

    #[test]
    fn full_parser_fallback_keeps_each_custom_name_once() {
        let limits = StyleLimits::default();
        let (mut tmp, mut out, mut names) = (Vec::new(), Vec::new(), Vec::new());
        let mut arena = String::new();
        let mut sink = CustomNameSink::new(&mut names, 0, &mut arena);
        let src = "--a: 1; --b: 2; width: calc(1px + 2px)";
        let mut tokens = Vec::new();
        parse_declarations_fast(src, &limits, &mut tokens, &mut tmp, &mut out, &mut sink);
        let ids: Vec<u32> = out.iter().take(2).map(|decl| decl.custom_id).collect();
        assert_eq!(ids, [0, 1]);
        let resolved: Vec<&str> = names
            .iter()
            .map(|span| span.get(&arena).unwrap_or(""))
            .collect();
        assert_eq!(resolved, ["--a", "--b"]);
        assert_eq!(out[0].value.get(&arena), Some("1"));
        assert_eq!(out[1].value.get(&arena), Some("2"));
    }

    #[test]
    fn fast_declarations_roll_back_on_late_fallback_byte() {
        let src = "color: red; filter: blur(2px); display: flex";
        let (decls, arena) = declarations_fast(src);
        let properties: Vec<PropertyId> = decls.iter().map(|decl| decl.property).collect();
        assert_eq!(properties[0], PropertyId::Color);
        assert_eq!(properties[1], PropertyId::Filter);
        assert_eq!(properties[2], PropertyId::Display);
        assert_eq!(decls[0].value.get(&arena), Some(""));
        assert_eq!(decls[1].value.get(&arena), Some("blur(2px)"));
        assert_eq!(decls[2].value.get(&arena), Some(""));
    }

    #[test]
    fn fast_declarations_match_parser_on_damaged_blocks() {
        let limits = StyleLimits::default();
        for src in [
            ";;color:red;;",
            "color red; display: flex",
            "a:b:c; x:;",
            "margin: 1px; ; padding: 2px",
            "color: red !important; display: flex",
            "color: red ! important; --a: 1 !  IMPORTANT ; --b:2",
        ] {
            let (fast, fast_arena) = declarations_fast(src);
            let mut tmp = Vec::new();
            let mut slow = Vec::new();
            let mut names = Vec::new();
            let mut slow_arena = String::new();
            let mut sink = CustomNameSink::new(&mut names, 0, &mut slow_arena);
            for decl in crate::syntax::parse_declaration_list(src, &limits) {
                let name = decl.name_span.slice(src);
                let value = decl.value_span.slice(src);
                let important = decl.important;
                expand_raw_decl_into(
                    name, value, important, &limits, &mut tmp, &mut slow, &mut sink,
                );
            }
            assert_eq!(
                decl_views(&fast, &fast_arena),
                decl_views(&slow, &slow_arena),
                "source: {src:?}"
            );
        }
    }

    #[test]
    fn contains_substitution_matches_window_scan() {
        fn reference(value: &str) -> bool {
            value.as_bytes().windows(4).any(|window| {
                window[3] == b'('
                    && (window[..3].eq_ignore_ascii_case(b"var")
                        || window[..3].eq_ignore_ascii_case(b"env"))
            })
        }
        let cases = [
            "",
            "a",
            "var",
            "var(",
            "VAR(--x)",
            "env(safe-area-inset-top)",
            "ENV(x)",
            "calc(1px + var(--w))",
            "((var(x))",
            "((((((((",
            "12345678var(x)",
            "1234567890123456VAR(--y)",
            "1234567890123456789012345678901234567890env(z)",
            "1234567890123456789012345678901234567890envz",
            "color: red; background: url(x.png)",
            "content: \"vär(--x)\"",
            "日本語var(--x)",
            "日本語テキストのみ",
            "varx(1) envx(2) foo(var(--a), env(--b))",
            "((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((",
        ];
        for case in cases {
            assert_eq!(
                contains_substitution(case),
                reference(case),
                "case: {case:?}"
            );
        }
        let mut buf = String::new();
        for len in 0..80 {
            for prefix in ["", "v", "va", "var", "e", "en", "env", "x"] {
                buf.clear();
                buf.push_str(&"z".repeat(len));
                buf.push_str(prefix);
                buf.push('(');
                assert_eq!(contains_substitution(&buf), reference(&buf), "len: {len}");
            }
        }
    }

    #[test]
    fn pending_substitution_shorthand_expands_to_longhands() {
        let (decls, arena) = pending("border", "var(--w) solid var(--c)");
        assert_eq!(decls.len(), 12);
        for decl in &decls {
            assert_eq!(decl.value.get(&arena), Some("var(--w) solid var(--c)"));
            assert_eq!(decl.pending_shorthand, Some(ShorthandId::Border));
            assert_eq!(decl.custom_id, 0);
        }
        assert_eq!(decls[0].property, PropertyId::BorderTopWidth);
        let (env, env_arena) = pending("margin", "ENV(safe-area-inset-top)");
        assert_eq!(env.len(), 4);
        assert_eq!(env[0].pending_shorthand, Some(ShorthandId::Margin));
        assert_eq!(
            env[0].value.get(&env_arena),
            Some("ENV(safe-area-inset-top)")
        );
        let (normal, normal_arena) = pending("margin", "1px");
        assert_eq!(normal.len(), 4);
        assert_eq!(normal[0].pending_shorthand, None);
        assert_eq!(normal[0].value.get(&normal_arena), Some(""));
        let (custom, custom_arena) = pending("--x", "var(--y)");
        assert_eq!(custom.len(), 1);
        assert_eq!(custom[0].property, PropertyId::Custom);
        assert_eq!(custom[0].pending_shorthand, None);
        assert_eq!(custom[0].value.get(&custom_arena), Some("var(--y)"));
    }

    #[test]
    fn custom_decl_ids_index_the_name_table() {
        let limits = StyleLimits::default();
        let (mut names, mut decls, mut tmp) = (Vec::new(), Vec::new(), Vec::new());
        let mut arena = String::new();
        let mut sink = CustomNameSink::new(&mut names, 1, &mut arena);
        expand_raw_decl_into("--a", "1", false, &limits, &mut tmp, &mut decls, &mut sink);
        expand_raw_decl_into("--b", "2", false, &limits, &mut tmp, &mut decls, &mut sink);
        let resolved: Vec<&str> = names
            .iter()
            .map(|span| span.get(&arena).unwrap_or(""))
            .collect();
        assert_eq!(resolved, ["--a", "--b"]);
        assert_eq!((decls[0].custom_id, decls[1].custom_id), (1, 2));
        assert_eq!(decls[0].value.get(&arena), Some("1"));
        assert_eq!(decls[1].value.get(&arena), Some("2"));
        let mut eager_arena = String::new();
        let eager = [push_text(&mut eager_arena, "--zero").expect("arena has room")];
        let tables = CustomNames {
            eager: &eager,
            lazy: &names,
            eager_arena: &eager_arena,
            lazy_arena: &arena,
        };
        assert_eq!(tables.get(0), Some("--zero"));
        assert_eq!(tables.get(1), Some("--a"));
        assert_eq!(tables.get(2), Some("--b"));
        assert_eq!(tables.get(3), None);
        // A span outside its arena resolves to no name rather than wrong text.
        let stale = CustomNames {
            eager: &eager,
            lazy: &names,
            eager_arena: "",
            lazy_arena: "",
        };
        assert_eq!(stale.get(0), None);
        assert_eq!(stale.get(1), None);
    }

    #[test]
    fn decl_block_content_keyword_detection() {
        let css = "box-sizing: content-box; align-content: center; width: fit-content;";
        assert!(!decl_block_may_have_content(css));
        assert!(decl_block_may_have_content("color: red; content: \"\";"));
        assert!(decl_block_may_have_content("CONTENT : none"));
        assert!(decl_block_may_have_content("content/*c*/: \"hi\""));
        assert!(decl_block_may_have_content("c\\6f ntent: \"hi\""));
        assert!(decl_block_may_have_content("\x0ccontent: \"hi\""));
    }

    #[test]
    fn scope_missing_limit_still_applies_without_limit() {
        use crate::dom::{DomView, TestDom};
        let mut dom = TestDom::new();
        let root = dom.root();
        let card = dom.create_element("div");
        dom.set_attr(card, "class", "card");
        dom.append_child(root, card);
        let presence = crate::selectors::scan_doc_presence(&dom);
        let css = "@scope (.card) to (.stop) { p { color: red } }";
        let index = build_rule_index_with_presence(
            "",
            &[css],
            &DefaultMediaEnv::default(),
            &StyleLimits::default(),
            Some(&presence),
        );
        assert_eq!(index.scopes.len(), 1);
        assert!(index.scopes[0].limit.is_none());
        let invalid = "@scope (.card) to (p >) { p { color: red } }";
        let index = build_rule_index_with_presence(
            "",
            &[invalid],
            &DefaultMediaEnv::default(),
            &StyleLimits::default(),
            Some(&presence),
        );
        assert!(index.scopes.is_empty());
    }

    #[test]
    fn nested_layers_rank_before_parent_and_later_siblings() {
        let css = "@layer a, b; @layer a { @layer s { div { color: red } } } \
                   @layer b { div { color: blue } }";
        let index = index_for(css);
        assert_eq!(index.rules.len(), 2);
        assert!(index.rule_meta[0].layer_rank < index.rule_meta[1].layer_rank);
        let nested = index_for("@layer a { @layer s { div { color: red } } div { color: blue } }");
        assert_eq!(nested.rules.len(), 2);
        assert!(nested.rule_meta[0].layer_rank < nested.rule_meta[1].layer_rank);
        let sibling = index_for("@layer a { div { color: blue } } @layer b { div { color: red } }");
        assert_eq!(sibling.rules.len(), 2);
        assert!(sibling.rule_meta[0].layer_rank < sibling.rule_meta[1].layer_rank);
    }

    #[test]
    fn csr_buckets_answer_element_lookups() {
        let css = "#main { color: red } .box { color: blue } .box { color: green } DIV { width: 1px } * { opacity: 1 } [data-x] { height: 2px }";
        let index = build_rule_index(
            "",
            &[css],
            &DefaultMediaEnv::default(),
            &StyleLimits::default(),
        );
        assert_eq!(index.rules_for_id("main").len(), 1);
        assert_eq!(index.rules_for_class("box").len(), 2);
        assert_eq!(index.rules_for_tag("div").len(), 1);
        assert!(index.rules_for_tag("DIV").is_empty());
        assert!(index.rules_for_id("missing").is_empty());
        assert!(index.rules_for_class("missing").is_empty());
        assert!(index.rules_for_tag("missing").is_empty());
        assert_eq!(index.universal_rules().len(), 1);
        assert_eq!(index.normal.by_attr.len(), 1);
        let first = index.rules_for_class("box")[0] as usize;
        let second = index.rules_for_class("box")[1] as usize;
        assert!(first < second);
        assert_eq!(
            index.rules[first].selector.rightmost_key(),
            RightmostKeyRef::Class("box")
        );
    }

    #[test]
    fn bucket_ranges_lookups_verify_case_and_attrs() {
        let css = ".Box { color: red } .box { color: blue } [data-x] { width: 1px }";
        let index = index_for(css);
        assert_eq!(index.rules_for_class("Box").len(), 1);
        assert_eq!(index.rules_for_class("box").len(), 1);
        assert!(index.rules_for_class("BOX").is_empty());
        assert_eq!(index.rules_for_attr("data-x").len(), 1);
        assert!(index.rules_for_attr("DATA-X").is_empty());
        assert!(index.rules_for_attr("missing").is_empty());
        assert_eq!(index.rule_filters.len(), index.rules.len());
    }

    #[test]
    fn rule_filters_flag_trivial_ancestor_container_and_scope() {
        let css = ".a { color: red } .a .b { color: blue } \
                   @container (width > 1px) { .c { color: green } } \
                   @scope (.s) { .d { color: black } }";
        let index = index_for(css);
        let filters = &index.rule_filters;
        assert_eq!(filters.len(), 4);
        assert_ne!(filters[0].flags & RuleFilter::TRIVIAL, 0);
        assert_eq!(filters[0].flags & RuleFilter::ANCESTOR, 0);
        assert_ne!(filters[1].flags & RuleFilter::ANCESTOR, 0);
        assert_ne!(filters[2].flags & RuleFilter::CONTAINER, 0);
        assert_ne!(filters[3].flags & RuleFilter::SCOPED, 0);
    }

    #[test]
    fn build_rule_index_collects_features_and_properties() {
        let css = ".open .panel { color: red } \
                   @property --accent { syntax: \"<color>\"; inherits: false; initial-value: red; }";
        let mut index = build_rule_index(
            "",
            &[css],
            &DefaultMediaEnv::default(),
            &StyleLimits::default(),
        );
        let open = index.feature_set().scope_for_class("open");
        assert!(open.descendants);
        assert_eq!(
            index.feature_set().scope_for_class("missing"),
            crate::selectors::InvalidationScope::default()
        );
        let accent = index.properties.get("--accent");
        assert!(accent.is_some());
        assert!(!index.properties.is_empty());
        index.release_invalidation();
        assert!(!index.feature_set().scope_for_class("open").descendants);
    }

    #[test]
    fn root_and_host_selectors_use_root_bucket() {
        let css = ":root{color:red} :host{color:red} :is(:root,:root){color:red} \
                   .box{color:red} :root .box{color:red}";
        let index = index_for(css);
        assert_eq!(index.normal.root_rules.len(), 3);
        assert!(index.universal_rules().is_empty());
        assert_eq!(index.rules_for_class("box").len(), 2);
    }

    #[test]
    fn structural_ancestor_keys_are_exact() {
        let css = ".anc :nth-child(2) { color: red } #wrap :first-of-type { color: blue }";
        let index = index_for(css);
        assert!(index.has_structural_ancestor_exact);
        assert!(index.is_structural_ancestor_class("anc"));
        assert!(!index.is_structural_ancestor_class("missing"));
        assert!(index.is_structural_ancestor_id("wrap"));
        assert!(index.structural_ancestor_masks.is_empty());
    }

    #[test]
    fn structural_parent_keys_are_direct_child_only() {
        let css = ".space-y-4 > :not([hidden]) ~ :not([hidden]) { color: red } \
                   .anc :nth-child(2) { color: blue }";
        let index = index_for(css);
        assert!(index.has_structural_parent_exact);
        assert!(index.is_structural_parent_class("space-y-4"));
        assert!(!index.is_structural_parent_class("anc"));
        assert!(!index.is_structural_parent_class("missing"));
        assert!(index.has_structural_ancestor_exact);
        assert!(index.is_structural_ancestor_class("anc"));
        assert!(!index.is_structural_ancestor_class("space-y-4"));
    }

    #[test]
    fn non_rightmost_structural_is_tracked() {
        let rightmost = index_for(".anc :nth-child(2) { color: red }");
        assert!(!rightmost.has_non_rightmost_structural);
        let nested = index_for(".anc:nth-child(2) ~ .panel { color: red }");
        assert!(nested.has_non_rightmost_structural);
    }

    #[test]
    fn trivial_nth_child_pseudos_are_not_hard() {
        let css = ".first :nth-child(1){color:red} .taut :nth-child(n+1){color:red} \
                   .even :nth-child(2){color:red}";
        let index = index_for(css);
        assert!(index.has_universal_pos_pseudo);
        assert!(!index.is_structural_ancestor_class("first"));
        assert!(!index.is_structural_ancestor_class("taut"));
        assert!(index.is_structural_ancestor_class("even"));
    }

    #[test]
    fn bucket_ranges_keep_rule_order_and_multi_key_pushes() {
        let css = ".box{color:red} .box{color:blue} .box .box{color:green} \
                   .box.box{color:black} .box{color:white} \
                   :is(.a, .b){width:1px} .b{height:2px}";
        let index = index_for(css);
        assert_eq!(index.rules_for_class("box").to_vec(), [0, 1, 2, 3, 4]);
        assert_eq!(index.rules_for_class("a").to_vec(), [5]);
        assert_eq!(index.rules_for_class("b").to_vec(), [5, 6]);
        assert!(index.rules_for_class("missing").is_empty());
        assert!(index.rules_for_attr("box").is_empty());
    }

    #[test]
    fn attributes_with_many_tests_share_by_value() {
        let mut css = String::from("[data-j]{color:red} ");
        for value in 0..200 {
            css.push_str(&format!("[data-k=\"v{value}\"] {{ color: red }} "));
        }
        let index = index_for(&css);
        assert!(index.attr_key_hashed);
        assert_eq!(index.attr_predicates.len(), MAX_TESTS_PER_ATTR + 1);
        let by_value = |name: &str| index.attr_tests_for_name(name).map(|tests| tests.by_value);
        assert_eq!(by_value("data-k"), Some(true));
        assert_eq!(by_value("DATA-J"), Some(false));
        assert_eq!(by_value("data-x"), None);
        let index = index_for("[data-k=\"v0\"]{color:red} [data-k=\"v1\"]{color:blue}");
        assert!(!index.attr_key_hashed);
        let tests = index.attr_tests_for_name("data-k").expect("two tests");
        assert_eq!(tests.preds.as_slice(), [0, 1]);
    }

    #[test]
    fn presence_filtering_keeps_live_list_branches() {
        use crate::dom::DomView;
        let mut dom = crate::dom::TestDom::new();
        let root = dom.root();
        let element = dom.create_element("div");
        dom.set_attr(element, "class", "live");
        dom.append_child(root, element);
        let presence = crate::selectors::scan_doc_presence(&dom);
        let css = ".live, .dead { color: red } .dead, .other { color: blue } \
                   .live { color: green }";
        let index = build_rule_index_with_presence(
            "",
            &[css],
            &DefaultMediaEnv::default(),
            &StyleLimits::default(),
            Some(&presence),
        );
        assert_eq!(index.rules.len(), 2);
        assert!(index.doc_presence_filtered);
        assert_eq!(index.rules_for_class("live").len(), 2);
        assert!(index.rules_for_class("dead").is_empty());
    }

    #[test]
    fn layer_overflow_does_not_alias_last_layer() {
        let mut css = String::from("@layer ");
        for i in 0..MAX_LAYER_NODES {
            if i > 0 {
                css.push_str(", ");
            }
            css.push_str(&format!("n{i}"));
        }
        css.push_str("; @layer overflow { .x { color: red } } @layer { .y { color: red } }");
        let index = index_for(&css);
        for class in ["x", "y"] {
            for &rule in index.rules_for_class(class) {
                assert_eq!(index.rule_meta[rule as usize].layer_rank, NO_LAYER);
            }
        }
        let ordered =
            index_for("@layer a, b; @layer a { .a { color: red } } @layer b { .b { color: red } }");
        let a = ordered.rules_for_class("a")[0] as usize;
        let b = ordered.rules_for_class("b")[0] as usize;
        assert!(ordered.rule_meta[a].layer_rank < ordered.rule_meta[b].layer_rank);
    }
}

#[cfg(test)]
mod bucket_ranges_tests {
    use super::*;

    fn build_ranges(keys: &[&str]) -> (AtomTable, BucketRanges, Vec<u32>) {
        let mut atoms = AtomTable::new();
        let mut entries = Vec::with_capacity(keys.len());
        let mut rules = Vec::with_capacity(keys.len());
        for (i, &key) in keys.iter().enumerate() {
            let start = rules.len() as u32;
            rules.push(i as u32 + 1);
            entries.push(BucketEntry {
                hash: seeded_hash(0, key),
                atom: atoms.intern(key),
                start,
            });
        }
        let end = rules.len() as u32;
        (atoms, BucketRanges::new(entries, end, 0), rules)
    }

    fn keys_with_low_bits(count: usize, bits: usize, want: usize) -> Vec<String> {
        let mask = (1usize << bits) - 1;
        let mut keys = Vec::new();
        let mut i = 0usize;
        while keys.len() < count {
            let key = format!("wrap{i}");
            if seeded_hash(0, &key) as usize & mask == want {
                keys.push(key);
            }
            i += 1;
        }
        keys
    }

    #[test]
    fn empty_table_misses() {
        let atoms = AtomTable::new();
        let ranges = BucketRanges::new(Vec::new(), 0, 0);
        assert!(ranges.is_empty());
        assert!(ranges.ctrl.is_empty());
        assert!(ranges.lookup(&atoms, "missing", &[]).is_empty());
    }

    #[test]
    fn single_entry_lookup_and_miss() {
        let (atoms, ranges, rules) = build_ranges(&["alpha"]);
        assert_eq!(ranges.lookup(&atoms, "alpha", &rules), &[1]);
        assert!(ranges.lookup(&atoms, "beta", &rules).is_empty());
    }

    #[test]
    fn probe_wraps_across_group_boundary() {
        let keys = keys_with_low_bits(2, 3, 7);
        let refs: Vec<&str> = keys.iter().map(String::as_str).collect();
        let (atoms, ranges, rules) = build_ranges(&refs);
        assert_eq!(ranges.slots.len(), 8);
        assert_eq!(&ranges.ctrl[8..16], &ranges.ctrl[0..8]);
        for (i, key) in keys.iter().enumerate() {
            assert_eq!(ranges.lookup(&atoms, key, &rules), &[i as u32 + 1]);
        }
        assert!(ranges.lookup(&atoms, "not-present", &rules).is_empty());
    }

    #[test]
    fn many_entries_and_missing_keys() {
        let keys: Vec<String> = (0..100).map(|i| format!("cls{i}")).collect();
        let refs: Vec<&str> = keys.iter().map(String::as_str).collect();
        let (atoms, ranges, rules) = build_ranges(&refs);
        assert!(ranges.slots.len() >= 128);
        for (i, key) in keys.iter().enumerate() {
            assert_eq!(ranges.lookup(&atoms, key, &rules), &[i as u32 + 1]);
        }
        for i in 0..100 {
            let missing = format!("absent{i}");
            assert!(ranges.lookup(&atoms, &missing, &rules).is_empty());
        }
    }

    #[test]
    fn h2_collision_misses() {
        let (atoms, ranges, rules) = build_ranges(&["target"]);
        let target_h2 = hash_str("target") >> 25;
        let mut i = 0usize;
        let collision = loop {
            let candidate = format!("other{i}");
            if hash_str(&candidate) >> 25 == target_h2 {
                break candidate;
            }
            i += 1;
        };
        assert_ne!(collision, "target");
        assert!(ranges.lookup(&atoms, &collision, &rules).is_empty());
        assert_eq!(ranges.lookup(&atoms, "target", &rules), &[1]);
    }
}
