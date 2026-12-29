// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![forbid(unsafe_code)]

use std::borrow::Cow;
use std::cell::{OnceCell, RefCell};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

use rustc_hash::{FxHashMap, FxHashSet};

use crate::cascade::chunked::Chunked;
use crate::hash::{TextMap, TextSet};
use crate::inline_vec::InlineVec;

use crate::atom::{next_hash_seed, seeded_hash, AtomId, AtomTable};
use crate::conditional::{eval_media_query_list, eval_supports_condition};
use crate::cssom::container::{compile_container_query, CompiledContainerQuery};
use crate::cssom::property_reg::parse_one_property;
use crate::cssom::{PropertyRegistration, PropertyRegistry};
use crate::dom::{DomView, ElementState, MediaEnv, MediaType, NodeId};
use crate::limits::StyleLimits;
use crate::cascade::apply::parse;
use crate::properties::shorthand::ALL_BORDER_SIDES;
use crate::properties::shorthand::{expand_shorthand_borrowed_into, BorrowedSink, BORDER_IMAGE_RESETS};
use crate::properties::{
    expand_shorthand_into, lookup_property, lookup_shorthand, parse_css_wide, property_meta,
    shorthand_longhands, CssWideKeyword, ExpandedDecl, PropertyId, ShorthandId,
};
use crate::selectors::matcher::{eval_attr_matcher, ops_refer_to_scope};
use crate::selectors::{
    ancestor_mask, filter_selector_list_text_limits, for_each_rightmost_key_with_presence,
    rarest_rightmost_class, hash_str, matches_selector_list_with_cache, nested_selector_list,
    parse_selector_list, parse_selector_list_nesting_into, parse_selector_list_with_namespaces,
    parse_selector_list_with_namespaces_into, set_mask_bit, visit_selector_ops, AncestorFilter,
    AttrOp, AttrSelector, Combinator, CommaSplitter, CompiledSelector, DocPresence,
    FilteredSelector, InvalidationScope, MatchCache, MatchContext, NamespaceMap, NamespaceMatch,
    NestingParent, NthKind, PseudoClass, PseudoElement, RightmostKeyRef, RuleFeatureSet,
    SelectorList, SelectorOp, Specificity,
};
use crate::selectors::dependencies::{visit_op_dependencies, Dependency};
use crate::syntax::fast_scan::{is_valid_decl_name, skip_opaque};
use crate::syntax::tokenizer::{unescape_css, with_tokens};
use crate::syntax::{
    parse_declaration_list, parse_stylesheet, scan_leading_namespaces, scan_stylesheet_fast,
    scan_stylesheet_fast_streaming_filtered, AtRule, FastRule, RawDecl, Rule, Span, StyleRule,
    Stylesheet, Token, TokenKind,
};

use super::at_rule_index::{parse_at_rule, AtRuleValue, CollectedAtRule};
use super::value_rewrite::{rewrite_block, rewrite_decl, Context};
use super::{fold_bytes, scan_decl_funcs, FNV_START};

#[path = "compiled_val.rs"]
pub mod compiled_val;

pub use compiled_val::{compile_value, CompiledValue};

mod compact;

#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[repr(u8)]
pub enum Origin {
    #[default]
    UserAgent = 0,
    PresentationalHint = 1,
    Author = 2,
    Inline = 3,
}

/// Packed cascade sort key: band | context | layer | specificity | scope | order.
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
        // Document-tree rules are the outermost context: they win normal declarations.
        let context_key: u128 = if important { 0 } else { 255 };
        let layer_key = (if important { !layer_rank } else { layer_rank }) as u128;
        let scope_proximity = (u16::MAX - scope_hops) as u128;
        let specificity = (specificity.0 & 0x3fff_ffff) as u128;
        Self(
            (origin_band << 118)
                | (context_key << 110)
                | (layer_key << 94)
                | (specificity << 64)
                | (scope_proximity << 48)
                | (source_order as u128),
        )
    }

    /// Places the rule in the shadow tree at `depth`, for css-cascade-5 context order.
    #[inline]
    pub const fn with_tree_context(self, depth: u8) -> Self {
        let depth = (if depth > 254 { 254 } else { depth }) as u128;
        let context_key = if self.origin_band() >= 4 {
            depth
        } else {
            255 - depth
        };
        Self((self.0 & !(0xff << 110)) | (context_key << 110))
    }

    #[inline]
    pub const fn with_sheet_rank(self, sheet_rank: u32) -> Self {
        Self(self.0 | ((sheet_rank & 0xffff) as u128) << 32)
    }

    #[inline]
    pub const fn origin_band(self) -> u8 {
        ((self.0 >> 118) & 0x7) as u8
    }

    #[inline]
    pub const fn layer_key(self) -> u16 {
        ((self.0 >> 94) & 0xffff) as u16
    }

    #[inline]
    pub const fn scope_proximity(self) -> u16 {
        ((self.0 >> 48) & 0xffff) as u16
    }

    #[inline]
    pub const fn specificity(self) -> u32 {
        ((self.0 >> 64) & 0x3fff_ffff) as u32
    }

    #[inline]
    pub const fn sheet_rank(self) -> u32 {
        ((self.0 >> 32) & 0xffff) as u32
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
    /// One entry stands for the five border-image longhands `border` resets.
    pub border_image_reset: bool,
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
    /// Whether the declarations may call var(), env() or attr().
    pub(crate) may_call: bool,
}

impl<'a> CustomNameSink<'a> {
    pub(crate) fn new(names: &'a mut Vec<TextSpan>, base: u32, arena: &'a mut String) -> Self {
        Self {
            names,
            arena,
            base,
            may_call: true,
        }
    }

    fn has_valid_calls(&self, value: &str) -> bool {
        !self.may_call || crate::values::attr::validate_calls(value)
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
    /// Sorted `(atom, flags)` pairs for this prelude's simple tag, id and class selectors.
    pub simple_atom_flags: InlineVec<(AtomId, u8), 2>,
    pub complex: SelectorList,
    pub bloom_mask: [u64; 2],
}

impl ScopeMatcher {
    /// Sorts the pushed pairs and joins the flags of equal atoms, for the binary search.
    fn finish_simple_atoms(&mut self) {
        self.simple_atom_flags
            .sort_unstable_by_key(|&(atom, _)| atom.as_u32());
        self.simple_atom_flags.dedup_by(|next, kept| {
            let same = next.0 == kept.0;
            if same {
                kept.1 |= next.1;
            }
            same
        });
    }
}

#[derive(Clone, Debug)]
pub enum ScopeRoot {
    Selectors(SelectorList),
    Node(NodeId),
}

#[derive(Clone, Debug)]
pub struct ScopeDef {
    pub root: ScopeRoot,
    pub limit: Option<SelectorList>,
    pub parent: Option<u32>,
    pub root_matcher: ScopeMatcher,
    pub limit_matcher: Option<ScopeMatcher>,
    pub root_bloom_mask: [u64; 2],
    pub limit_bloom_mask: [u64; 2],
}

/// Hot per-rule match fields; kept compact so candidate filtering stays in cache.
#[derive(Clone, Debug)]
pub struct IndexedRule {
    pub selector: CompiledSelector,
}

// On wasm32 the selector is 56 bytes: ops 8, bloom 16, flags 12, specificity and
// rightmost 8, states 4 and pseudo-element 1, padded to the 8-byte mask alignment.
#[cfg(target_arch = "wasm32")]
const _: () = assert!(std::mem::size_of::<IndexedRule>() == 56);

/// Cold per-rule metadata kept parallel to `RuleIndex::rules`.
#[derive(Clone, Debug)]
pub struct RuleMeta {
    pub origin: Origin,
    /// Index of the rule's layer in `RuleIndex::layers`, or `NO_LAYER`.
    pub layer: u16,
    pub source_order: u32,
    /// Copy of the selector's specificity, so ordering winners does not load the rule.
    pub specificity: Specificity,
    pub decl_start: u32,
    pub decl_len: u32,
    pub raw_decl_start: u32,
    pub raw_decl_len: u32,
    pub raw_decl_sheet: u16,
    pub scope_id: u32,
    pub container_query_id: u32,
    pub flags: u8,
}

const _: () = assert!(std::mem::size_of::<RuleMeta>() <= 40);

impl RuleMeta {
    /// Sentinel for an absent `scope_id` or `container_query_id`.
    pub const NONE: u32 = u32::MAX;
    const HAS_CONTENT_DECL: u8 = 1 << 0;
    const IS_TRIVIAL_SINGLE: u8 = 1 << 1;
    const READS_ATTR: u8 = 1 << 2;
    const USES_SCOPE: u8 = 1 << 3;
    const MAY_CALL: u8 = 1 << 4;

    pub fn sheet_slot(&self) -> u16 {
        self.raw_decl_sheet
    }

    /// Lazily compiled declaration span as `(sheet_slot, start, end)`.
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

    pub fn has_content_decl(&self) -> bool {
        self.flags & Self::HAS_CONTENT_DECL != 0
    }

    pub fn is_trivial_single(&self) -> bool {
        self.flags & Self::IS_TRIVIAL_SINGLE != 0
    }

    pub fn reads_attr(&self) -> bool {
        self.flags & Self::READS_ATTR != 0
    }

    pub(crate) fn uses_scope(&self) -> bool {
        self.flags & Self::USES_SCOPE != 0
    }

    pub(crate) fn mark_reads_attr(&mut self) {
        self.flags |= Self::READS_ATTR;
    }

    pub(crate) fn may_call(&self) -> bool {
        self.flags & Self::MAY_CALL != 0
    }

    pub(crate) fn mark_may_call(&mut self) {
        self.flags |= Self::MAY_CALL;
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
    #[allow(clippy::too_many_arguments)]
    fn new(
        selector: CompiledSelector,
        ctx: &RuleCtx<'_>,
        order: u32,
        range: (u32, u32),
        has_content: bool,
        raw: Option<(u16, u32, u32)>,
        container_query_id: u32,
        sheet_slot: u16,
    ) -> (Self, RuleMeta) {
        let mut flags = 0u8;
        if selector_is_trivial_single(&selector, ctx) {
            flags |= RuleMeta::IS_TRIVIAL_SINGLE;
        }
        if has_content {
            flags |= RuleMeta::HAS_CONTENT_DECL;
        }
        if ops_refer_to_scope(&selector.ops) {
            flags |= RuleMeta::USES_SCOPE;
        }
        let (raw_decl_start, raw_decl_len) = match raw {
            Some((_, start, end)) => (start, end.saturating_sub(start)),
            None => (0, 0),
        };
        let specificity = selector.specificity;
        let rule = Self { selector };
        let meta = RuleMeta {
            origin: ctx.origin,
            layer: ctx.layer,
            source_order: order,
            specificity,
            decl_start: range.0,
            decl_len: range.1,
            raw_decl_start,
            raw_decl_len,
            raw_decl_sheet: sheet_slot,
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

    fn new(ancestor_mask: [u64; 2], requires_state: ElementState, meta: &RuleMeta) -> Self {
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
            requires_state,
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
    pub preds: InlineVec<u32, 4>,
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
    pub pairs: InlineVec<([u64; 2], [u64; 2]), 4>,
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

/// Atom flag bits packed into `RuleIndex::atom_flags`.
pub(crate) const ATOM_FLAG_REFERENCED_ID: u16 = 1 << 0;
pub(crate) const ATOM_FLAG_STRUCTURAL_ATTR: u16 = 1 << 1;
pub(crate) const ATOM_FLAG_ANCESTOR_CLASS: u16 = 1 << 2;
pub(crate) const ATOM_FLAG_ANCESTOR_TAG: u16 = 1 << 3;
pub(crate) const ATOM_FLAG_STRUCTURAL_PARENT_CLASS: u16 = 1 << 4;
pub(crate) const ATOM_FLAG_STRUCTURAL_PARENT_ID: u16 = 1 << 5;
pub(crate) const ATOM_FLAG_STRUCTURAL_PARENT_TAG: u16 = 1 << 6;
pub(crate) const ATOM_FLAG_STRUCTURAL_ANCESTOR_CLASS: u16 = 1 << 7;
pub(crate) const ATOM_FLAG_STRUCTURAL_ANCESTOR_ID: u16 = 1 << 8;
pub(crate) const ATOM_FLAG_STRUCTURAL_ANCESTOR_TAG: u16 = 1 << 9;

#[derive(Clone, Debug, Default)]
pub struct RuleIndex {
    pub(crate) id: u64,
    pub rules: Chunked<IndexedRule>,
    pub(crate) rule_meta: Vec<RuleMeta>,
    pub(crate) rule_filters: Vec<RuleFilter>,
    pub(crate) doc_presence_filtered: bool,
    pub decls: Vec<IndexedDecl>,
    /// Shared text arena for eager declaration values and custom names.
    pub decl_arena: String,
    pub custom_names: Vec<TextSpan>,
    pub atoms: AtomTable,
    pub normal: RuleBuckets,
    /// Rules per pseudo-element, in `pseudo_slot_for` order.
    pub pseudo_buckets: [RuleBuckets; PSEUDO_BUCKET_COUNT],
    pub lazy_decl_arena: String,
    pub scopes: Vec<ScopeDef>,
    /// Scopes bucketed by their root selector's rightmost tag, class or id.
    pub scope_buckets: RuleBuckets,
    /// Side table of `@container` conditions referenced by `RuleMeta::container_query_id`.
    pub(crate) container_queries: Vec<CompiledContainerQuery>,
    pub(crate) sheets: Vec<SheetState>,
    /// Whether any sheet carries an owner, so a shadow tree may own rules.
    has_owned_sheets: bool,
    pub(crate) sheet_order: Vec<u16>,
    sheet_ranks: Vec<u32>,
    runs: Vec<compact::Run>,
    /// Slots of removed sheets, whose rules stay until the next `publish`.
    removed_slots: Vec<u16>,
    free_slots: Vec<u16>,
    layers: Vec<LayerNode>,
    layer_index: FxHashMap<(Origin, Option<u16>, AtomId), u32>,
    layer_roots: Vec<u32>,
    source_order: u32,
    limits: StyleLimits,
    feature_set: OnceCell<RuleFeatureSet>,
    feature_set_enabled: bool,
    state_scopes: OnceCell<FxHashMap<ElementState, InvalidationScope>>,
    /// Token scratch reused while lazily compiling declaration blocks.
    decl_tokens: RefCell<Vec<Token>>,
    pub properties: PropertyRegistry,
    pub referenced_attrs: TextSet<String>,
    /// Attribute names read by attr() in declarations, lowercased and deduplicated.
    pub decl_attr_names: Vec<String>,
    /// Whether any declaration calls attr(), so sharing keys read those attributes.
    pub has_attr_decls: bool,
    /// Per-atom `ATOM_FLAG_*` bits indexed by `AtomId`, dense and flat.
    pub(crate) atom_flags: Vec<u16>,
    /// OR of every flag bit ever set in `atom_flags`, for O(1) emptiness checks.
    atom_flag_mask: u16,
    pub attr_predicates: Vec<AttrPredicate>,
    pub attr_tests: FxHashMap<AtomId, AttrTests>,
    /// Whether sharing keys hash the matching tests because a 64-bit mask cannot hold them.
    pub attr_key_hashed: bool,
    pub structural_tags: FxHashMap<AtomId, StructuralCond>,
    pub structural_classes: FxHashMap<AtomId, StructuralCond>,
    pub has_ancestor_attr_or_state: bool,
    pub has_structural_parent_exact: bool,
    pub has_non_rightmost_structural: bool,
    pub has_structural_ancestor_exact: bool,
    pub structural_ancestor_masks: Vec<[u64; 2]>,
    pub structural_sibling_masks: Vec<[u64; 2]>,
    pub has_sibling_cond: bool,
    pub has_unscoped_structural: bool,
    pub has_unscoped_nth_or_sib: bool,
    pub has_universal_pos_pseudo: bool,
    pub has_scope_rules: bool,
    pub has_has_rules: bool,
    pub has_empty_rules: bool,
    pub has_lang_rules: bool,
    pub has_dir_rules: bool,
    pub has_namespace_rules: bool,
    pub has_container_rules: bool,
    pub has_non_inherited_inherit_keyword: bool,
    pub has_pseudo_rules: bool,
    pub pseudo_has_content: [bool; 3],
    pub(crate) has_lazy_rules: bool,
    /// Whether any stored declaration text calls sibling-index() or sibling-count().
    pub(crate) has_sibling_func: bool,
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
        self.runs.shrink_to_fit();
        self.scopes.shrink_to_fit();
        self.scope_buckets.shrink_to_fit();
        self.container_queries.shrink_to_fit();
        self.attr_predicates.shrink_to_fit();
        self.referenced_attrs.shrink_to_fit();
        self.decl_attr_names.shrink_to_fit();
        self.atom_flags.shrink_to_fit();
        self.attr_tests.shrink_to_fit();
        self.structural_tags.shrink_to_fit();
        self.structural_classes.shrink_to_fit();
        self.structural_ancestor_masks.shrink_to_fit();
        self.structural_sibling_masks.shrink_to_fit();
        self.normal.shrink_to_fit();
        for bucket in &mut self.pseudo_buckets {
            bucket.shrink_to_fit();
        }
    }

    pub fn append_sheet(
        &mut self,
        css: &str,
        origin: Origin,
        owner: Option<NodeId>,
        media: &dyn MediaEnv,
        limits: &StyleLimits,
    ) -> Option<u16> {
        self.append_sheet_with(css, origin, owner, media, limits, None, Context::default())
    }

    pub fn insert_sheet(
        &mut self,
        position: usize,
        css: &str,
        origin: Origin,
        owner: Option<NodeId>,
        media: &dyn MediaEnv,
        limits: &StyleLimits,
    ) -> Option<u16> {
        let slot = self.new_sheet(origin, owner)?;
        let pos = position.min(self.sheet_order.len());
        self.sheet_order.insert(pos, slot);
        self.parse_into(slot, css, media, limits, None, Context::default());
        Some(slot)
    }

    pub fn remove_sheet(&mut self, slot: u16) -> bool {
        let Some(sheet) = self.sheets.get_mut(slot as usize) else {
            return false;
        };
        if !sheet.active {
            return false;
        }
        *sheet = SheetState::default();
        self.removed_slots.push(slot);
        self.sheet_order.retain(|&entry| entry != slot);
        true
    }

    pub fn append_rules(
        &mut self,
        slot: u16,
        css: &str,
        media: &dyn MediaEnv,
        limits: &StyleLimits,
    ) -> bool {
        if !self
            .sheets
            .get(slot as usize)
            .is_some_and(|sheet| sheet.active)
        {
            return false;
        }
        self.parse_into(slot, css, media, limits, None, Context::default());
        true
    }

    pub fn publish(&mut self) {
        self.publish_with(None);
    }

    fn new_sheet(&mut self, origin: Origin, owner: Option<NodeId>) -> Option<u16> {
        if owner.is_some() {
            self.has_owned_sheets = true;
        }
        let state = SheetState {
            origin,
            owner,
            active: true,
            ..SheetState::default()
        };
        if let Some(slot) = self.free_slots.pop() {
            self.sheets[slot as usize] = state;
            return Some(slot);
        }
        let slot = u16::try_from(self.sheets.len()).ok()?;
        if slot == u16::MAX {
            return None;
        }
        self.sheets.push(state);
        Some(slot)
    }

    #[allow(clippy::too_many_arguments)]
    fn append_sheet_with(
        &mut self,
        css: &str,
        origin: Origin,
        owner: Option<NodeId>,
        media: &dyn MediaEnv,
        limits: &StyleLimits,
        presence: Option<&DocPresence>,
        ctx: Context<'_>,
    ) -> Option<u16> {
        let slot = self.new_sheet(origin, owner)?;
        self.sheet_order.push(slot);
        self.parse_into(slot, css, media, limits, presence, ctx);
        Some(slot)
    }

    fn parse_into(
        &mut self,
        slot: u16,
        src: &str,
        media: &dyn MediaEnv,
        limits: &StyleLimits,
        presence: Option<&DocPresence>,
        ctx: Context<'_>,
    ) {
        if u32::try_from(src.len()).is_err() {
            return;
        }
        self.limits = *limits;
        let mut namespaces = NamespaceMap::default();
        let (origin, owner) = {
            let Some(sheet) = self.sheets.get_mut(slot as usize) else {
                return;
            };
            for prelude in scan_leading_namespaces(src, limits) {
                sheet.namespace_decls.push(prelude.slice(src).to_owned());
            }
            for decl in &sheet.namespace_decls {
                namespaces.declare(decl);
            }
            (sheet.origin, sheet.owner)
        };
        let mut builder = Builder::new_for(self, media, limits, presence, namespaces, slot, ctx);
        builder.add_sheet(src, owner, origin);
        builder.end_parse();
        self.end_run(slot);
    }

    fn publish_with(&mut self, presence: Option<&DocPresence>) {
        self.assign_sheet_ranks();
        if !self.removed_slots.is_empty() {
            self.compact_removed();
        }
        self.rebuild_layers();
        self.rebuild_properties();
        self.reset_derived();
        self.rebuild_decl_info();
        let limits = self.limits;
        let media = crate::dom::DefaultMediaEnv::default();
        let mut builder = Builder::new_for(
            self,
            &media,
            &limits,
            presence,
            NamespaceMap::default(),
            0,
            Context::default(),
        );
        builder.rebuild_derived();
        builder.finish();
    }

    fn assign_sheet_ranks(&mut self) {
        self.sheet_ranks = vec![u32::MAX; self.sheets.len()];
        for (rank, &slot) in self.sheet_order.iter().enumerate() {
            self.sheet_ranks[slot as usize] = rank as u32;
        }
    }

    fn is_active_sheet(&self, slot: u16) -> bool {
        self.sheet_ranks
            .get(slot as usize)
            .is_some_and(|&r| r != u32::MAX)
    }

    fn rebuild_layers(&mut self) {
        let mut placed = vec![false; self.layers.len()];
        for node in &mut self.layers {
            node.children.clear();
            node.rank = 0;
        }
        self.layer_roots.clear();
        for pos in 0..self.sheet_order.len() {
            let slot = self.sheet_order[pos] as usize;
            let count = self.sheets.get(slot).map_or(0, |s| s.layer_events.len());
            for event_pos in 0..count {
                let event = self.sheets[slot].layer_events[event_pos];
                if placed.get(event.node as usize).copied().unwrap_or(true) {
                    continue;
                }
                placed[event.node as usize] = true;
                let node = event.node as u32;
                if event.parent == NO_LAYER {
                    self.layer_roots.push(node);
                } else if let Some(parent) = self.layers.get_mut(event.parent as usize) {
                    parent.children.push(node);
                }
            }
        }
        assign_layer_ranks(&mut self.layers, &self.layer_roots);
    }

    fn rebuild_properties(&mut self) {
        let mut pending: Vec<(u16, PropertyRegistration)> = Vec::new();
        for &slot in &self.sheet_order {
            if let Some(sheet) = self.sheets.get(slot as usize) {
                for (layer, reg) in &sheet.pending_properties {
                    pending.push((*layer, reg.clone()));
                }
            }
        }
        for entry in &mut pending {
            if entry.0 != NO_LAYER {
                entry.0 = self
                    .layers
                    .get(entry.0 as usize)
                    .map_or(NO_LAYER, |n| n.rank);
            }
        }
        pending.sort_by_key(|entry| entry.0);
        let regs = pending.into_iter().map(|(_, reg)| reg).collect();
        self.properties = PropertyRegistry::default();
        self.properties.register_batch(regs);
    }

    fn reset_derived(&mut self) {
        macro_rules! reset {
            ($($field:ident),* $(,)?) => { $(self.$field = Default::default();)* };
        }
        reset!(normal, pseudo_buckets, scope_buckets);
        reset!(feature_set, state_scopes, referenced_attrs, atom_flags);
        reset!(atom_flag_mask, attr_predicates, attr_tests);
        reset!(attr_key_hashed, structural_tags, structural_classes);
        reset!(structural_ancestor_masks, structural_sibling_masks);
        reset!(has_sibling_cond, has_unscoped_nth_or_sib);
        reset!(
            has_universal_pos_pseudo,
            has_scope_rules,
            has_has_rules,
            has_empty_rules
        );
        reset!(has_lang_rules, has_dir_rules, has_namespace_rules);
        reset!(has_container_rules, pseudo_has_content);
        reset!(has_ancestor_attr_or_state, has_structural_parent_exact);
        reset!(has_non_rightmost_structural, has_structural_ancestor_exact);
        reset!(track_ancestor_filter);
    }

    fn rebuild_decl_info(&mut self) {
        self.decl_attr_names.clear();
        self.has_sibling_func = false;
        for pos in 0..self.sheet_order.len() {
            let slot = self.sheet_order[pos] as usize;
            let Some(sheet) = self.sheets.get(slot) else {
                continue;
            };
            self.decl_attr_names
                .extend(sheet.decl_attr_names.iter().cloned());
            self.has_sibling_func |= sheet.has_sibling_func;
        }
    }

    pub fn layer_rank(&self, node: u16) -> u16 {
        if node == NO_LAYER {
            NO_LAYER
        } else {
            self.layers
                .get(node as usize)
                .map_or(NO_LAYER, |layer| layer.rank)
        }
    }

    pub fn sheet_rank(&self, slot: u16) -> u32 {
        self.sheet_ranks
            .get(slot as usize)
            .copied()
            .filter(|&rank| rank != u32::MAX)
            .unwrap_or(0)
    }

    /// Whether any sheet has an owner, which a shadow tree needs for its rules.
    pub(crate) fn has_owned_sheets(&self) -> bool {
        self.has_owned_sheets
    }

    /// Whether the index holds any author rule, which a shadow tree must exclude.
    pub(crate) fn has_author_rules(&self) -> bool {
        self.author_rule_count != 0
    }

    /// The tree root of every sheet and its shadow depth, from each sheet's owner.
    pub(crate) fn sheet_tree_roots<D: DomView>(&self, dom: &D) -> Vec<(NodeId, u8)> {
        let doc = dom.root();
        self.sheets
            .iter()
            .map(|sheet| {
                let tree = sheet
                    .owner
                    .map_or(doc, |owner| super::tree_root(dom, owner));
                (tree, super::tree_depth(dom, tree))
            })
            .collect()
    }

    #[inline]
    fn set_atom_flag(&mut self, atom: AtomId, flag: u16) {
        let index = atom.as_u32() as usize;
        if index >= self.atom_flags.len() {
            self.atom_flags.resize(index + 1, 0);
        }
        if let Some(slot) = self.atom_flags.get_mut(index) {
            *slot |= flag;
        }
        self.atom_flag_mask |= flag;
    }

    #[inline]
    pub(crate) fn has_atom_flag(&self, atom: AtomId, flag: u16) -> bool {
        self.atom_flags
            .get(atom.as_u32() as usize)
            .is_some_and(|bits| bits & flag != 0)
    }

    #[inline]
    pub(crate) fn has_any_atom_flag(&self, flags: u16) -> bool {
        self.atom_flag_mask & flags != 0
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
                .is_some_and(|atom| self.has_atom_flag(atom, ATOM_FLAG_STRUCTURAL_ATTR))
        })
    }

    pub fn is_structural_ancestor_tag(&self, tag: &str) -> bool {
        self.atoms
            .get_ascii_lower(tag)
            .is_some_and(|atom| self.has_atom_flag(atom, ATOM_FLAG_STRUCTURAL_ANCESTOR_TAG))
    }

    pub fn is_structural_ancestor_id(&self, id: &str) -> bool {
        self.atoms
            .get(id)
            .is_some_and(|atom| self.has_atom_flag(atom, ATOM_FLAG_STRUCTURAL_ANCESTOR_ID))
    }

    pub fn is_structural_ancestor_class(&self, class: &str) -> bool {
        self.atoms
            .get(class)
            .is_some_and(|atom| self.has_atom_flag(atom, ATOM_FLAG_STRUCTURAL_ANCESTOR_CLASS))
    }

    pub fn is_structural_parent_tag(&self, tag: &str) -> bool {
        self.atoms
            .get_ascii_lower(tag)
            .is_some_and(|atom| self.has_atom_flag(atom, ATOM_FLAG_STRUCTURAL_PARENT_TAG))
    }

    pub fn is_structural_parent_id(&self, id: &str) -> bool {
        self.atoms
            .get(id)
            .is_some_and(|atom| self.has_atom_flag(atom, ATOM_FLAG_STRUCTURAL_PARENT_ID))
    }

    pub fn is_structural_parent_class(&self, cls: &str) -> bool {
        self.atoms
            .get(cls)
            .is_some_and(|atom| self.has_atom_flag(atom, ATOM_FLAG_STRUCTURAL_PARENT_CLASS))
    }

    /// Whether any indexed selector references the id `id`.
    pub fn is_referenced_id(&self, id: &str, quirks: bool) -> bool {
        let contains = |key: &str| {
            self.atoms
                .get(key)
                .is_some_and(|atom| self.has_atom_flag(atom, ATOM_FLAG_REFERENCED_ID))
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
        quirks: bool,
        cache: &mut MatchCache,
    ) -> bool {
        if !dom.is_element(node) {
            return false;
        }
        if scope_matcher_simple(dom, node, matcher, &self.atoms, quirks) {
            return true;
        }
        let ctx = MatchContext {
            document_sheet: true,
            ..MatchContext::default()
        };
        matches_selector_list_with_cache(dom, node, &matcher.complex, &ctx, cache)
    }

    /// Invalidation feature set, collected lazily on the first post-load mutation.
    pub fn feature_set(&self) -> &RuleFeatureSet {
        self.feature_set.get_or_init(|| self.collect_feature_set())
    }

    fn collect_feature_set(&self) -> RuleFeatureSet {
        let mut set = RuleFeatureSet::default();
        if !self.feature_set_enabled {
            // Presence-filtered indexes keep no per-feature data; every change must restyle
            // the whole document instead of returning an empty scope.
            set.overflowed = true;
            return set;
        }
        set.collect_selectors(self.rules.iter().map(|rule| &rule.selector));
        collect_part_host_features(&mut set, &self.rules);
        for rule in &self.rules {
            collect_nested_broad_features(&mut set, &rule.selector.ops);
        }
        for scope in &self.scopes {
            if let ScopeRoot::Selectors(root) = &scope.root {
                collect_broad_list(&mut set, root, broad_scope());
            }
            if let Some(limit) = &scope.limit {
                collect_broad_list(&mut set, limit, broad_scope());
            }
        }
        let lang = InvalidationScope {
            self_dirty: true,
            descendants: true,
            ..InvalidationScope::default()
        };
        set.add_attr_scope("lang", lang);
        if self.has_dir_rules {
            // A descendant's own `dir` decides which text an ancestor's `dir=auto` reads.
            let document = InvalidationScope {
                document: true,
                ..InvalidationScope::default()
            };
            for name in ["dir", "value", "type"] {
                set.add_attr_scope(name, document);
            }
        }
        let attr = InvalidationScope {
            self_dirty: true,
            descendants: true,
            ..InvalidationScope::default()
        };
        for name in &self.decl_attr_names {
            set.add_attr_scope(name, attr);
        }
        set
    }

    pub fn release_invalidation(&mut self) {
        self.feature_set = OnceCell::from(RuleFeatureSet::default());
        self.state_scopes = OnceCell::new();
    }

    /// Invalidation scope for a change of the `states` bits, collected lazily.
    pub fn state_scope(&self, states: ElementState) -> InvalidationScope {
        if states.is_empty() {
            return InvalidationScope::default();
        }
        if !self.feature_set_enabled {
            return state_full_scope();
        }
        let scopes = self
            .state_scopes
            .get_or_init(|| self.collect_state_scopes());
        let mut out = InvalidationScope::default();
        let mut bits = states.0;
        while bits != 0 {
            let low = bits & bits.wrapping_neg();
            if let Some(&scope) = scopes.get(&ElementState(low)) {
                out.merge(scope);
            }
            bits &= bits - 1;
        }
        out
    }

    fn collect_state_scopes(&self) -> FxHashMap<ElementState, InvalidationScope> {
        let mut map = FxHashMap::default();
        for rule in &self.rules {
            collect_state_ops(&rule.selector.ops, StateRelation::SelfNode, None, &mut map);
        }
        for scope in &self.scopes {
            if let ScopeRoot::Selectors(list) = &scope.root {
                for selector in &list.selectors {
                    collect_state_ops(&selector.ops, StateRelation::SelfNode, None, &mut map);
                }
            }
            if let Some(limit) = &scope.limit {
                for selector in &limit.selectors {
                    collect_state_ops(&selector.ops, StateRelation::SelfNode, None, &mut map);
                }
            }
        }
        map
    }

    pub fn compile_lazy_decls(
        &self,
        raw: (u16, u32, u32),
        limits: &StyleLimits,
        scratch: &mut Vec<ExpandedDecl>,
        out: &mut Vec<IndexedDecl>,
        custom: &mut CustomNameSink<'_>,
    ) {
        let (_, start, end) = raw;
        let Some(slice) = self.lazy_decl_arena.get(start as usize..end as usize) else {
            return;
        };
        let mut tokens = self.decl_tokens.borrow_mut();
        parse_decl_block(
            slice,
            limits,
            &mut tokens,
            scratch,
            out,
            custom,
            Context::default(),
        );
    }
}

fn document_scope() -> InvalidationScope {
    InvalidationScope {
        document: true,
        ..InvalidationScope::default()
    }
}

const fn state_full_scope() -> InvalidationScope {
    InvalidationScope {
        self_dirty: true,
        descendants: true,
        next_siblings: u16::MAX,
        siblings: true,
        parent_children: true,
        document: true,
    }
}

#[derive(Clone, Copy)]
enum StateRelation {
    SelfNode,
    Descendant,
    NextSibling(u16),
    Siblings,
}

impl StateRelation {
    fn from_combinator(self, comb: Combinator) -> Self {
        match comb {
            Combinator::Descendant | Combinator::Child => Self::Descendant,
            Combinator::SubsequentSibling => Self::Siblings,
            Combinator::NextSibling => match self {
                Self::NextSibling(count) => count
                    .checked_add(1)
                    .map_or(Self::Siblings, Self::NextSibling),
                Self::Siblings => Self::Siblings,
                Self::SelfNode | Self::Descendant => Self::NextSibling(1),
            },
        }
    }

    fn scope(self) -> InvalidationScope {
        match self {
            Self::SelfNode => InvalidationScope {
                self_dirty: true,
                ..InvalidationScope::default()
            },
            Self::Descendant => InvalidationScope {
                descendants: true,
                ..InvalidationScope::default()
            },
            Self::NextSibling(count) => InvalidationScope {
                next_siblings: count,
                ..InvalidationScope::default()
            },
            Self::Siblings => InvalidationScope {
                siblings: true,
                ..InvalidationScope::default()
            },
        }
    }
}

fn record_state_scope(
    map: &mut FxHashMap<ElementState, InvalidationScope>,
    state: ElementState,
    scope: InvalidationScope,
) {
    let mut bits = state.0;
    while bits != 0 {
        let low = bits & bits.wrapping_neg();
        map.entry(ElementState(low)).or_default().merge(scope);
        bits &= bits - 1;
    }
}

fn collect_state_list(
    list: &[CompiledSelector],
    relation: StateRelation,
    forced: Option<InvalidationScope>,
    map: &mut FxHashMap<ElementState, InvalidationScope>,
) {
    for selector in list {
        collect_state_ops(&selector.ops, relation, forced, map);
    }
}

fn collect_state_ops(
    ops: &[SelectorOp],
    mut relation: StateRelation,
    forced: Option<InvalidationScope>,
    map: &mut FxHashMap<ElementState, InvalidationScope>,
) {
    for op in ops {
        let scope = forced.unwrap_or_else(|| relation.scope());
        match op {
            SelectorOp::Combinator(comb) => relation = relation.from_combinator(*comb),
            SelectorOp::Pseudo(PseudoClass::State(state)) => record_state_scope(map, *state, scope),
            SelectorOp::Pseudo(PseudoClass::AnyLink) => {
                record_state_scope(map, ElementState::LINK.union(ElementState::VISITED), scope)
            }
            SelectorOp::Is(list) => collect_state_list(list, relation, forced, map),
            SelectorOp::Not(list) => collect_state_list(list, relation, forced, map),
            SelectorOp::Has(list) => {
                collect_state_list(list, StateRelation::SelfNode, Some(document_scope()), map)
            }
            SelectorOp::Pseudo(PseudoClass::Host(Some(list))) => {
                collect_state_list(list.as_slice(), relation, forced, map)
            }
            SelectorOp::Pseudo(PseudoClass::HostContext(list)) => {
                collect_state_list(list.as_slice(), relation, forced, map)
            }
            SelectorOp::Pseudo(PseudoClass::Nth(nth)) => {
                if let Some(of) = &nth.of {
                    let scope = InvalidationScope {
                        parent_children: true,
                        ..InvalidationScope::default()
                    };
                    collect_state_list(of.as_slice(), relation, Some(scope), map);
                }
            }
            _ => {}
        }
    }
}

fn broad_scope() -> InvalidationScope {
    InvalidationScope {
        document: true,
        ..InvalidationScope::default()
    }
}

fn nth_of_scope() -> InvalidationScope {
    InvalidationScope {
        parent_children: true,
        ..InvalidationScope::default()
    }
}

fn collect_broad_selector(
    set: &mut RuleFeatureSet,
    selector: &CompiledSelector,
    scope: InvalidationScope,
) {
    visit_selector_ops(&selector.ops, &mut |op| {
        visit_op_dependencies(op, &mut |dependency| match dependency {
            Dependency::Class(name) => set.add_class_scope(name, scope),
            Dependency::Id(name) => set.add_id_scope(name, scope),
            Dependency::Attr(attr) => set.add_attr_scope(&attr.name, scope),
            Dependency::Lang => set.add_attr_scope("lang", scope),
            Dependency::Part => set.add_attr_scope("part", scope),
            _ => {}
        });
    });
}

fn collect_broad_list(set: &mut RuleFeatureSet, list: &SelectorList, scope: InvalidationScope) {
    for selector in &list.selectors {
        collect_broad_selector(set, selector, scope);
    }
}

/// A change to the host side of a `::part()` rule reaches the host's shadow tree.
fn collect_part_host_features(set: &mut RuleFeatureSet, rules: &Chunked<IndexedRule>) {
    let scope = InvalidationScope {
        descendants: true,
        ..InvalidationScope::default()
    };
    for rule in rules {
        let ops = &rule.selector.ops;
        let subject_end = ops
            .iter()
            .position(|op| matches!(op, SelectorOp::Combinator(_)))
            .unwrap_or(ops.len());
        let Some(part_at) = ops[..subject_end]
            .iter()
            .position(|op| matches!(op, SelectorOp::Part(_)))
        else {
            continue;
        };
        for op in &ops[..part_at] {
            visit_op_dependencies(op, &mut |dependency| match dependency {
                Dependency::Class(name) => set.add_class_scope(name, scope),
                Dependency::Id(name) => set.add_id_scope(name, scope),
                Dependency::Attr(attr) => set.add_attr_scope(&attr.name, scope),
                Dependency::Lang => set.add_attr_scope("lang", scope),
                Dependency::Dir => {
                    for name in ["dir", "value", "type"] {
                        set.add_attr_scope(name, scope);
                    }
                }
                _ => {}
            });
        }
    }
}

fn collect_nested_broad_features(set: &mut RuleFeatureSet, ops: &[SelectorOp]) {
    visit_selector_ops(ops, &mut |op| {
        // Only the lists that widen invalidation wholesale; Is and Not are visited instead.
        let (mut broad, mut nth) = (false, false);
        visit_op_dependencies(op, &mut |dependency| match dependency {
            Dependency::Descendants | Dependency::ShadowHost => broad = true,
            Dependency::SiblingPosition => nth = true,
            _ => {}
        });
        let scope = if broad {
            broad_scope()
        } else if nth {
            nth_of_scope()
        } else {
            return;
        };
        let Some(list) = nested_selector_list(op) else {
            return;
        };
        for selector in list {
            collect_broad_selector(set, selector, scope);
        }
    });
}

const IMPORTANT: &str = "important";
/// Token scratch kept between compiles; one giant rule must not pin a big buffer.
const MAX_RETAINED_TOKENS: usize = 512;
const SHRUNK_RETAINED_TOKENS: usize = 256;
// Declaration byte classes: 0 ordinary, 1 slow-parser fallback, 2 ';', 3 ':'.
const DECL_FALLBACK_BYTES: [u8; 256] = {
    let mut table = [0u8; 256];
    table[b'"' as usize] = 1;
    table[b'\'' as usize] = 1;
    table[b'{' as usize] = 1;
    table[b'}' as usize] = 1;
    table[b'\\' as usize] = 1;
    table[b'/' as usize] = 1;
    table[b'(' as usize] = 1;
    table[b'[' as usize] = 1;
    table[b']' as usize] = 1;
    table[b'!' as usize] = 1;
    table[b';' as usize] = 2;
    table[b':' as usize] = 3;
    table[b')' as usize] = 1;
    table[0] = 1;
    table
};

fn parse_declarations_fast(
    decl_text: &str,
    limits: &StyleLimits,
    tokens: &mut Vec<Token>,
    scratch: &mut Vec<ExpandedDecl>,
    out: &mut Vec<IndexedDecl>,
    custom: &mut CustomNameSink<'_>,
    ctx: Context<'_>,
) {
    let simple = !decl_text
        .bytes()
        .any(|b| DECL_FALLBACK_BYTES[b as usize] == 1);
    if simple {
        scan_declarations_fast(decl_text, limits, scratch, out, custom, ctx);
        return;
    }
    let parsed = crate::syntax::parser::parse_declaration_list_into(decl_text, limits, tokens);
    for decl in &parsed {
        let name = decl.name_span.slice(decl_text);
        let value = decl.value_span.slice(decl_text);
        expand_raw_decl_into(
            name,
            value,
            decl.important,
            limits,
            scratch,
            out,
            custom,
            ctx,
        );
    }
}

/// Parses one declaration block and releases spare token scratch afterwards.
fn parse_decl_block(
    decl_text: &str,
    limits: &StyleLimits,
    tokens: &mut Vec<Token>,
    scratch: &mut Vec<ExpandedDecl>,
    out: &mut Vec<IndexedDecl>,
    custom: &mut CustomNameSink<'_>,
    ctx: Context<'_>,
) {
    parse_declarations_fast(decl_text, limits, tokens, scratch, out, custom, ctx);
    tokens.clear();
    if tokens.capacity() > MAX_RETAINED_TOKENS {
        tokens.shrink_to(SHRUNK_RETAINED_TOKENS);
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
    ctx: Context<'_>,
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
                emit_fast_decl(name, raw, limits, scratch, out, custom, ctx);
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
        emit_fast_decl(name, raw, limits, scratch, out, custom, ctx);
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
    ctx: Context<'_>,
) {
    let name = trim_css(name);
    let (value, important) = strip_trailing_important(raw_value);
    if name.starts_with("--") {
        // The block has no bracket, quote, escape, comment or bang, so any value is balanced.
        if is_valid_decl_name(name.as_bytes(), 0, name.len()) {
            push_custom_decl(name, trim_css(value), important, limits, out, custom, ctx);
        }
        return;
    }
    expand_decoded_decl(name, value, important, limits, scratch, out, custom, ctx);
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

/// Turns a URL of a sheet into an absolute one, or `None` to keep it as written.
pub type UrlResolver<'a> = &'a dyn Fn(&str) -> Option<String>;

/// An author stylesheet, optionally with the element that owns its style or link node.
#[derive(Clone, Copy)]
pub struct AuthorSheet<'a> {
    pub css: &'a str,
    pub owner: Option<NodeId>,
    pub resolve_url: Option<UrlResolver<'a>>,
}

impl std::fmt::Debug for AuthorSheet<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthorSheet")
            .field("css", &self.css)
            .field("owner", &self.owner)
            .field("resolve_url", &self.resolve_url.is_some())
            .finish()
    }
}

impl<'a> From<&'a str> for AuthorSheet<'a> {
    fn from(css: &'a str) -> Self {
        Self {
            css,
            owner: None,
            resolve_url: None,
        }
    }
}

pub fn build_rule_index<M: MediaEnv>(
    ua_css: &str,
    author_sheets: &[&str],
    media: &M,
    limits: &StyleLimits,
) -> RuleIndex {
    build_rule_index_with_owners(ua_css, author_sheets, media, limits)
}

pub fn build_rule_index_with_owners<'a, M: MediaEnv, S: Copy + Into<AuthorSheet<'a>>>(
    ua_css: &str,
    author_sheets: &[S],
    media: &M,
    limits: &StyleLimits,
) -> RuleIndex {
    build_rule_index_with_presence(ua_css, author_sheets, media, limits, None, false, None)
}

pub(crate) fn build_rule_index_with_presence<'a, M: MediaEnv, S: Copy + Into<AuthorSheet<'a>>>(
    ua_css: &str,
    author_sheets: &[S],
    media: &M,
    limits: &StyleLimits,
    presence: Option<&DocPresence>,
    quirks: bool,
    fallback: Option<UrlResolver<'_>>,
) -> RuleIndex {
    build_rule_index_dyn(
        ua_css,
        author_sheets,
        media,
        limits,
        presence,
        quirks,
        fallback,
    )
}

fn build_rule_index_dyn<'a, S: Copy + Into<AuthorSheet<'a>>>(
    ua_css: &str,
    author_sheets: &[S],
    media: &dyn MediaEnv,
    limits: &StyleLimits,
    presence: Option<&DocPresence>,
    quirks: bool,
    fallback: Option<UrlResolver<'_>>,
) -> RuleIndex {
    let mut index = RuleIndex {
        limits: *limits,
        ..RuleIndex::default()
    };
    index.append_sheet_with(
        ua_css,
        Origin::UserAgent,
        None,
        media,
        limits,
        presence,
        Context::default(),
    );
    for sheet in author_sheets {
        let sheet: AuthorSheet<'_> = (*sheet).into();
        let ctx = Context::new(quirks, sheet.resolve_url, fallback);
        index.append_sheet_with(
            sheet.css,
            Origin::Author,
            sheet.owner,
            media,
            limits,
            presence,
            ctx,
        );
    }
    index.publish_with(presence);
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
    expand_raw_decl_into(
        name,
        value,
        important,
        limits,
        &mut scratch,
        out,
        custom,
        Context::default(),
    );
}

fn push_decl(
    out: &mut Vec<IndexedDecl>,
    property: PropertyId,
    custom_id: u32,
    value: &str,
    important: bool,
    limits: &StyleLimits,
    sink: &mut CustomNameSink<'_>,
) {
    #[cfg(test)]
    crate::test_support::bump_work(1);
    // A grammar error in a substitution call drops the declaration here, so an earlier one wins.
    let compiled = compile_value(property, value, limits);
    if matches!(compiled, CompiledValue::Raw) && !sink.has_valid_calls(value) {
        return;
    }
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
        pending_shorthand: None,
        compiled,
        border_image_reset: false,
    });
}

fn push_alias_decl(
    out: &mut Vec<IndexedDecl>,
    property: PropertyId,
    alias: u32,
    value: &str,
    important: bool,
    sink: &mut CustomNameSink<'_>,
) {
    #[cfg(test)]
    crate::test_support::bump_work(1);
    if !sink.has_valid_calls(value) {
        return;
    }
    let Some(span) = sink.store(value) else {
        return;
    };
    out.push(IndexedDecl {
        property,
        custom_id: alias,
        value: span,
        important,
        pending_shorthand: None,
        compiled: CompiledValue::Raw,
        border_image_reset: false,
    });
}

/// Stores a pending shorthand's text once and pushes one decl per longhand.
fn push_pending_decls(
    out: &mut Vec<IndexedDecl>,
    shorthand: ShorthandId,
    longhands: &[PropertyId],
    value: &str,
    important: bool,
    sink: &mut CustomNameSink<'_>,
) {
    if !sink.has_valid_calls(value) {
        return;
    }
    let Some(span) = sink.store(value) else {
        return;
    };
    for &property in longhands {
        #[cfg(test)]
        crate::test_support::bump_work(1);
        out.push(IndexedDecl {
            property,
            custom_id: 0,
            value: span,
            important,
            pending_shorthand: Some(shorthand),
            compiled: CompiledValue::Raw,
            border_image_reset: false,
        });
    }
}

/// Pushes borrowed shorthand longhands into the index with `push_decl`.
struct ExpandedSink<'a, 'b, 'c, 'd> {
    out: &'a mut Vec<IndexedDecl>,
    custom: &'b mut CustomNameSink<'c>,
    important: bool,
    collapse_border_image: bool,
    border_image_reset_set: bool,
    limits: &'d StyleLimits,
}

impl<'x, 'a, 'b, 'c, 'd> BorrowedSink<'x> for ExpandedSink<'a, 'b, 'c, 'd> {
    fn emit(&mut self, property: PropertyId, value: Cow<'x, str>) {
        let before = self.out.len();
        {
            let (out, custom, important) = (&mut *self.out, &mut *self.custom, self.important);
            push_decl(out, property, 0, &value, important, self.limits, custom);
        }
        if self.collapse_border_image && !self.border_image_reset_set && self.out.len() > before {
            if let Some(entry) = self.out.last_mut() {
                entry.border_image_reset = true;
            }
            self.border_image_reset_set = true;
        }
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
        PropertyId::BorderSpacing | PropertyId::ColumnWidth => {
            !matches!(compiled, Px(v) if v >= 0.0)
        }
        PropertyId::LetterSpacing | PropertyId::WordSpacing | PropertyId::OutlineOffset => {
            !matches!(compiled, Px(_))
        }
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

#[allow(clippy::too_many_arguments)]
pub(crate) fn expand_raw_decl_into(
    name: &str,
    value: &str,
    important: bool,
    limits: &StyleLimits,
    scratch: &mut Vec<ExpandedDecl>,
    out: &mut Vec<IndexedDecl>,
    custom: &mut CustomNameSink<'_>,
    ctx: Context<'_>,
) {
    #[cfg(test)]
    crate::test_support::bump_work(1);
    let name = unescape_css(trim_css(name));
    let (name, value) = (name.as_ref(), trim_css(value));
    if name.starts_with("--") {
        // Text that is not one declaration value is dropped here, so every stored custom
        // property value re-parses as one value wherever it is embedded.
        let Some(value) = crate::properties::ext::syntax::declaration_value(value, limits) else {
            return;
        };
        push_custom_decl(name, value.as_ref(), important, limits, out, custom, ctx);
        return;
    }
    let normalized = crate::syntax::normalize_value(value);
    let value = trim_css(normalized.as_ref());
    expand_decoded_decl(name, value, important, limits, scratch, out, custom, ctx);
}

/// Expands a trimmed declaration whose name and value hold no escape or comment.
#[allow(clippy::too_many_arguments)]
fn expand_decoded_decl(
    name: &str,
    value: &str,
    important: bool,
    limits: &StyleLimits,
    scratch: &mut Vec<ExpandedDecl>,
    out: &mut Vec<IndexedDecl>,
    custom: &mut CustomNameSink<'_>,
    ctx: Context<'_>,
) {
    let value = rewrite_decl(name, value, ctx);
    let value = value.as_ref();
    if name.is_empty() || value.is_empty() {
        return;
    }
    // Prefixed names can be both a longhand alias and a shorthand, and the
    // shorthand wins; unprefixed names are never both, so longhand comes first.
    let prefixed = name.starts_with('-');
    let mut property = if prefixed {
        None
    } else {
        lookup_property(name)
    };
    if property.is_none() {
        if expand_shorthand_decl(name, value, important, limits, scratch, out, custom) {
            return;
        }
        if prefixed {
            property = lookup_property(name);
        }
    }
    if let Some(property) = property {
        let alias = parse::alias_kind(name);
        if alias != parse::ALIAS_NONE {
            if crate::cascade::apply::longhand_accepts_alias(alias, property, value, limits) {
                push_alias_decl(out, property, alias, value, important, custom);
            }
        } else {
            push_decl(out, property, 0, value, important, limits, custom);
        }
    }
}

fn push_custom_decl(
    name: &str,
    value: &str,
    important: bool,
    limits: &StyleLimits,
    out: &mut Vec<IndexedDecl>,
    custom: &mut CustomNameSink<'_>,
    ctx: Context<'_>,
) {
    if let Some(id) = custom.push(name) {
        let value = rewrite_decl(name, value, ctx);
        push_decl(
            out,
            PropertyId::Custom,
            id,
            value.as_ref(),
            important,
            limits,
            custom,
        );
    }
}

/// Expands `name` as a shorthand into `out`; false when it is not a shorthand.
fn expand_shorthand_decl(
    name: &str,
    value: &str,
    important: bool,
    limits: &StyleLimits,
    scratch: &mut Vec<ExpandedDecl>,
    out: &mut Vec<IndexedDecl>,
    custom: &mut CustomNameSink<'_>,
) -> bool {
    let Some(shorthand) = lookup_shorthand(name) else {
        return false;
    };
    if contains_substitution(value) {
        if let Some((_, longhands)) = shorthand_longhands(name) {
            let border = shorthand == ShorthandId::Border;
            let list = if border {
                &ALL_BORDER_SIDES[..]
            } else {
                longhands
            };
            let start = out.len();
            push_pending_decls(out, shorthand, list, value, important, custom);
            if border && out.len() > start {
                out[start].border_image_reset = true;
            }
            return true;
        }
    }
    let collapse = shorthand == ShorthandId::Border && parse_css_wide(value).is_none();
    let handled = {
        let mut sink = ExpandedSink {
            out: &mut *out,
            custom: &mut *custom,
            important,
            collapse_border_image: collapse,
            border_image_reset_set: false,
            limits,
        };
        expand_shorthand_borrowed_into(shorthand, value, limits, &mut sink, collapse)
    };
    if handled {
        return true;
    }
    scratch.clear();
    expand_shorthand_into(shorthand, value, limits, scratch);
    let start = out.len();
    for item in scratch.drain(..) {
        if collapse && BORDER_IMAGE_RESETS.contains(&item.property) {
            continue;
        }
        push_decl(
            out,
            item.property,
            0,
            &item.value,
            important,
            limits,
            custom,
        );
    }
    if collapse && out.len() > start {
        out[start].border_image_reset = true;
    }
    true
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
    let start = paren - 3;
    crate::values::var::is_func_at(bytes, start, b"var(")
        || crate::values::var::is_func_at(bytes, start, b"env(")
        || (start > 0 && crate::values::var::is_func_at(bytes, start - 1, b"attr("))
}

#[cfg(test)]
thread_local! {
    static SUBSTITUTION_SCAN_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Bytes scanned by `contains_substitution` so far.
#[cfg(test)]
pub(crate) fn substitution_scan_bytes() -> usize {
    SUBSTITUTION_SCAN_BYTES.with(|bytes| bytes.get())
}

/// Zero the substitution scan byte counter.
#[cfg(test)]
pub(crate) fn reset_substitution_scan_bytes() {
    SUBSTITUTION_SCAN_BYTES.with(|bytes| bytes.set(0));
}

#[inline(never)]
pub(crate) fn contains_substitution(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() < 4 {
        return false;
    }
    #[cfg(test)]
    SUBSTITUTION_SCAN_BYTES.with(|scanned| scanned.set(scanned.get() + bytes.len()));
    let mut has_paren = false;
    let mut pos = 3usize;
    let mut chunks = bytes[3..].chunks_exact(8);
    for chunk in &mut chunks {
        let mut buf = [0u8; 8];
        buf.copy_from_slice(chunk);
        let mut hits = match_byte(u64::from_le_bytes(buf), b'(');
        has_paren |= hits != 0;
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
        has_paren |= byte == b'(';
        if byte == b'(' && substitution_at(bytes, pos + offset) {
            return true;
        }
    }
    has_paren
        && crate::cascade::has_either_byte(bytes, b'\\', 0)
        && bytes.iter().enumerate().any(|(open, &byte)| {
            byte == b'(' && crate::values::var::escaped_call_at(bytes, open).is_some()
        })
}

const NO_LAYER: u16 = u16::MAX;
const MAX_LAYER_NODES: usize = NO_LAYER as usize - 1;

/// Layer names of one `@layer` prelude, each split into unescaped segments.
/// Comments are skipped and a single invalid name rejects the whole list.
fn parse_layer_names<'a>(prelude: &'a str, limits: &StyleLimits) -> Option<Vec<Vec<Cow<'a, str>>>> {
    with_tokens(prelude, limits, |tokens| {
        let mut names: Vec<Vec<Cow<'_, str>>> = Vec::new();
        let mut segments: Vec<Cow<'_, str>> = Vec::new();
        let mut expect_segment = true;
        for token in tokens {
            match token.kind {
                TokenKind::Whitespace | TokenKind::Eof => {}
                TokenKind::Ident if expect_segment => {
                    segments.push(unescape_css(token.span.slice(prelude)));
                    expect_segment = false;
                }
                TokenKind::Delim('.') if !expect_segment => expect_segment = true,
                TokenKind::Comma if !expect_segment => {
                    names.push(std::mem::take(&mut segments));
                    expect_segment = true;
                }
                _ => return None,
            }
        }
        if !expect_segment {
            names.push(segments);
            return Some(names);
        }
        if names.is_empty() && segments.is_empty() {
            return Some(names);
        }
        None
    })
}

#[derive(Clone, Debug)]
struct LayerNode {
    children: Vec<u32>,
    rank: u16,
    depth: u16,
}

#[derive(Clone, Copy, Debug)]
struct LayerEvent {
    parent: u16,
    node: u16,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct SheetState {
    origin: Origin,
    owner: Option<NodeId>,
    namespace_decls: Vec<String>,
    layer_events: Vec<LayerEvent>,
    pending_properties: Vec<(u16, PropertyRegistration)>,
    pub(crate) at_rules: Vec<CollectedAtRule>,
    decl_attr_names: Vec<String>,
    has_sibling_func: bool,
    active: bool,
}

enum ParsedScopeList {
    Parsed(SelectorList),
    Absent,
    Invalid,
}

enum ParentSel {
    Text(String),
    Compiled(NestingParent),
}

struct RuleCtx<'a> {
    origin: Origin,
    layer: u16,
    parent: Option<&'a ParentSel>,
    scope_id: Option<u32>,
    container_query: Option<u32>,
    owner: Option<NodeId>,
}

impl<'a> RuleCtx<'a> {
    fn new(
        origin: Origin,
        layer: u16,
        parent: Option<&'a ParentSel>,
        scope_id: Option<u32>,
        container_query: Option<u32>,
        owner: Option<NodeId>,
    ) -> Self {
        Self {
            origin,
            layer,
            parent,
            scope_id,
            container_query,
            owner,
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
        color_bits -> u8,
    );
}

struct Builder<'a, 'c> {
    media: &'a dyn MediaEnv,
    limits: &'a StyleLimits,
    /// `limits` reduced by the rule nesting depth already consumed.
    here: StyleLimits,
    depth: usize,
    presence: Option<&'a DocPresence>,
    index: &'a mut RuleIndex,
    atoms: AtomTable,
    normal_buckets: BucketBuilder,
    pseudo_buckets: [BucketBuilder; PSEUDO_BUCKET_COUNT],
    layers: Vec<LayerNode>,
    layer_index: FxHashMap<(Origin, Option<u16>, AtomId), u32>,
    layer_roots: Vec<u32>,
    source_order: u32,
    scratch_shorthand: Vec<ExpandedDecl>,
    sel_scratch: String,
    sel_flat: String,
    selector_scratch: Vec<CompiledSelector>,
    decl_tokens: Vec<Token>,
    namespaces: NamespaceMap,
    /// Direct-mapped cache of shared declaration blocks; dropped when the builder ends.
    raw_decl_dedup: Vec<(u64, u32, u32)>,
    /// Whether the block last passed to `push_raw_decl` calls attr().
    raw_reads_attr: bool,
    /// Whether the block last passed to `push_raw_decl` calls var(), env() or attr().
    raw_may_call: bool,
    sheet_slot: u16,
    ctx: Context<'c>,
}

impl<'a, 'c> Builder<'a, 'c> {
    fn new_for(
        index: &'a mut RuleIndex,
        media: &'a dyn MediaEnv,
        limits: &'a StyleLimits,
        presence: Option<&'a DocPresence>,
        namespaces: NamespaceMap,
        sheet_slot: u16,
        ctx: Context<'c>,
    ) -> Self {
        let atoms = std::mem::take(&mut index.atoms);
        let layers = std::mem::take(&mut index.layers);
        let layer_index = std::mem::take(&mut index.layer_index);
        let layer_roots = std::mem::take(&mut index.layer_roots);
        let source_order = index.source_order;
        Self {
            media,
            limits,
            here: *limits,
            depth: 0,
            presence,
            index,
            atoms,
            normal_buckets: BucketBuilder::default(),
            pseudo_buckets: std::array::from_fn(|_| BucketBuilder::default()),
            layers,
            layer_index,
            layer_roots,
            source_order,
            scratch_shorthand: Vec::new(),
            sel_scratch: String::new(),
            sel_flat: String::new(),
            selector_scratch: Vec::new(),
            decl_tokens: Vec::new(),
            namespaces,
            raw_decl_dedup: Vec::new(),
            raw_reads_attr: false,
            raw_may_call: false,
            sheet_slot,
            ctx,
        }
    }

    fn end_parse(self) {
        let Self {
            index,
            atoms,
            layers,
            layer_index,
            layer_roots,
            source_order,
            ..
        } = self;
        index.atoms = atoms;
        index.layers = layers;
        index.layer_index = layer_index;
        index.layer_roots = layer_roots;
        index.source_order = source_order;
    }
}

/// Fixed slot count of `Builder::raw_decl_dedup`; 64 KB peak, allocated on first use.
const RAW_DECL_DEDUP_SLOTS: usize = 4096;

#[derive(Clone, Copy)]
struct BucketLink {
    rule: u32,
    next: u32,
    /// Rules in the list from this link on.
    len: u32,
}

#[derive(Default)]
struct BucketBuilder {
    ids: FxHashMap<AtomId, u32>,
    classes: FxHashMap<AtomId, u32>,
    tags: FxHashMap<AtomId, u32>,
    attrs: FxHashMap<AtomId, u32>,
    /// One list per map key, heads stored one-based in the maps.
    links: Vec<BucketLink>,
    universal: Vec<u32>,
    universal_unconditional: Vec<u32>,
    universal_anc: Vec<(u32, [u64; 2])>,
    by_attr: Vec<u32>,
    root_rules: Vec<u32>,
}

impl BucketBuilder {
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
        let len = list_len(&self.links, *head) + 1;
        self.links.push(BucketLink {
            rule: idx,
            next: *head,
            len,
        });
        *head = stored;
    }

    /// Files a rule under its subject keys. Without document counts, a compound with several
    /// classes goes to the smallest bucket, so a class shared by most rules does not collect them.
    fn push_selector(
        &mut self,
        atoms: &mut AtomTable,
        selector: &CompiledSelector,
        presence: Option<&DocPresence>,
        idx: u32,
        ancestor_mask: [u64; 2],
    ) {
        if presence.is_none() {
            let smallest = rarest_rightmost_class(&selector.ops, |class| {
                let head = atoms.get(class).and_then(|atom| self.classes.get(&atom));
                list_len(&self.links, head.copied().unwrap_or(0))
            });
            if let Some(class) = smallest {
                self.push(atoms, RightmostKeyRef::Class(class), idx, ancestor_mask);
                return;
            }
        }
        for_each_rightmost_key_with_presence(selector, presence, |key| {
            self.push(atoms, key, idx, ancestor_mask);
        });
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
    [
        "layer",
        "container",
        "scope",
        "property",
        "page",
        "font-face",
        "counter-style",
        "keyframes",
    ]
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
    if limits.max_nesting_depth == 0 {
        return None;
    }
    let rules = DEFAULT_UA_SCAN.get_or_init(|| {
        let defaults = StyleLimits::default();
        let mut keep_at = |_: &str, _: &str| true;
        scan_stylesheet_fast(src, &defaults, &mut keep_at)
    });
    Some(rules.as_slice())
}

/// Declarations of one style rule: pre-scanned spans or one raw block text.
enum DeclBlock<'s> {
    Spans { src: &'s str, decls: &'s [RawDecl] },
    Text(&'s str),
}

impl Builder<'_, '_> {
    /// Expands one declaration block into `index.decls`, gated per declaration.
    /// Returns the pushed range and whether a kept declaration sets `content`.
    fn expand_decl_block(
        &mut self,
        block: DeclBlock<'_>,
        has_content_hint: bool,
    ) -> (u32, u32, bool) {
        let start = self.index.decls.len() as u32;
        let limits = &self.here;
        let scratch = &mut self.scratch_shorthand;
        let mut custom =
            CustomNameSink::new(&mut self.index.custom_names, 0, &mut self.index.decl_arena);
        let out = &mut self.index.decls;
        let mut sibling_func = false;
        let len = match block {
            DeclBlock::Spans { src, decls } => {
                for raw in decls {
                    let name = raw.name_span.slice(src);
                    let value = raw.value_span.slice(src);
                    let funcs = scan_decl_funcs(value);
                    sibling_func |= funcs.sibling || funcs.random;
                    custom.may_call = funcs.subst;
                    expand_raw_decl_into(
                        name,
                        value,
                        raw.important,
                        limits,
                        scratch,
                        out,
                        &mut custom,
                        self.ctx,
                    );
                }
                (out.len() as u32).saturating_sub(start)
            }
            DeclBlock::Text(text) => {
                let funcs = scan_decl_funcs(text);
                sibling_func |= funcs.sibling || funcs.random;
                custom.may_call = funcs.subst;
                parse_decl_block(
                    text,
                    limits,
                    &mut self.decl_tokens,
                    scratch,
                    out,
                    &mut custom,
                    self.ctx,
                );
                (out.len() as u32).saturating_sub(start)
            }
        };
        if let Some(sheet) = self.index.sheets.get_mut(self.sheet_slot as usize) {
            sheet.has_sibling_func |= sibling_func;
        }
        let has_content = has_content_hint
            && self
                .index
                .decls
                .get(start as usize..start as usize + len as usize)
                .unwrap_or(&[])
                .iter()
                .any(|d| d.property == PropertyId::Content);
        (start, len, has_content)
    }

    fn add_sheet(&mut self, src: &str, owner: Option<NodeId>, origin: Origin) {
        if u32::try_from(src.len()).is_err() {
            return;
        }
        let media = self.media;
        let limits = self.limits;
        let mut media_cache: TextMap<String, (u16, bool)> = TextMap::default();
        let mut keep_at = |name: &str, prelude: &str, depth: u16| {
            let here = limits.reduced_by(depth);
            if !trim_css(name)
                .trim_start_matches('@')
                .eq_ignore_ascii_case("media")
            {
                return keep_at_rule(name, prelude, media, &here);
            }
            let key = trim_css(prelude);
            match media_cache.get(key) {
                Some(&(cached_depth, verdict)) if cached_depth == depth => return verdict,
                _ => {}
            }
            let verdict = keep_at_rule(name, prelude, media, &here);
            media_cache.insert(key.to_owned(), (depth, verdict));
            verdict
        };
        self.reserve_sheet(src.len());
        let ctx = RuleCtx::new(origin, u16::MAX, None, None, None, owner);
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
        } else {
            scan_stylesheet_fast_streaming_filtered(src, limits, &mut keep_at, |rule| {
                self.add_fast_rule_checked(&rule, src, &ctx, 0);
            });
        }
    }

    /// Reserves per-sheet index storage up front, capped to avoid over-allocation.
    fn reserve_sheet(&mut self, src_len: usize) {
        if src_len < 16 {
            return;
        }
        let hint = (src_len / 64).clamp(4, 4096);
        self.index.rule_meta.reserve(hint);
        self.index.decls.reserve(hint.saturating_mul(4).min(4096));
        self.index.custom_names.reserve(hint / 4);
        self.index.decl_arena.reserve((src_len / 2).min(64 * 1024));
        self.index
            .lazy_decl_arena
            .reserve((src_len / 2).min(64 * 1024));
    }

    fn add_fast_rule_checked(
        &mut self,
        rule: &FastRule,
        src: &str,
        ctx: &RuleCtx<'_>,
        depth: usize,
    ) {
        if !self.try_add_property_rule(rule, src, ctx.layer) {
            self.add_fast_rule(rule, src, ctx, depth);
        }
    }

    #[inline(never)]
    fn try_add_property_rule(&mut self, rule: &FastRule, src: &str, layer: u16) -> bool {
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
        self.register_property(*name, *prelude, decls, src, layer);
        true
    }

    fn register_property(
        &mut self,
        name: Span,
        prelude: Span,
        decls: Vec<RawDecl>,
        src: &str,
        layer: u16,
    ) {
        let sheet = Stylesheet {
            rules: vec![Rule::At(AtRule {
                name_span: name,
                prelude_span: prelude,
                block_span: None,
                nested_rules: Vec::new(),
                decl_start: 0,
                decl_len: decls.len() as u32,
            })],
            decls,
        };
        let Some(Rule::At(at)) = sheet.rules.first() else {
            return;
        };
        let limits = self.limits;
        if let Some(reg) = parse_one_property(src, &sheet, at, limits) {
            if let Some(state) = self.index.sheets.get_mut(self.sheet_slot as usize) {
                state.pending_properties.push((layer, reg));
            }
        }
    }

    fn add_fast_rule(&mut self, rule: &FastRule, src: &str, ctx: &RuleCtx<'_>, depth: usize) {
        self.set_depth(depth);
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
        if depth + 1 >= usize::from(self.limits.max_nesting_depth) {
            return;
        }
        let text = rule_span.slice(src);
        let sheet = parse_stylesheet(text, &self.limits_here());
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
        let limits = self.limits_here();
        if let Some(value) = parse_at_rule(name, prelude, block, src, &limits) {
            self.push_at_rule(ctx, value);
            return;
        }
        let child = if name.eq_ignore_ascii_case("layer") {
            let child = self.enter_layer(prelude, block.is_some(), ctx);
            if child.is_none() && block.is_some() {
                return;
            }
            child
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

    fn push_at_rule(&mut self, ctx: &RuleCtx<'_>, value: AtRuleValue) {
        let Some(sheet) = self.index.sheets.get_mut(self.sheet_slot as usize) else {
            return;
        };
        let order = sheet.at_rules.len() as u32;
        sheet.at_rules.push(CollectedAtRule {
            sheet_slot: self.sheet_slot,
            owner: ctx.owner,
            origin: ctx.origin,
            layer: ctx.layer,
            order,
            value,
        });
    }

    fn add_fast_children(
        &mut self,
        nested: &[FastRule],
        src: &str,
        ctx: &RuleCtx<'_>,
        depth: usize,
    ) {
        if depth + 1 >= usize::from(self.limits.max_nesting_depth) {
            return;
        }
        for rule in nested {
            self.add_fast_rule_checked(rule, src, ctx, depth + 1);
        }
    }

    #[inline(never)]
    fn add_leaf_style(&mut self, selector: Span, decls: Span, src: &str, ctx: &RuleCtx<'_>) {
        let raw_sel = trim_css(selector.slice(src));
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
        if ctx.parent.is_some() {
            if self.parse_nested_selector(raw_sel, ctx, false).is_none() {
                return;
            }
        } else {
            if raw_sel.as_bytes().contains(&b'|') {
                let prepared = prepare_selector(Cow::Borrowed(raw_sel), ctx.scope_id.is_some());
                if parse_selector_list_with_namespaces(&prepared, &self.here, &self.namespaces)
                    .is_err()
                {
                    return;
                }
            }
            let selector_text: Cow<'_, str> = if ctx.scope_id.is_none() {
                if let Some(presence) = self.presence {
                    self.sel_scratch.clear();
                    match filter_selector_list_text_limits(
                        raw_sel,
                        presence,
                        &self.here,
                        &mut self.sel_scratch,
                    ) {
                        FilteredSelector::Dead => return,
                        FilteredSelector::AllAlive => Cow::Borrowed(raw_sel),
                        FilteredSelector::Filtered => Cow::Borrowed(self.sel_scratch.as_str()),
                    }
                } else {
                    Cow::Borrowed(raw_sel)
                }
            } else {
                Cow::Borrowed(raw_sel)
            };
            let selector_text = prepare_selector(selector_text, ctx.scope_id.is_some());
            if !parse_selectors_into(
                &selector_text,
                &self.here,
                &self.namespaces,
                None,
                self.presence,
                &mut self.selector_scratch,
            ) {
                return;
            }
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

    fn limits_here(&self) -> StyleLimits {
        self.here
    }

    /// Records the rule nesting depth and the limits left after it.
    fn set_depth(&mut self, depth: usize) {
        self.depth = depth;
        self.here = self
            .limits
            .reduced_by(u16::try_from(depth).unwrap_or(u16::MAX));
    }

    /// Enters one rule nesting level for the child rules of a style or at-rule.
    fn add_nested_rules(
        &mut self,
        rules: &[Rule],
        src: &str,
        decls: &[RawDecl],
        ctx: &RuleCtx<'_>,
    ) {
        self.set_depth(self.depth + 1);
        self.add_rules(rules, src, decls, ctx);
        self.set_depth(self.depth - 1);
    }

    #[cold]
    #[inline(never)]
    fn add_rules(&mut self, rules: &[Rule], src: &str, decls: &[RawDecl], ctx: &RuleCtx<'_>) {
        if self.depth >= usize::from(self.limits.max_nesting_depth) {
            return;
        }
        for rule in rules {
            #[cfg(test)]
            crate::test_support::bump_work(1);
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
        let parsed = if ctx.parent.is_some() {
            match self.parse_nested_selector(raw, ctx, true) {
                Some(parsed) => parsed,
                None => return,
            }
        } else {
            let selector_text = prepare_selector(Cow::Borrowed(raw), ctx.scope_id.is_some());
            if !parse_selectors_into(
                &selector_text,
                &self.here,
                &self.namespaces,
                None,
                self.presence,
                &mut self.selector_scratch,
            ) {
                return;
            }
            NestedParse {
                flat: None,
                nesting: None,
            }
        };
        let parent_sel = if rule.nested_rules.is_empty() {
            None
        } else {
            let text = parsed.flat.as_deref().unwrap_or(raw);
            Some(self.child_parent_sel(ctx, &parsed, text))
        };
        if !self.selector_scratch.is_empty() && rule.decl_len > 0 {
            let lo = rule.decl_start as usize;
            let hi = rule.decl_start.saturating_add(rule.decl_len) as usize;
            let block = DeclBlock::Spans {
                src,
                decls: decls.get(lo..hi).unwrap_or(&[]),
            };
            let (start, len, has_content) = self.expand_decl_block(block, true);
            if len > 0 {
                self.push_rules(ctx, (start, len), has_content, None);
            }
        }
        let Some(parent_sel) = parent_sel else {
            return;
        };
        let child = RuleCtx::new(
            ctx.origin,
            ctx.layer,
            Some(&parent_sel),
            ctx.scope_id,
            ctx.container_query,
            ctx.owner,
        );
        self.add_nested_rules(&rule.nested_rules, src, decls, &child);
    }

    fn parse_nested_selector(
        &mut self,
        raw: &str,
        ctx: &RuleCtx<'_>,
        keep_flat: bool,
    ) -> Option<NestedParse> {
        let parent = ctx.parent?;
        let mut nesting = match parent {
            ParentSel::Compiled(parent) if raw.is_empty() => {
                self.selector_scratch.clear();
                self.selector_scratch.extend_from_slice(&parent.rule_list);
                return Some(NestedParse {
                    flat: None,
                    nesting: Some(parent.clone()),
                });
            }
            ParentSel::Compiled(parent) => Some(parent.clone()),
            ParentSel::Text(_) if raw.is_empty() => None,
            ParentSel::Text(text) => match nested_choice(text, raw, &self.here) {
                NestedChoice::Invalid => return None,
                NestedChoice::Flat => None,
                NestedChoice::Compiled => {
                    Some(self.compile_parent_text(text, ctx.scope_id.is_some())?)
                }
            },
        };
        if let Some(parent) = nesting.take() {
            if !parse_selectors_into(
                raw,
                &self.here,
                &self.namespaces,
                Some(&parent),
                self.presence,
                &mut self.selector_scratch,
            ) {
                return None;
            }
            return Some(NestedParse {
                flat: None,
                nesting: Some(parent),
            });
        }
        let ParentSel::Text(text) = parent else {
            return None;
        };
        if raw.is_empty() {
            // Declarations after a nested rule keep the parent's own selectors.
            self.sel_flat.clear();
            self.sel_flat.push_str(text);
        } else {
            flatten_flat(text, raw, &mut self.sel_flat);
        }
        let flat = keep_flat.then(|| self.sel_flat.clone());
        let selector_text = prepare_selector(
            Cow::Borrowed(self.sel_flat.as_str()),
            ctx.scope_id.is_some(),
        );
        if !parse_selectors_into(
            &selector_text,
            &self.here,
            &self.namespaces,
            None,
            self.presence,
            &mut self.selector_scratch,
        ) {
            return None;
        }
        Some(NestedParse {
            flat,
            nesting: None,
        })
    }

    fn compile_parent_text(&self, text: &str, scoped: bool) -> Option<NestingParent> {
        let mut list = Vec::new();
        let prepared = prepare_selector(Cow::Borrowed(text), scoped);
        parse_selector_list_with_namespaces_into(
            prepared.as_ref(),
            &self.here,
            &self.namespaces,
            &mut list,
        )
        .ok()?;
        Some(NestingParent::from_selectors(list, None))
    }

    fn child_parent_sel(&self, ctx: &RuleCtx<'_>, parsed: &NestedParse, text: &str) -> ParentSel {
        let outer = parsed.nesting.as_ref().or(match ctx.parent {
            Some(ParentSel::Compiled(parent)) => Some(parent),
            _ => None,
        });
        let list = &self.selector_scratch;
        let cheap_text = list.len() <= MAX_FLAT_NESTED_PARTS
            && list.iter().all(|s| s.pseudo_element.is_none())
            && (list.len() <= 1 || list.iter().all(|s| s.specificity == list[0].specificity));
        if outer.is_none() && cheap_text {
            return ParentSel::Text(text.to_owned());
        }
        ParentSel::Compiled(NestingParent::from_selectors(list.clone(), outer))
    }

    #[cold]
    #[inline(never)]
    fn add_at(&mut self, at: &AtRule, src: &str, decls: &[RawDecl], ctx: &RuleCtx<'_>) {
        let name = lower_at_name(at.name_span.slice(src));
        let prelude = trim_css(at.prelude_span.slice(src));
        match name.as_str() {
            "property" if ctx.parent.is_none() => {
                let lo = at.decl_start as usize;
                let hi = lo.saturating_add(at.decl_len as usize);
                if let Some(own) = decls.get(lo..hi) {
                    let layer = ctx.layer;
                    self.register_property(at.name_span, at.prelude_span, own.to_vec(), src, layer);
                }
                return;
            }
            "media" if eval_media_query_list(prelude, &self.media, &self.limits_here()) => {}
            "supports" if eval_supports_condition(prelude, &self.limits_here()) => {}
            "page" | "font-face" | "counter-style" | "keyframes" if ctx.parent.is_none() => {
                let limits = self.limits_here();
                if let Some(value) = parse_at_rule(&name, prelude, at.block_span, src, &limits) {
                    self.push_at_rule(ctx, value);
                }
                return;
            }
            "layer" => return self.add_layer(at, src, decls, ctx),
            "container" => return self.add_container(at, src, decls, ctx),
            "scope" => {
                let Some(child) = self.scope_ctx(prelude, ctx) else {
                    return;
                };
                self.add_nested_rules(&at.nested_rules, src, decls, &child);
                return;
            }
            _ => return,
        }
        self.add_nested_rules(&at.nested_rules, src, decls, ctx);
    }

    #[cold]
    #[inline(never)]
    fn container_ctx<'a>(&mut self, prelude: &str, ctx: &RuleCtx<'a>) -> Option<RuleCtx<'a>> {
        let limits = self.limits_here();
        let mut compiled = compile_container_query(prelude, &limits);
        compiled.parent = ctx.container_query;
        let id = u32::try_from(self.index.container_queries.len()).ok()?;
        if id == RuleMeta::NONE {
            return None;
        }
        self.index.container_queries.push(compiled);
        Some(RuleCtx::new(
            ctx.origin,
            ctx.layer,
            ctx.parent,
            ctx.scope_id,
            Some(id),
            ctx.owner,
        ))
    }

    #[cold]
    #[inline(never)]
    fn scope_ctx<'a>(&mut self, prelude: &str, ctx: &RuleCtx<'a>) -> Option<RuleCtx<'a>> {
        let scope_id = self.resolve_scope(prelude, ctx.scope_id, ctx.owner)?;
        Some(RuleCtx::new(
            ctx.origin,
            ctx.layer,
            ctx.parent,
            Some(scope_id),
            ctx.container_query,
            ctx.owner,
        ))
    }

    #[cold]
    #[inline(never)]
    fn add_container(&mut self, at: &AtRule, src: &str, decls: &[RawDecl], ctx: &RuleCtx<'_>) {
        let prelude = trim_css(at.prelude_span.slice(src));
        let Some(child) = self.container_ctx(prelude, ctx) else {
            return;
        };
        self.add_nested_rules(&at.nested_rules, src, decls, &child);
    }

    fn push_raw_decl(&mut self, decl_text: &str) -> Option<(u16, u32, u32)> {
        let rewritten = rewrite_block(decl_text, self.limits, self.ctx);
        let decl_text = rewritten.as_ref();
        let mut hash = FNV_START;
        fold_bytes(&mut hash, decl_text.as_bytes());
        if self.raw_decl_dedup.is_empty() {
            self.raw_decl_dedup.resize(RAW_DECL_DEDUP_SLOTS, (0, 0, 0));
        }
        let slot = (hash as usize) & (RAW_DECL_DEDUP_SLOTS - 1);
        if let Some(&(cached_hash, start, end)) = self.raw_decl_dedup.get(slot) {
            let existing = self.index.lazy_decl_arena.get(start as usize..end as usize);
            if cached_hash == hash && existing == Some(decl_text) {
                // First insert already scanned this text and recorded its attr() names.
                self.raw_reads_attr = crate::values::attr::contains_call(decl_text);
                self.raw_may_call = crate::values::var::contains_call(decl_text);
                return Some((0, start, end));
            }
        }
        let buf = &mut self.index.lazy_decl_arena;
        let start = u32::try_from(buf.len()).ok()?;
        let len = u32::try_from(decl_text.len()).ok()?;
        let end = start.checked_add(len)?;
        buf.push_str(decl_text);
        if let Some(entry) = self.raw_decl_dedup.get_mut(slot) {
            *entry = (hash, start, end);
        }
        let funcs = scan_decl_funcs(decl_text);
        self.raw_reads_attr = funcs.attr;
        self.raw_may_call = funcs.subst;
        if let Some(sheet) = self.index.sheets.get_mut(self.sheet_slot as usize) {
            sheet.has_sibling_func |= funcs.sibling || funcs.random;
            if funcs.attr {
                crate::values::attr::append_names(decl_text, &mut sheet.decl_attr_names);
            }
        }
        Some((0, start, end))
    }

    #[cold]
    #[inline(never)]
    fn add_leaf_eager(&mut self, ctx: &RuleCtx<'_>, decl_text: &str, has_content: bool) {
        let (start, len, has_content) =
            self.expand_decl_block(DeclBlock::Text(decl_text), has_content);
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
        let Some(name) = name else {
            let node = self.push_layer_node(parent)?;
            self.record_layer_event(parent, node);
            return Some(node);
        };
        let existing = self.atoms.get(name);
        let known =
            existing.and_then(|atom| self.layer_index.get(&(origin, parent, atom)).copied());
        if let Some(index) = known {
            let node = index as u16;
            self.record_layer_event(parent, node);
            return Some(node);
        }
        if self.layers.len() >= MAX_LAYER_NODES {
            return None;
        }
        // A name is interned only when its layer is kept.
        let atom = match existing {
            Some(atom) => atom,
            None => self.atoms.intern(name),
        };
        let index = self.push_layer_node(parent)?;
        self.layer_index
            .insert((origin, parent, atom), u32::from(index));
        self.record_layer_event(parent, index);
        Some(index)
    }

    fn record_layer_event(&mut self, parent: Option<u16>, node: u16) {
        let event = LayerEvent {
            parent: parent.unwrap_or(NO_LAYER),
            node,
        };
        if let Some(state) = self.index.sheets.get_mut(self.sheet_slot as usize) {
            state.layer_events.push(event);
        }
    }

    fn push_layer_node(&mut self, parent: Option<u16>) -> Option<u16> {
        let next = self.layers.len();
        if next >= MAX_LAYER_NODES {
            return None;
        }
        let depth = match parent.and_then(|node| self.layers.get(node as usize)) {
            Some(node) => node.depth.saturating_add(1),
            None => 1,
        };
        let index = next as u32;
        self.layers.push(LayerNode {
            children: Vec::new(),
            rank: 0,
            depth,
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
        let parent = (ctx.layer != NO_LAYER).then_some(ctx.layer);
        let names = parse_layer_names(prelude, &self.limits_here())?;
        // Every name is validated and depth-checked before any node or atom exists.
        let enclosing = parent
            .and_then(|index| self.layers.get(index as usize))
            .map_or(0usize, |node| node.depth as usize);
        if names.iter().any(|segments| {
            enclosing.saturating_add(segments.len()) > self.limits.max_nesting_depth as usize
        }) {
            return None;
        }
        if !has_block {
            for segments in &names {
                let _ = self.ensure_layer_segments(parent, segments, ctx.origin);
            }
            return None;
        }
        let layer = match names.as_slice() {
            [] => self.ensure_layer(parent, None, ctx.origin)?,
            [segments] => self.ensure_layer_segments(parent, segments, ctx.origin)?,
            _ => return None,
        };
        Some(RuleCtx::new(
            ctx.origin,
            layer,
            ctx.parent,
            ctx.scope_id,
            ctx.container_query,
            ctx.owner,
        ))
    }

    /// Ensures every segment of one layer name as a nested layer; `None` when invalid.
    fn ensure_layer_segments(
        &mut self,
        parent: Option<u16>,
        segments: &[Cow<'_, str>],
        origin: Origin,
    ) -> Option<u16> {
        let mut layer = parent;
        for segment in segments {
            #[cfg(test)]
            crate::test_support::bump_work(1);
            layer = Some(self.ensure_layer(layer, Some(segment.as_ref()), origin)?);
        }
        layer
    }

    #[inline(never)]
    fn add_layer(&mut self, at: &AtRule, src: &str, decls: &[RawDecl], ctx: &RuleCtx<'_>) {
        let prelude = trim_css(at.prelude_span.slice(src));
        let Some(child) = self.enter_layer(prelude, at.block_span.is_some(), ctx) else {
            return;
        };
        self.add_nested_rules(&at.nested_rules, src, decls, &child);
    }

    #[cold]
    #[inline(never)]
    fn resolve_scope(
        &mut self,
        prelude: &str,
        inherited: Option<u32>,
        owner: Option<NodeId>,
    ) -> Option<u32> {
        let stripped = crate::conditional::strip_comments(prelude);
        let prelude = trim_css(&stripped);
        let (root_text, rest) = if prelude.starts_with('(') {
            let (root_text, rest) = take_paren_group(prelude)?;
            (Some(root_text), rest)
        } else {
            (None, prelude)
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
            limit = match self.parse_scope_limit(limit_text) {
                ParsedScopeList::Parsed(list) => Some(list),
                ParsedScopeList::Absent => None,
                ParsedScopeList::Invalid => return None,
            };
        }
        let root = match root_text {
            Some(text) => match self.parse_scope_list(text) {
                ParsedScopeList::Parsed(list) => ScopeRoot::Selectors(list),
                _ => return None,
            },
            None => match owner {
                Some(node) => ScopeRoot::Node(node),
                None => match self.parse_scope_list(":root") {
                    ParsedScopeList::Parsed(list) => ScopeRoot::Selectors(list),
                    _ => return None,
                },
            },
        };
        let (root_matcher, root_bloom_mask) = match &root {
            ScopeRoot::Selectors(list) => {
                let matcher = self.build_scope_matcher(list)?;
                let mask = matcher.bloom_mask;
                (matcher, mask)
            }
            ScopeRoot::Node(_) => (ScopeMatcher::default(), [0; 2]),
        };
        let limit_matcher = match &limit {
            Some(list) => Some(self.build_scope_matcher(list)?),
            None => None,
        };
        let limit_bloom_mask = limit_matcher.as_ref().map_or([0; 2], |m| m.bloom_mask);
        let id = self.index.scopes.len() as u32;
        self.index.scopes.push(ScopeDef {
            root,
            limit,
            parent: inherited,
            root_matcher,
            limit_matcher,
            root_bloom_mask,
            limit_bloom_mask,
        });
        Some(id)
    }

    #[cold]
    fn parse_scope_limit(&mut self, text: &str) -> ParsedScopeList {
        if trim_css(text).is_empty() {
            return ParsedScopeList::Invalid;
        }
        let prepared = scope_selector_text(text);
        self.parse_scope_list(&prepared)
    }

    #[cold]
    #[inline(never)]
    fn parse_scope_list(&mut self, text: &str) -> ParsedScopeList {
        let limits = &self.limits_here();
        let namespaces = &self.namespaces;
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
    fn build_scope_matcher(&mut self, list: &SelectorList) -> Option<ScopeMatcher> {
        let mut matcher = ScopeMatcher {
            bloom_mask: bloom_intersection(&list.selectors),
            ..ScopeMatcher::default()
        };
        for selector in &list.selectors {
            #[cfg(test)]
            crate::test_support::bump_work(1);
            let simple = selector.pseudo_element.is_none();
            let op = match &selector.ops[..] {
                [op] if simple => Some(op),
                _ if simple => scoped_simple_op(&selector.ops),
                _ => None,
            };
            let added = op.is_some_and(|op| self.push_scope_atom(&mut matcher, op));
            if selector.ops.len() != 1 || !added {
                matcher.complex.selectors.push(selector.clone());
            }
        }
        matcher.finish_simple_atoms();
        Some(matcher)
    }

    fn push_scope_atom(&mut self, matcher: &mut ScopeMatcher, op: &SelectorOp) -> bool {
        match op {
            SelectorOp::Class(class) => {
                let atom = self.atoms.intern(class);
                matcher.simple_atom_flags.push((atom, SIMPLE_CLASS_FLAG));
            }
            SelectorOp::Tag {
                name,
                ns: NamespaceMatch::Any | NamespaceMatch::Unprefixed,
            } => {
                let atom = self.atoms.intern_ascii_lowercase(name);
                matcher.simple_atom_flags.push((atom, SIMPLE_TAG_FLAG));
            }
            SelectorOp::Id(id) => {
                let atom = self.atoms.intern(id);
                matcher.simple_atom_flags.push((atom, SIMPLE_ID_FLAG));
            }
            _ => return false,
        }
        true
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
        let container_query_id = ctx.container_query.unwrap_or(RuleMeta::NONE);
        let mut list = std::mem::take(&mut self.selector_scratch);
        let order = self.source_order;
        self.source_order = self.source_order.wrapping_add(1);
        let (reads_attr, may_call) = self.note_decl_attrs(range, raw);
        let sheet_slot = self.sheet_slot;
        for selector in list.drain(..) {
            #[cfg(test)]
            crate::test_support::bump_work(1);
            let ancestor_mask = ancestor_mask(&selector.ops);
            let requires_state = rightmost_compound_state(&selector.ops);
            let (rule, mut meta) = IndexedRule::new(
                selector,
                ctx,
                order,
                range,
                content,
                raw,
                container_query_id,
                sheet_slot,
            );
            if reads_attr {
                meta.mark_reads_attr();
            }
            if may_call {
                meta.mark_may_call();
            }
            self.index
                .rule_filters
                .push(RuleFilter::new(ancestor_mask, requires_state, &meta));
            self.index.rules.push(rule);
            self.index.rule_meta.push(meta);
        }
        self.selector_scratch = list;
    }

    /// Records attr() names and call flags for a rule's declarations.
    fn note_decl_attrs(&mut self, range: (u32, u32), raw: Option<(u16, u32, u32)>) -> (bool, bool) {
        if raw.is_some() {
            return (self.raw_reads_attr, self.raw_may_call);
        }
        let lo = range.0 as usize;
        let hi = lo.saturating_add(range.1 as usize);
        let mut calls = false;
        let mut may_call = false;
        let mut names = Vec::new();
        for decl in self.index.decls.get(lo..hi).unwrap_or(&[]) {
            if !matches!(decl.compiled, CompiledValue::Raw) {
                continue;
            }
            may_call = true;
            if let Some(value) = decl.value.get(&self.index.decl_arena) {
                if crate::values::attr::contains_call(value) {
                    calls = true;
                    crate::values::attr::append_names(value, &mut names);
                }
            }
        }
        if let Some(sheet) = self.index.sheets.get_mut(self.sheet_slot as usize) {
            sheet.decl_attr_names.extend(names);
        }
        (calls, may_call)
    }

    fn bucket_indexed(&mut self, idx: u32, rules: &Chunked<IndexedRule>, metas: &[RuleMeta]) {
        let (Some(rule), Some(meta)) = (rules.get(idx as usize), metas.get(idx as usize)) else {
            return;
        };
        let Some(filter) = self.index.rule_filters.get(idx as usize).copied() else {
            return;
        };
        self.index.has_has_rules |= rule.selector.flags.uses_has;
        self.index.has_scope_rules |= meta.scope_id().is_some();
        self.index.has_container_rules |= meta.container_query_id().is_some();
        self.index.track_ancestor_filter |=
            filter.ancestor_mask != [0, 0] || rule.selector.flags.has_branch_masks;
        self.record_referenced_names(&rule.selector);
        self.classify_structural(&rule.selector);
        let mut seen = FxHashSet::default();
        self.record_ancestor_keys(&rule.selector.ops, false, &mut seen);
        self.classify_attr_sharing(&rule.selector.ops);
        let pseudo_slot = pseudo_slot_for(rule.selector.pseudo_element);
        let ancestor_mask = filter.ancestor_mask;
        let root_only = is_root_or_host_only(&rule.selector);
        if pseudo_slot.is_some() || root_only || is_unconditional_universal(rule, meta, &filter) {
            self.bucket_special(idx, rule, meta, pseudo_slot, filter, root_only);
        } else {
            let presence = self.presence;
            let Self {
                atoms,
                normal_buckets,
                ..
            } = self;
            normal_buckets.push_selector(atoms, &rule.selector, presence, idx, ancestor_mask);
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
            let atom = atoms.intern(id);
            index.set_atom_flag(atom, ATOM_FLAG_REFERENCED_ID);
            if id.bytes().any(|b| b.is_ascii_uppercase()) {
                let lower = atoms.intern_ascii_lowercase(id);
                index.set_atom_flag(lower, ATOM_FLAG_REFERENCED_ID);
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
        filter: RuleFilter,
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
        let ancestor_mask = filter.ancestor_mask;
        let unconditional_universal = is_unconditional_universal(rule, meta, &filter);
        let Self {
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
            target.push_selector(atoms, &rule.selector, presence, idx, ancestor_mask);
            if unconditional_universal {
                target.universal_unconditional.push(idx);
            }
        }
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
        let mut seen = FxHashSet::default();
        let (pos_only, mut hard) = compound_hard_flags(compound, &mut seen);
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
        let mut cache = Vec::new();
        if self.record_scope_keys(compound, ancestor_hash_mask, sibling_mask, &mut cache) {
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

    fn record_scope_keys(
        &mut self,
        compound: &[SelectorOp],
        anc: [u64; 2],
        sib: [u64; 2],
        cache: &mut Vec<(usize, bool)>,
    ) -> bool {
        if compound.iter().any(has_direct_scope) {
            self.record_compound_scope(compound, anc, sib);
            return true;
        }
        for op in compound {
            if !matches!(op, SelectorOp::Is(_)) {
                continue;
            }
            let Some(list) = nested_selector_list(op) else {
                continue;
            };
            if list.is_empty() {
                continue;
            }
            let key = list.as_ptr() as usize;
            if let Some(&(_, all)) = cache.iter().find(|(seen, _)| *seen == key) {
                if all {
                    return true;
                }
                continue;
            }
            let mut all = true;
            for branch in list {
                let branch_compound = rightmost_compound(&branch.ops);
                if !self.record_scope_keys(branch_compound, anc, sib, cache) {
                    all = false;
                }
            }
            cache.push((key, all));
            if all {
                return true;
            }
        }
        false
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
            self.index.set_atom_flag(atom, ATOM_FLAG_STRUCTURAL_ATTR);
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
            StructuralKey::Id(atom) => self
                .index
                .set_atom_flag(atom, ATOM_FLAG_STRUCTURAL_PARENT_ID),
            StructuralKey::Class(atom) => self
                .index
                .set_atom_flag(atom, ATOM_FLAG_STRUCTURAL_PARENT_CLASS),
            StructuralKey::Tag(atom) => self
                .index
                .set_atom_flag(atom, ATOM_FLAG_STRUCTURAL_PARENT_TAG),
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
            StructuralKey::Id(atom) => self
                .index
                .set_atom_flag(atom, ATOM_FLAG_STRUCTURAL_ANCESTOR_ID),
            StructuralKey::Class(atom) => self
                .index
                .set_atom_flag(atom, ATOM_FLAG_STRUCTURAL_ANCESTOR_CLASS),
            StructuralKey::Tag(atom) => self
                .index
                .set_atom_flag(atom, ATOM_FLAG_STRUCTURAL_ANCESTOR_TAG),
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
        visit_selector_ops(ops, &mut |op| {
            visit_op_dependencies(op, &mut |dependency| match dependency {
                Dependency::Attr(attr) => self.record_attr_sharing(attr),
                Dependency::Tag(_, ns)
                    if !matches!(ns, NamespaceMatch::Any | NamespaceMatch::Unprefixed) =>
                {
                    self.index.has_namespace_rules = true;
                }
                Dependency::Lang => self.index.has_lang_rules = true,
                Dependency::Dir => self.index.has_dir_rules = true,
                Dependency::Empty => self.index.has_empty_rules = true,
                _ => {}
            });
        });
    }

    fn record_attr_sharing(&mut self, attr: &AttrSelector) {
        let atom = self.atoms.intern_ascii_lowercase(&attr.name);
        let value = attr.value.as_deref().unwrap_or("");
        let known = &mut self.index.attr_predicates;
        let tests = self.index.attr_tests.entry(atom).or_default();
        if tests.by_value {
            return;
        }
        let substring_ci = attr.op == AttrOp::Substring && attr.case_insensitive;
        let duplicate = !substring_ci
            && tests.preds.iter().any(|&idx| {
                known.get(idx as usize).is_some_and(|pred| {
                    pred.op == attr.op
                        && pred.case_insensitive == attr.case_insensitive
                        && pred.value == value
                })
            });
        if substring_ci || tests.preds.len() >= MAX_TESTS_PER_ATTR {
            tests.by_value = true;
        } else if !duplicate {
            tests.preds.push(known.len() as u32);
            known.push(AttrPredicate {
                attr: atom,
                op: attr.op,
                value: value.to_owned(),
                case_insensitive: attr.case_insensitive,
            });
        }
        self.index.attr_key_hashed = known.len() > 64 || tests.by_value;
    }

    #[inline(never)]
    fn record_ancestor_keys(
        &mut self,
        ops: &[SelectorOp],
        nested: bool,
        seen: &mut FxHashSet<(usize, bool)>,
    ) {
        let mut in_ancestors = nested;
        for op in ops {
            if let SelectorOp::Combinator(kind) = op {
                if !nested {
                    in_ancestors = matches!(kind, Combinator::Child | Combinator::Descendant);
                }
                continue;
            }
            if in_ancestors {
                self.record_ancestor_op(op, seen);
                continue;
            }
            // A list on the element itself can still name ancestors: ":where(.a > .b)".
            let (mut list, mut branch_nested, mut skip) = (None, false, false);
            visit_op_dependencies(op, &mut |dependency| match dependency {
                Dependency::Nested(nested) => list = Some(nested),
                Dependency::ShadowHost => branch_nested = true,
                Dependency::Descendants | Dependency::SiblingPosition => skip = true,
                _ => {}
            });
            let Some(list) = list.filter(|_| !skip) else {
                continue;
            };
            if !seen.insert((list.as_ptr() as usize, branch_nested)) {
                continue;
            }
            for branch in list {
                self.record_ancestor_keys(&branch.ops, branch_nested, seen);
            }
        }
    }

    fn record_ancestor_op(&mut self, op: &SelectorOp, seen: &mut FxHashSet<(usize, bool)>) {
        visit_op_dependencies(op, &mut |dependency| match dependency {
            Dependency::Class(name) => {
                let atom = self.atoms.intern(name);
                self.index.set_atom_flag(atom, ATOM_FLAG_ANCESTOR_CLASS);
            }
            Dependency::Tag(name, _) if !name.is_empty() => {
                let atom = self.atoms.intern_ascii_lowercase(name);
                self.index.set_atom_flag(atom, ATOM_FLAG_ANCESTOR_TAG);
            }
            Dependency::Attr(_)
            | Dependency::Part
            | Dependency::State(_)
            | Dependency::Lang
            | Dependency::Dir => self.index.has_ancestor_attr_or_state = true,
            Dependency::Nested(list) => {
                if !seen.insert((list.as_ptr() as usize, true)) {
                    return;
                }
                for branch in list {
                    self.record_ancestor_keys(&branch.ops, true, seen);
                }
            }
            _ => {}
        });
    }

    fn rebuild_derived(&mut self) {
        let scopes = std::mem::take(&mut self.index.scopes);
        for scope in &scopes {
            let root_selectors: &[CompiledSelector] = match &scope.root {
                ScopeRoot::Selectors(list) => &list.selectors,
                ScopeRoot::Node(_) => &[],
            };
            let has_has = root_selectors.iter().any(|s| s.flags.uses_has)
                || scope
                    .limit
                    .as_ref()
                    .is_some_and(|l| l.selectors.iter().any(|s| s.flags.uses_has));
            self.index.has_has_rules |= has_has;
            let limits = scope.limit.iter().flat_map(|l| &l.selectors);
            for selector in root_selectors.iter().chain(limits) {
                self.classify_attr_sharing(&selector.ops);
            }
        }
        self.index.scopes = scopes;
        let rules = std::mem::take(&mut self.index.rules);
        let metas = std::mem::take(&mut self.index.rule_meta);
        for idx in 0..rules.len() {
            self.bucket_indexed(idx as u32, &rules, &metas);
        }
        self.index.rules = rules;
        self.index.rule_meta = metas;
    }

    fn finish(self) {
        let Self {
            index,
            mut atoms,
            mut normal_buckets,
            mut pseudo_buckets,
            presence,
            layers,
            layer_index,
            layer_roots,
            source_order,
            limits,
            mut decl_tokens,
            mut scratch_shorthand,
            raw_decl_dedup,
            ..
        } = self;
        drop(raw_decl_dedup);
        let mut scope_buckets = BucketBuilder::default();
        for (sid, scope) in index.scopes.iter().enumerate() {
            // An element can start a scope or limit one, so both lists name candidates.
            let root_selectors: &[CompiledSelector] = match &scope.root {
                ScopeRoot::Selectors(root) => &root.selectors,
                ScopeRoot::Node(_) => {
                    scope_buckets.push(&mut atoms, RightmostKeyRef::Universal, sid as u32, [0, 0]);
                    &[]
                }
            };
            let limits = scope.limit.iter().flat_map(|limit| &limit.selectors);
            for sel in root_selectors.iter().chain(limits) {
                for_each_rightmost_key_with_presence(sel, None, |key| {
                    let key = match key {
                        RightmostKeyRef::Attr(_) => RightmostKeyRef::Universal,
                        other => other,
                    };
                    scope_buckets.push(&mut atoms, key, sid as u32, [0, 0]);
                });
            }
        }
        index.id = next_rule_index_id();
        index.atoms = atoms;
        index.layers = layers;
        index.layer_index = layer_index;
        index.layer_roots = layer_roots;
        index.source_order = source_order;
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
        scope_buckets.finish_into(&index.atoms, &mut index.scope_buckets);
        drop(scope_buckets);
        index.has_pseudo_rules = index.pseudo_buckets.iter().any(|bucket| !bucket.is_empty());
        index.has_unscoped_structural = index.has_unscoped_nth_or_sib;
        let ancestor_flags = ATOM_FLAG_ANCESTOR_TAG
            | ATOM_FLAG_ANCESTOR_CLASS
            | ATOM_FLAG_STRUCTURAL_ANCESTOR_CLASS
            | ATOM_FLAG_STRUCTURAL_ANCESTOR_TAG
            | ATOM_FLAG_STRUCTURAL_ANCESTOR_ID;
        let track_ancestor_filter = index.track_ancestor_filter
            || index.has_any_atom_flag(ancestor_flags)
            || index.has_ancestor_attr_or_state
            || !index.structural_ancestor_masks.is_empty()
            || index.has_structural_ancestor_exact
            || !index.scopes.is_empty()
            || !index.normal.universal_anc_rules().is_empty();
        let mut has_lazy_rules = false;
        let mut author_rule_count = 0u16;
        for meta in index.rule_meta.iter() {
            has_lazy_rules |= meta.raw_decl().is_some();
            if meta.origin == Origin::Author {
                author_rule_count = author_rule_count.saturating_add(1);
            }
        }
        index.has_lazy_rules = has_lazy_rules;
        index.author_rule_count = author_rule_count;
        index.track_ancestor_filter = track_ancestor_filter;
        index.doc_presence_filtered = presence.is_some();
        index.feature_set_enabled = presence.is_none();
        index.has_non_inherited_inherit_keyword =
            scan_non_inherited_inherit(index, limits, &mut decl_tokens, &mut scratch_shorthand);
        for name in &mut index.decl_attr_names {
            name.make_ascii_lowercase();
        }
        index.decl_attr_names.sort_unstable();
        index.decl_attr_names.dedup();
        index.has_attr_decls = !index.decl_attr_names.is_empty()
            || index.rule_meta.iter().any(|meta| meta.reads_attr());
        index.shrink_to_fit();
    }
}

#[cfg(test)]
thread_local! {
    static INHERIT_SCAN_DECLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn scan_non_inherited_inherit(
    index: &RuleIndex,
    limits: &StyleLimits,
    tokens: &mut Vec<Token>,
    scratch: &mut Vec<ExpandedDecl>,
) -> bool {
    // The rules of one selector list are adjacent and share a declaration range, so
    // comparing with the previous rule checks each block once.
    let mut last_raw = None;
    let mut last_eager = None;
    for meta in &index.rule_meta {
        if meta.origin == Origin::UserAgent {
            continue;
        }
        if let Some((_, start, end)) = meta.raw_decl() {
            if last_raw.replace((start, end)) == Some((start, end)) {
                continue;
            }
            let Some(text) = index.lazy_decl_arena.get(start as usize..end as usize) else {
                continue;
            };
            if !contains_substitution(text)
                && !text
                    .as_bytes()
                    .windows(7)
                    .any(|window| window.eq_ignore_ascii_case(b"inherit"))
            {
                continue;
            }
            let mut names = Vec::new();
            let mut arena = String::new();
            let mut custom = CustomNameSink::new(&mut names, 0, &mut arena);
            custom.may_call = meta.may_call();
            let mut out = Vec::new();
            parse_decl_block(
                text,
                limits,
                tokens,
                scratch,
                &mut out,
                &mut custom,
                Context::default(),
            );
            #[cfg(test)]
            INHERIT_SCAN_DECLS.with(|count| count.set(count.get() + out.len()));
            if decls_parent_dependent(&out, &arena) {
                return true;
            }
            continue;
        }
        let range = (meta.decl_start, meta.decl_len);
        if last_eager.replace(range) == Some(range) {
            continue;
        }
        let start = meta.decl_start as usize;
        let end = start.saturating_add(meta.decl_len as usize);
        let Some(decls) = index.decls.get(start..end) else {
            continue;
        };
        if decls_parent_dependent(decls, &index.decl_arena) {
            return true;
        }
    }
    false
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

/// Pseudo-elements with a bucket: the five that generate boxes and the five resolved on
/// request.
pub(crate) const PSEUDO_BUCKET_COUNT: usize = 10;

pub(crate) fn pseudo_slot_for(pseudo: Option<PseudoElement>) -> Option<usize> {
    match pseudo {
        Some(PseudoElement::Before) => Some(0),
        Some(PseudoElement::After) => Some(1),
        Some(PseudoElement::Marker) => Some(2),
        Some(PseudoElement::FirstLine) => Some(3),
        Some(PseudoElement::FirstLetter) => Some(4),
        Some(PseudoElement::Placeholder) => Some(5),
        Some(PseudoElement::Selection) => Some(6),
        Some(PseudoElement::Backdrop) => Some(7),
        Some(PseudoElement::FileSelectorButton) => Some(8),
        Some(PseudoElement::PickerIcon) => Some(9),
        _ => None,
    }
}

fn is_unconditional_universal(rule: &IndexedRule, meta: &RuleMeta, filter: &RuleFilter) -> bool {
    meta.scope_id().is_none()
        && meta.container_query_id().is_none()
        && filter.requires_state.is_empty()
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

fn list_has_hard(list: &[CompiledSelector], seen: &mut FxHashSet<usize>) -> (bool, bool) {
    let mut pos_only = false;
    let mut hard = false;
    for selector in list {
        let (sel_pos, sel_hard) = compound_hard_flags(&selector.ops, seen);
        pos_only |= sel_pos;
        hard |= sel_hard;
    }
    (pos_only, hard)
}

fn compound_hard_flags(ops: &[SelectorOp], seen: &mut FxHashSet<usize>) -> (bool, bool) {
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
            SelectorOp::Is(list) => {
                if !seen.insert(list.as_ptr() as usize) {
                    continue;
                }
                let (list_pos, list_hard) = list_has_hard(list, seen);
                pos_only |= list_pos;
                hard |= list_hard;
            }
            SelectorOp::Not(list) => {
                let (list_pos, list_hard) = list_has_hard(list, seen);
                pos_only |= list_pos;
                hard |= list_hard;
            }
            _ => {}
        }
    }
    (pos_only, hard)
}

/// Length of the list at a one-based `head`; zero is the empty list.
fn list_len(links: &[BucketLink], head: u32) -> u32 {
    let link = (head as usize).checked_sub(1).and_then(|at| links.get(at));
    link.map_or(0, |link| link.len)
}

fn pack_buckets(
    pending: FxHashMap<AtomId, u32>,
    links: &[BucketLink],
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
            let Some(entry) = links.get((link - 1) as usize) else {
                break;
            };
            scratch.push(entry.rule);
            link = entry.next;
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
    nesting: Option<&NestingParent>,
    presence: Option<&DocPresence>,
    out: &mut Vec<CompiledSelector>,
) -> bool {
    let parsed = match nesting {
        Some(nesting) => parse_selector_list_nesting_into(text, limits, namespaces, nesting, out),
        None => parse_selector_list_with_namespaces_into(text, limits, namespaces, out),
    };
    if parsed.is_err() {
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
        None | Some(
            PseudoElement::Before
                | PseudoElement::After
                | PseudoElement::Marker
                | PseudoElement::FirstLine
                | PseudoElement::FirstLetter
                | PseudoElement::Placeholder
                | PseudoElement::Selection
                | PseudoElement::Backdrop
                | PseudoElement::FileSelectorButton
                | PseudoElement::PickerIcon
                | PseudoElement::Part
                | PseudoElement::Slotted
        )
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

fn atom_flag_matches(
    atoms: &AtomTable,
    entries: &[(AtomId, u8)],
    flag: u8,
    value: &str,
    quirks: bool,
) -> bool {
    if entries.is_empty() {
        return false;
    }
    if !quirks {
        let Some(atom) = atoms.get(value) else {
            return false;
        };
        let key = atom.as_u32();
        return entries
            .binary_search_by_key(&key, |&(id, _)| id.as_u32())
            .ok()
            .and_then(|index| entries.get(index))
            .is_some_and(|&(_, bits)| bits & flag != 0);
    }
    entries
        .iter()
        .any(|&(atom, bits)| bits & flag != 0 && atoms.resolve(atom).eq_ignore_ascii_case(value))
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
    let bytes = s.as_bytes();
    let (mut depth, mut index) = (1u32, 1usize);
    while index < bytes.len() {
        if let Some(next) = skip_opaque(bytes, index, bytes.len()) {
            index = next;
            continue;
        }
        match bytes[index] {
            b'(' => depth += 1,
            b')' if depth == 1 => return Some((s.get(1..index)?, s.get(index + 1..)?)),
            b')' => depth -= 1,
            _ => {}
        }
        index += 1;
    }
    None
}

const MAX_FLAT_NESTED_PARTS: usize = 16;
const MAX_STRUCTURAL_ANCESTOR_MASKS: usize = 256;
const MAX_STRUCTURAL_SIBLING_MASKS: usize = 256;

struct NestedParse {
    flat: Option<String>,
    nesting: Option<NestingParent>,
}

enum NestedChoice {
    Flat,
    Compiled,
    Invalid,
}

fn prepare_selector<'t>(text: Cow<'t, str>, scoped: bool) -> Cow<'t, str> {
    if scoped {
        Cow::Owned(scope_selector_text(&text))
    } else {
        text
    }
}

/// Extracts the simple compound of a `:where(:scope) <simple>` scope limit selector.
fn scoped_simple_op(ops: &[SelectorOp]) -> Option<&SelectorOp> {
    let [op, SelectorOp::Combinator(Combinator::Descendant), SelectorOp::Is(scope)] = ops else {
        return None;
    };
    let branch = scope.first()?;
    if scope.len() != 1
        || !matches!(
            branch.ops.as_ref(),
            [SelectorOp::Pseudo(PseudoClass::Scope)]
        )
    {
        return None;
    }
    Some(op)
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
    let (mut anchored, mut bracket) = (false, 0u32);
    let mut i = 0usize;
    while let Some(&b) = bytes.get(i) {
        if let Some(next) = skip_opaque(bytes, i, bytes.len()) {
            let mut end = next.min(part.len());
            while end < part.len() && !part.is_char_boundary(end) {
                end += 1;
            }
            out.push_str(part.get(i..end).unwrap_or(""));
            i = end;
            continue;
        }
        let Some(ch) = part.get(i..).and_then(|s| s.chars().next()) else {
            break;
        };
        match b {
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
                anchored |= part
                    .get(i..)
                    .and_then(|rest| rest.get(..6))
                    .is_some_and(|w| w.eq_ignore_ascii_case(":scope"));
                out.push(':');
            }
            _ => out.push(ch),
        }
        i += ch.len_utf8();
    }
    (out, anchored)
}

fn nested_choice(parent: &str, child: &str, limits: &StyleLimits) -> NestedChoice {
    let (parents, children) = (split_commas(parent), split_commas(child));
    let complex = parents.iter().any(|p| parent_has_combinator(p));
    let multi_parent = parents.len() > 1;
    let mut compiled = parents.len().saturating_mul(children.len()) > MAX_FLAT_NESTED_PARTS
        || parents.iter().any(|p| parent_has_pseudo_element(p));
    for child in &children {
        let (suffix, needs) = child_amp_flags(child, complex);
        if suffix {
            return NestedChoice::Invalid;
        }
        compiled |= needs || (multi_parent && next_bare_amp(child, 0).is_some());
    }
    if multi_parent && !parents_same_specificity(&parents, limits) {
        compiled = true;
    }
    if compiled {
        NestedChoice::Compiled
    } else {
        NestedChoice::Flat
    }
}

fn flatten_flat(parent: &str, child: &str, out: &mut String) {
    let (parents, children) = (split_commas(parent), split_commas(child));
    out.clear();
    let mut first = true;
    for p in &parents {
        for c in &children {
            if !first {
                out.push_str(", ");
            }
            first = false;
            if next_bare_amp(c, 0).is_some() {
                scan_flattened_child(p, c, |segment| out.push_str(segment));
            } else {
                out.push_str(p);
                out.push(' ');
                out.push_str(c);
            }
        }
    }
}

/// Whether `parent` may contain a combinator; false positives only cost speed.
fn parent_has_combinator(parent: &str) -> bool {
    parent
        .bytes()
        .any(|b| b.is_ascii_whitespace() || matches!(b, b'>' | b'+' | b'~'))
}

/// Whether a parent selector names a pseudo-element, which `:is()` rejects.
fn parent_has_pseudo_element(parent: &str) -> bool {
    const LEGACY: [&str; 5] = [
        ":before",
        ":after",
        ":first-line",
        ":first-letter",
        ":marker",
    ];
    let bytes = parent.as_bytes();
    let mut index = 0usize;
    let mut bracket = 0u32;
    while index < bytes.len() {
        if let Some(next) = skip_opaque(bytes, index, bytes.len()) {
            index = next;
            continue;
        }
        match bytes[index] {
            b'[' => bracket += 1,
            b']' => bracket = bracket.saturating_sub(1),
            b':' if bracket == 0 => {
                let rest = parent.get(index..).unwrap_or("");
                if rest.starts_with("::")
                    || LEGACY.iter().any(|name| {
                        rest.get(..name.len())
                            .is_some_and(|head| head.eq_ignore_ascii_case(name))
                    })
                {
                    return true;
                }
            }
            _ => {}
        }
        index += 1;
    }
    false
}

/// Whether every parent in the list has the same specificity.
fn parents_same_specificity(parents: &[&str], limits: &StyleLimits) -> bool {
    let mut common = None;
    for parent in parents {
        let Ok(list) = parse_selector_list(parent, limits) else {
            return false;
        };
        let Some(spec) = list.selectors.first().map(|s| s.specificity) else {
            return false;
        };
        if common.is_some_and(|seen| seen != spec) {
            return false;
        }
        common = Some(spec);
    }
    true
}

/// Scans bare `&` in `child`: `(invalid suffix, needs :is() over the parent)`.
fn child_amp_flags(child: &str, parent_complex: bool) -> (bool, bool) {
    let bytes = child.as_bytes();
    let (mut suffix, mut needs) = (false, false);
    let mut at = 0usize;
    while let Some(i) = next_bare_amp(child, at) {
        suffix |= bytes.get(i + 1).is_some_and(|&b| is_css_ident_byte(b));
        if i > 0 {
            let prev = bytes[i - 1];
            let branch = matches!(prev, b',' | b'(');
            let spaced = prev.is_ascii_whitespace() || matches!(prev, b'>' | b'+' | b'~');
            needs |= !branch && (parent_complex || !spaced);
        }
        at = i + 1;
    }
    (suffix, needs)
}

/// Byte offset of the next bare `&` at or after `from`, skipping strings and comments.
fn next_bare_amp(child: &str, from: usize) -> Option<usize> {
    let bytes = child.as_bytes();
    let mut index = from;
    while index < bytes.len() {
        if let Some(next) = skip_opaque(bytes, index, bytes.len()) {
            index = next;
            continue;
        }
        if bytes[index] == b'&' {
            return Some(index);
        }
        index += 1;
    }
    None
}

// Copies strings, escapes and comments verbatim and replaces bare `&` with `parent`.
fn scan_flattened_child(parent: &str, child: &str, mut emit: impl FnMut(&str)) -> (usize, bool) {
    scan_child_parts(parent.len(), child, |part| emit(part.unwrap_or(parent)))
}

// Sizes each bare `&` as `parent_len` bytes so a list can be measured before it is built.
fn scan_child_parts(
    parent_len: usize,
    child: &str,
    mut emit: impl FnMut(Option<&str>),
) -> (usize, bool) {
    let mut len = 0usize;
    let mut has_amp = false;
    let mut segment = 0usize;
    while let Some(i) = next_bare_amp(child, segment) {
        if segment < i {
            let text = child.get(segment..i).unwrap_or("");
            emit(Some(text));
            len += text.len();
        }
        emit(None);
        len += parent_len;
        has_amp = true;
        segment = i + 1;
    }
    if segment < child.len() {
        let text = child.get(segment..).unwrap_or("");
        emit(Some(text));
        len += text.len();
    }
    (len, has_amp)
}

fn split_commas(s: &str) -> Vec<&str> {
    CommaSplitter::new(s).map(trim_css).collect()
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

    fn rule_rank(index: &RuleIndex, rule: usize) -> u16 {
        index.layer_rank(index.rule_meta[rule].layer)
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
    fn flatten_flat_preserves_strings() {
        let mut out = String::new();
        flatten_flat(".card", r#"[href*="a&b"]"#, &mut out);
        assert_eq!(out, r#".card [href*="a&b"]"#);
        flatten_flat(".card", r#"& [href*="a&b"]"#, &mut out);
        assert_eq!(out, r#".card [href*="a&b"]"#);
        flatten_flat(".card", r#".a\&b"#, &mut out);
        assert_eq!(out, r#".card .a\&b"#);
        flatten_flat(".card", "&:hover", &mut out);
        assert_eq!(out, ".card:hover");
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
        parse_declarations_fast(
            src,
            &limits,
            &mut tokens,
            &mut t,
            &mut fast,
            &mut a,
            Context::default(),
        );
        for decl in crate::syntax::parse_declaration_list(src, &limits) {
            let name = decl.name_span.slice(src);
            let value = decl.value_span.slice(src);
            let important = decl.important;
            expand_raw_decl_into(
                name,
                value,
                important,
                &limits,
                &mut t,
                &mut slow,
                &mut b,
                Context::default(),
            );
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
        parse_declarations_fast(
            src,
            &limits,
            &mut tokens,
            &mut tmp,
            &mut out,
            &mut sink,
            Context::default(),
        );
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
        parse_declarations_fast(
            src,
            &limits,
            &mut tokens,
            &mut tmp,
            &mut out,
            &mut sink,
            Context::default(),
        );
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
                    name,
                    value,
                    important,
                    &limits,
                    &mut tmp,
                    &mut slow,
                    &mut sink,
                    Context::default(),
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
            let lower = value.to_ascii_lowercase();
            let named = |name: &str| {
                lower.match_indices(name).any(|(at, _)| {
                    let before = lower[..at].chars().next_back();
                    !before.is_some_and(|c| c.is_alphanumeric() || matches!(c, '-' | '_'))
                })
            };
            named("var(") || named("env(")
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
            "-var(--x)",
            "--env(x)",
            "1px -var(--x) var(--y)",
            "calc(1px -var(--x))",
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
    fn contains_substitution_handles_escaped_names() {
        assert!(contains_substitution("v\\61 r(--x)"));
        assert!(contains_substitution("a\\74 tr(x)"));
        assert!(!contains_substitution("c\\61 lc(1px)"));
    }

    #[test]
    fn border_normal_expansion_collapses_border_image() {
        let (decls, _) = pending("border", "1px solid red");
        assert_eq!(decls.len(), 12);
        assert_eq!(decls[0].property, PropertyId::BorderTopWidth);
        assert!(decls[0].border_image_reset);
        assert!(decls[1..].iter().all(|decl| !decl.border_image_reset));
        assert!(decls
            .iter()
            .all(|decl| !BORDER_IMAGE_RESETS.contains(&decl.property)));
        let (wide, _) = pending("border", "inherit");
        assert_eq!(wide.len(), 17);
        assert!(wide.iter().all(|decl| !decl.border_image_reset));
    }

    #[test]
    fn pending_substitution_shorthand_expands_to_longhands() {
        let (decls, arena) = pending("border", "var(--b)");
        assert_eq!(decls.len(), 12);
        assert!(decls[0].border_image_reset);
        assert!(decls[1..].iter().all(|decl| !decl.border_image_reset));
        for decl in &decls {
            assert_eq!(decl.value.get(&arena), Some("var(--b)"));
            assert_eq!(decl.pending_shorthand, Some(ShorthandId::Border));
            assert_eq!(decl.custom_id, 0);
        }
        assert_eq!(decls[0].property, PropertyId::BorderTopWidth);
        assert!(decls
            .iter()
            .all(|decl| decl.property != PropertyId::BorderImageSource));
        let (top, _) = pending("border-top", "var(--w) solid var(--c)");
        assert_eq!(top.len(), 3);
        assert!(!top
            .iter()
            .any(|decl| decl.property == PropertyId::BorderImageSource));
        let (env, env_arena) = pending("margin", "ENV(safe-area-inset-top)");
        assert_eq!(env.len(), 4);
        assert_eq!(env[0].pending_shorthand, Some(ShorthandId::Margin));
        assert_eq!(
            env[0].value.get(&env_arena),
            Some("ENV(safe-area-inset-top)")
        );
        let (margin, margin_arena) = pending("margin", "var(--m)");
        assert_eq!(margin.len(), 4);
        assert_eq!(margin_arena.len(), "var(--m)".len());
        for decl in &margin {
            assert_eq!(decl.value, margin[0].value);
            assert_eq!(decl.value.get(&margin_arena), Some("var(--m)"));
            assert_eq!(decl.pending_shorthand, Some(ShorthandId::Margin));
        }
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
        expand_raw_decl_into(
            "--a",
            "1",
            false,
            &limits,
            &mut tmp,
            &mut decls,
            &mut sink,
            Context::default(),
        );
        expand_raw_decl_into(
            "--b",
            "2",
            false,
            &limits,
            &mut tmp,
            &mut decls,
            &mut sink,
            Context::default(),
        );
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
    fn scope_comments_relative_limits_and_implicit_root() {
        let index = index_for(
            "@scope (.w)/**/to (.b, > .c) { p { color: red } } @scope to (.stop) { p { color: red } }",
        );
        assert_eq!(index.scopes.len(), 2);
        assert!(index.scopes[0].limit.is_some());
        assert!(index.scopes[1].limit.is_some());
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
            false,
            None,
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
            false,
            None,
        );
        assert!(index.scopes.is_empty());
        for prelude in [
            "@scope (.card) to (> .stop) { p { color: red } }",
            "@scope (.card) to (+ .stop) { p { color: red } }",
            "@scope (.card) to (~ .stop) { p { color: red } }",
        ] {
            let index = build_rule_index(
                "",
                &[prelude],
                &DefaultMediaEnv::default(),
                &StyleLimits::default(),
            );
            assert_eq!(index.scopes.len(), 1);
            assert!(index.scopes[0].limit.is_some());
        }
        let bad = "@scope (.card) to (>) { p { color: red } }";
        let index = build_rule_index(
            "",
            &[bad],
            &DefaultMediaEnv::default(),
            &StyleLimits::default(),
        );
        assert!(index.scopes.is_empty());
    }

    #[test]
    fn scope_matcher_stores_only_prelude_atoms() {
        let measure = |n_layers: usize, n_scopes: usize| -> usize {
            let mut css = String::from("@layer ");
            for i in 0..n_layers {
                if i > 0 {
                    css.push(',');
                }
                css.push_str(&format!("l{i}"));
            }
            css.push(';');
            for _ in 0..n_scopes {
                css.push_str("@scope (x) to (x) { x { color: red } }");
            }
            let index = build_rule_index(
                "",
                &[&css],
                &DefaultMediaEnv::default(),
                &StyleLimits::default(),
            );
            index
                .scopes
                .iter()
                .map(|scope| {
                    let limit = scope
                        .limit_matcher
                        .as_ref()
                        .map_or(0, |matcher| matcher.simple_atom_flags.len());
                    scope.root_matcher.simple_atom_flags.len() + limit
                })
                .sum()
        };
        let mem1 = measure(500, 200);
        let mem2 = measure(1000, 400);
        assert_eq!(mem1, 400);
        assert!(mem2 <= mem1 * 3, "entries=({mem1},{mem2})");
    }

    #[test]
    fn scope_matcher_simple_atoms_match_tags_ids_and_classes() {
        use crate::dom::TestDom;
        let index = index_for("@scope (.Root) to (#limit) { p { color: red } }");
        let scope = &index.scopes[0];
        let mut dom = TestDom::new();
        let el = dom.create_element("div");
        dom.set_attr(el, "class", "root");
        dom.set_attr(el, "id", "LIMIT");
        dom.append_child(dom.root(), el);
        let matches = |index: &RuleIndex, dom: &TestDom, node, matcher: &_, quirks| {
            let mut cache = MatchCache::default();
            index.matches_scope_matcher(dom, node, matcher, quirks, &mut cache)
        };
        assert!(!matches(&index, &dom, el, &scope.root_matcher, false));
        assert!(matches(&index, &dom, el, &scope.root_matcher, true));
        let limit = scope.limit_matcher.as_ref().expect("limit matcher");
        assert!(!matches(&index, &dom, el, limit, false));
        assert!(matches(&index, &dom, el, limit, true));
        let tag_index = index_for("@scope (x) { p { color: red } }");
        let mut tag_dom = TestDom::new();
        let x = tag_dom.create_element("X");
        tag_dom.append_child(tag_dom.root(), x);
        let matcher = &tag_index.scopes[0].root_matcher;
        assert!(matches(&tag_index, &tag_dom, x, matcher, false));
    }

    #[test]
    fn nested_at_property_rules_register() {
        let index = index_for(
            "@layer q { @supports (display: grid) { @property --z { syntax: \"<color>\"; inherits: false; initial-value: red } } }",
        );
        assert!(index.properties.iter().any(|reg| reg.name == "--z"));
    }

    #[test]
    fn property_rules_register_once_per_sheet_with_last_wins() {
        use crate::cssom::{PropertySyntax, SyntaxType};
        let css = "@property --a { syntax: \"<color>\"; inherits: false; initial-value: red } \
                   @property --b { syntax: \"<number>\"; inherits: false; initial-value: 1 } \
                   @property --a { syntax: \"<length>\"; inherits: true; initial-value: 2px }";
        let index = index_for(css);
        assert_eq!(index.properties.iter().count(), 2);
        let a = index.properties.get("--a").expect("--a registered");
        assert_eq!(a.syntax, PropertySyntax::Simple(SyntaxType::Length));
        assert!(a.inherits);
        assert!(index.properties.get("--b").is_some());
    }

    #[test]
    fn nested_layers_rank_before_parent_and_later_siblings() {
        let css = "@layer a, b; @layer a { @layer s { div { color: red } } } \
                   @layer b { div { color: blue } }";
        let index = index_for(css);
        assert_eq!(index.rules.len(), 2);
        assert!(rule_rank(&index, 0) < rule_rank(&index, 1));
        let nested = index_for("@layer a { @layer s { div { color: red } } div { color: blue } }");
        assert_eq!(nested.rules.len(), 2);
        assert!(rule_rank(&nested, 0) < rule_rank(&nested, 1));
        let sibling = index_for("@layer a { div { color: blue } } @layer b { div { color: red } }");
        assert_eq!(sibling.rules.len(), 2);
        assert!(rule_rank(&sibling, 0) < rule_rank(&sibling, 1));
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
    fn class_shared_by_many_rules_does_not_collect_them() {
        let css: String = (0..50)
            .map(|i| format!(".dir.c{i} {{ top: {i}px }} .c{i}.dir::before {{ top: 0 }}"))
            .collect();
        let css = format!(".dir {{ left: 0 }} {css} #x.dir.c1 {{ left: 0 }}");
        let index = build_rule_index(
            "",
            &[&css],
            &DefaultMediaEnv::default(),
            &StyleLimits::default(),
        );
        assert_eq!(index.rules_for_class("dir").len(), 1);
        for i in 0..50 {
            assert_eq!(index.rules_for_class(&format!("c{i}")).len(), 1, "c{i}");
        }
        let before = &index.pseudo_buckets[0];
        assert!(before.rules_for_class(&index.atoms, "dir").len() <= 1);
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
        let index = index_for("[data-a=\"1\"]{color:red} [data-b*=\"foo\" i]{color:blue}");
        assert!(index.attr_key_hashed);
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
            false,
            None,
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
                assert_eq!(index.rule_meta[rule as usize].layer, NO_LAYER);
            }
        }
        let ordered =
            index_for("@layer a, b; @layer a { .a { color: red } } @layer b { .b { color: red } }");
        let a = ordered.rules_for_class("a")[0] as usize;
        let b = ordered.rules_for_class("b")[0] as usize;
        assert!(rule_rank(&ordered, a) < rule_rank(&ordered, b));
    }

    #[test]
    fn container_query_is_interned_once_per_block() {
        let prelude = vec!["(width:1px)"; 200].join(" and ");
        let rules = "a{color:red}".repeat(200);
        let css = format!("@container {prelude} {{ {rules} }}");
        let index = index_for(&css);
        assert_eq!(index.container_queries.len(), 1);
        assert_eq!(index.rules.len(), 200);
        assert!(index
            .rule_meta
            .iter()
            .all(|meta| meta.container_query_id() == Some(0)));
        let css = "@container (width > 1px) { .a { color: red } } \
                   @container (width > 2px) { .b { color: blue } }";
        let index = index_for(css);
        assert_eq!(index.container_queries.len(), 2);
        let a = index.rules_for_class("a")[0] as usize;
        let b = index.rules_for_class("b")[0] as usize;
        assert_eq!(index.rule_meta[a].container_query_id(), Some(0));
        assert_eq!(index.rule_meta[b].container_query_id(), Some(1));
        let lookup = |_: &str| None;
        for (width, expected) in [(1.5, [true, false]), (3.0, [true, true])] {
            let containers = [crate::cssom::container::ContainerMetrics {
                width: Some(width),
                ..Default::default()
            }];
            let matched = [0, 1].map(|i| {
                crate::cssom::container::eval_compiled_container_query(
                    &index.container_queries[i],
                    &containers,
                    &lookup,
                )
            });
            assert_eq!(matched, expected);
        }
    }

    #[test]
    fn many_rules_and_sheets_are_kept() {
        let parents = vec!["a"; 50].join(",");
        let children = "a{color:red}".repeat(30);
        let css = format!("{parents}{{{children}}}");
        let index = index_for(&css);
        assert_eq!(
            index.rules.len(),
            30,
            "a parent list is one shared selector"
        );
        let sheets = [".a{color:red}", ".b{width:1px}", ".c{height:2px}"];
        let index = build_rule_index(
            "",
            &sheets,
            &DefaultMediaEnv::default(),
            &StyleLimits::default(),
        );
        assert_eq!(index.rules.len(), 3);
        assert_eq!(index.rules_for_class("a").len(), 1);
        assert_eq!(index.rules_for_class("b").len(), 1);
        assert_eq!(index.rules_for_class("c").len(), 1);
        let (decls, _) = pending("margin", "1px");
        assert_eq!(decls.len(), 4);
    }

    #[test]
    fn nested_style_depth_is_shared_across_at_rules() {
        let limits = StyleLimits {
            max_nesting_depth: 4,
            ..StyleLimits::default()
        };
        let css = "@layer { @layer { a { & { & { color: red; } } } } }";
        let index = build_rule_index("", &[css], &DefaultMediaEnv::default(), &limits);
        assert!(
            index.rules.is_empty(),
            "indexed {} rule(s) past max_nesting_depth",
            index.rules.len()
        );
        let css = "@layer { a { & { color: red } } }";
        let index = build_rule_index("", &[css], &DefaultMediaEnv::default(), &limits);
        assert_eq!(index.rules.len(), 1);
        assert_eq!(index.rules_for_tag("a").len(), 1);
    }

    #[test]
    fn fast_scanner_reduces_condition_limits_by_at_rule_depth() {
        let limits = StyleLimits {
            max_nesting_depth: 8,
            ..StyleLimits::default()
        };
        let leaf = "@supports (width: calc(calc(1px))) { .a { color: red } }";
        let top = build_rule_index("", &[leaf], &DefaultMediaEnv::default(), &limits);
        assert_eq!(top.rules_for_class("a").len(), 1);
        let nested = format!("{}{leaf}{}", "@layer{".repeat(7), "}".repeat(7));
        let deep = build_rule_index("", &[&nested], &DefaultMediaEnv::default(), &limits);
        assert!(deep.rules_for_class("a").is_empty());
    }

    #[test]
    fn composed_parser_depth_respects_single_limit() {
        let limits = StyleLimits::default();
        let mut css = "@media all { ".repeat(250);
        css.push_str(&"a { ".repeat(250));
        css.push_str(&format!(
            "@supports {}background-image: ",
            "not (".repeat(120)
        ));
        css.push_str(&"light-dark(".repeat(80));
        css.push_str("linear-gradient(");
        css.push_str(&"color-mix(in oklab, ".repeat(30));
        css.push_str(&format!("red {}50%", "calc(".repeat(120)));
        css.push_str(&")".repeat(120));
        css.push_str(&format!("{}, blue)", ", blue)".repeat(30)));
        css.push_str(&", none)".repeat(80));
        css.push_str(&format!("{} {{ color: red; }}", ")".repeat(120)));
        css.push_str(&" }".repeat(500));
        let index = build_rule_index("", &[&css], &DefaultMediaEnv::default(), &limits);
        assert!(
            index.rules.is_empty(),
            "combined nesting > 600 must be rejected; rules={}",
            index.rules.len()
        );
    }

    #[test]
    fn nested_container_preludes_are_all_kept() {
        let prelude = "(min-width:1px)".repeat(256);
        let mut css = String::new();
        for _ in 0..128 {
            css.push_str("@container ");
            css.push_str(&prelude);
            css.push_str(" { ");
        }
        css.push_str("b{color:red}");
        for _ in 0..128 {
            css.push('}');
        }
        let index = index_for(&css);
        assert_eq!(index.container_queries.len(), 128);
        let shallow = format!("@container {prelude} {{ b{{color:red}} }}");
        assert_eq!(index_for(&shallow).container_queries.len(), 1);
    }

    #[test]
    fn large_selector_lists_and_scopes_are_kept() {
        let selector = format!(":is({})", vec!["a"; 4095].join(","));
        let one = format!("{selector}{{color:red}}");
        assert_eq!(index_for(&one).rules.len(), 1);
        let compounds = format!(".a{}", ".b".repeat(4_097));
        assert_eq!(
            index_for(&format!("{compounds}{{color:red}}")).rules.len(),
            1
        );
        let list = vec!["a"; 4_095].join(",");
        let css = format!("@scope (:is({list})) {{ p {{ color: red }} }}");
        let index = index_for(&css);
        assert_eq!(index.scopes.len(), 1);
        assert_eq!(index.rules.len(), 1);
    }

    #[test]
    fn sheet_with_scope_and_nesting_keeps_its_rules() {
        let css = "@scope (div) to (section) { p { color: red } } \
                   div { b { color: blue } } a { border: 0 }";
        let index = index_for(css);
        assert_eq!(index.scopes.len(), 1);
        assert!(index.scopes[0].limit.is_some());
        assert_eq!(index.rules.len(), 3);
    }

    #[test]
    fn quirks_scope_simple_match_keeps_its_result_over_a_long_list() {
        use crate::dom::TestDom;
        let list: Vec<String> = (0..200).map(|i| format!(".c{i}")).collect();
        let index = index_for(&format!(
            "@scope ({}) {{ x {{ color: red }} }}",
            list.join(",")
        ));
        let scope = index.scopes.first().expect("scope");
        let mut dom = TestDom::new();
        let el = dom.create_element("div");
        dom.set_attr(el, "class", "c0");
        dom.append_child(dom.root(), el);
        let mut cache = MatchCache::default();
        assert!(index.matches_scope_matcher(&dom, el, &scope.root_matcher, true, &mut cache));
        dom.set_attr(el, "class", "other");
        assert!(!index.matches_scope_matcher(&dom, el, &scope.root_matcher, true, &mut cache));
    }

    #[test]
    fn plain_scope_simple_lookups_keep_their_results() {
        use crate::dom::TestDom;
        let list: Vec<String> = (0..200).map(|i| format!(".c{i}")).collect();
        let index = index_for(&format!(
            "@scope ({}) {{ x {{ color: red }} }}",
            list.join(",")
        ));
        let scope = index.scopes.first().expect("scope");
        let mut dom = TestDom::new();
        let el = dom.create_element("div");
        dom.set_attr(el, "class", "c0");
        dom.append_child(dom.root(), el);
        let mut cache = MatchCache::default();
        assert!(index.matches_scope_matcher(&dom, el, &scope.root_matcher, false, &mut cache));
        let other = dom.create_element("div");
        dom.set_attr(other, "class", "other");
        dom.append_child(dom.root(), other);
        assert!(!index.matches_scope_matcher(&dom, other, &scope.root_matcher, false, &mut cache));
    }

    #[test]
    fn many_flat_selectors_are_kept() {
        let mut css = String::with_capacity(1 << 20);
        for i in 0..20_000 {
            css.push_str(&format!(".c{i} {{ color: red }}"));
        }
        let index = index_for(&css);
        assert_eq!(index.rules.len(), 20_000);
        let selector = vec!["a"; 20].join(" ");
        let css = format!("{selector} {{ color: red }}").repeat(5_000);
        assert_eq!(index_for(&css).rules.len(), 5_000);
    }

    #[test]
    fn declaration_scanners_drop_a_leading_cdc_marker() {
        let limits = StyleLimits::default();
        let text = "color:red;-->width:1px";
        let slow = crate::syntax::parse_declaration_list(text, &limits);
        assert_eq!(slow.len(), 1);
        assert_eq!(slow[0].name_span.slice(text), "color");
        let (fast, _arena) = declarations_fast(text);
        assert_eq!(fast.len(), 1);
        assert_eq!(fast[0].property, PropertyId::Color);
        assert!(!decl_block_may_have_content(" -->content: \"x\" "));
        let (mixed, _arena) = declarations_fast("color:red; width:1px");
        assert_eq!(mixed.len(), 2);
    }

    #[test]
    fn layer_blocks_reject_lists_and_accept_dotted_names() {
        let dropped = index_for(
            "@layer a, b { p { color: red } } @layer a..b { p { color: red } } \
             @layer 1a { p { color: red } } @layer a b { p { color: red } } \
             @layer a. { p { color: red } }",
        );
        assert!(dropped.rules.is_empty());
        let dotted = index_for(
            "@layer a.b { p { color: red } } @layer a { @layer c { p { color: blue } } }",
        );
        let nested =
            index_for("@layer a { @layer b { p { color: red } } @layer c { p { color: blue } } }");
        assert_eq!(dotted.rule_meta.len(), 2);
        let rank = rule_rank;
        for slot in 0..dotted.rule_meta.len() {
            assert_eq!(rank(&dotted, slot), rank(&nested, slot));
        }
        assert!(rank(&dotted, 0) < rank(&dotted, 1));
        let parent_first = index_for(
            "@layer a.b { p { color: red } } @layer c { p { color: red } } \
             @layer a { p { color: red } }",
        );
        assert!(rank(&parent_first, 2) < rank(&parent_first, 1));
        let statement =
            index_for("@layer a, b; @layer b { p { color: red } } @layer a { p { color: red } }");
        assert!(rank(&statement, 1) < rank(&statement, 0));
    }

    #[test]
    fn shared_raw_blocks_are_inherit_scanned_once() {
        let build_work = |n: usize| {
            let selectors = vec!["a"; n].join(",");
            let decls = "color:red;".repeat(n);
            let css = format!("{selectors} {{ /* inherit */ {decls} }}");
            INHERIT_SCAN_DECLS.with(|count| count.set(0));
            let index = build_rule_index(
                "",
                &[css.as_str()],
                &DefaultMediaEnv::default(),
                &StyleLimits::default(),
            );
            assert!(!index.has_non_inherited_inherit_keyword);
            INHERIT_SCAN_DECLS.with(|count| count.get())
        };
        let (w1, w2) = (build_work(256), build_work(512));
        assert!(
            w2 <= w1 * 2 + 512,
            "inherit scan: n=256 -> {w1}, n=512 -> {w2}"
        );
    }

    #[test]
    fn scope_prelude_respects_dead_selectors_and_consumed_depth() {
        let limits = StyleLimits {
            max_nesting_depth: 8,
            max_selector_depth: 8,
            ..StyleLimits::default()
        };
        let mut dom = crate::dom::TestDom::new();
        let root = dom.root();
        let element = dom.create_element("div");
        dom.append_child(root, element);
        let presence = crate::selectors::scan_doc_presence(&dom);
        let dead = vec![".miss:is(b)"; 20].join(",");
        let css = format!("@scope (div,{dead}) {{ p {{ color: red; }} }}");
        let index = build_rule_index_with_presence(
            "",
            &[css.as_str()],
            &DefaultMediaEnv::default(),
            &limits,
            Some(&presence),
            false,
            None,
        );
        assert_eq!(index.scopes.len(), 1);
        let deep = format!("{}.a{}", ":is(".repeat(4), ")".repeat(4));
        let nested = format!(
            "{}@scope ({deep}) {{ p {{ color: red; }} }}{}",
            "@layer{".repeat(7),
            "}".repeat(7)
        );
        let index = build_rule_index("", &[nested.as_str()], &DefaultMediaEnv::default(), &limits);
        assert!(
            index.scopes.is_empty(),
            "@scope ignored consumed nesting depth"
        );
    }

    #[test]
    fn dotted_layer_name_respects_max_nesting_depth() {
        let limits = StyleLimits {
            max_nesting_depth: 8,
            ..StyleLimits::default()
        };
        let path = vec!["a"; 64].join(".");
        let css = format!("@layer {path} {{ .x {{ color: red }} }}");
        let index = build_rule_index("", &[css.as_str()], &DefaultMediaEnv::default(), &limits);
        assert!(
            index.rules_for_class("x").is_empty(),
            "64-segment dotted @layer bypassed max_nesting_depth=8"
        );
        let shallow = "@layer a { @layer b.c.d { .x { color: red } } }";
        let index = build_rule_index("", &[shallow], &DefaultMediaEnv::default(), &limits);
        assert_eq!(index.rules_for_class("x").len(), 1);
    }

    #[test]
    fn nested_at_rules_reduce_leaf_selector_depth() {
        let limits = StyleLimits {
            max_nesting_depth: 8,
            max_selector_depth: 8,
            ..StyleLimits::default()
        };
        let selector = format!("{}.a{}", ":is(".repeat(4), ")".repeat(4));
        let css = format!(
            "{}{selector}{{color:red}}{}",
            "@layer{".repeat(7),
            "}".repeat(7)
        );
        let index = build_rule_index("", &[css.as_str()], &DefaultMediaEnv::default(), &limits);
        assert!(
            index.rules_for_class("a").is_empty(),
            "leaf selector ignored consumed @layer depth"
        );
        let shallow = format!("{selector}{{color:red}}");
        let index = build_rule_index(
            "",
            &[shallow.as_str()],
            &DefaultMediaEnv::default(),
            &limits,
        );
        assert_eq!(index.rules_for_class("a").len(), 1);
    }

    #[test]
    fn layer_statements_are_atomic_and_match_escaped_names() {
        let dropped = index_for(
            "@layer a, bad name, b; @layer b { p { color: red } } @layer a { p { color: red } }",
        );
        assert!(
            rule_rank(&dropped, 0) < rule_rank(&dropped, 1),
            "invalid @layer statement declared layers"
        );
        let escaped = index_for(
            "@layer \\61, b; @layer b { p { color: red } } @layer a { p { color: red } }",
        );
        assert!(
            rule_rank(&escaped, 0) > rule_rank(&escaped, 1),
            "escaped layer name did not match the plain name"
        );
        let commented = index_for("@layer /*c*/ a { p { color: red } }");
        assert_eq!(commented.rules.len(), 1);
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
