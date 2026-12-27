// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Cascade resolution, origin/layer/scope ordering, and style sharing.

#![forbid(unsafe_code)]

pub mod apply;
pub mod rule_index;

use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use crate::atom::{AtomId, AtomTable};
use crate::cascade::apply::{
    apply_declarations_with_scratch, is_flex_grid, src_handle, ColdApplyState, CustomAtoms,
    ResolveEnv, WinnerEntry, WinnerSources, SRC_EAGER, SRC_HINT, SRC_INLINE, SRC_LAZY,
};
pub use crate::cascade::rule_index::{build_rule_index, build_rule_index_with_presence};
use crate::cascade::rule_index::{
    decl_is_parent_dependent, expand_raw_decl_into, with_ascii_lower, AttrTests, CascadeKey,
    CompiledValue, CustomNameSink, CustomNames, IndexedDecl, IndexedRule, Origin, RuleBuckets,
    RuleFilter, RuleIndex, RuleMeta, ScopeDef, TextSpan,
};
use crate::computed::{ComputedBox, DisplayMode, ExtId, FontFamilyId, StyleId, StylePool};
use crate::cssom::container::{
    eval_compiled_container_condition, CompiledContainerQuery, ContainerMetrics,
    ContainerRequirement,
};
use crate::dom::{DomView, ElementState, FontMetrics, MediaEnv, NodeId};
use crate::hints::{collect_presentational_hints_into, is_presentational_hint_attr};
use crate::limits::{SandConfig, StyleLimits};
use crate::properties::{
    property_meta, ExpandedDecl, PropertyId, CONTAINER_TYPE_NORMAL, CONTAINER_TYPE_SIZE,
};
use crate::selectors::matcher::matches_selector_presence_checked;
use crate::selectors::{matches_selector_list, MatchCache};
use crate::selectors::{
    scan_doc_presence, AncestorFilter, CompiledSelector, DocPresence, InvalidationScope,
    MatchContext, PseudoClass, PseudoElement, SelectorList, SelectorOp, Specificity,
};
use crate::syntax::parse_declaration_list;

/// Persistent lazy-declaration caches plus reusable scratch for one document's restyles.
#[derive(Default)]
struct RestyleCache {
    index_id: u64,
    /// Whether rule declarations in the index call sibling-index() or sibling-count().
    index_sibling_values: bool,
    lazy_decls: Vec<IndexedDecl>,
    lazy_ranges: Vec<(u32, u32)>,
    lazy_custom_names: Vec<TextSpan>,
    decl_arena: String,
    inline_cache: FxHashMap<String, Vec<IndexedDecl>>,
    tag_bucket_cache: Vec<(u32, u32)>,
    class_bucket_cache: Vec<(u32, u32)>,
    class_buf_a: String,
    class_buf_b: String,
    candidates: Candidates,
    pseudo_candidates: Candidates,
    seen_epoch: Vec<u32>,
    expanded: Vec<IndexedDecl>,
    winners: Vec<WinnerEntry>,
    matched: SmallVec<[(u32, u16); 16]>,
    custom_atoms: CustomAtoms,
    scratch_shorthand: Vec<ExpandedDecl>,
    tag_buf: String,
    hints: Vec<(PropertyId, String)>,
    equiv_cache: Box<[Option<EquivEntry>]>,
    cold_apply: Option<Box<ColdApplyState>>,
    share_cache: Box<[Option<ShareEntry>]>,
    post_cache: Box<[Option<PostMatchEntry>]>,
    post_arena: Vec<(u32, u16)>,
    pseudo_cache: Box<[Option<PseudoMatchEntry>]>,
    pseudo_arena: Vec<(u32, u16)>,
    scope_stacks: Vec<SmallVec<[u32; 4]>>,
    scope_undo: Vec<usize>,
    container_stack: Vec<ContainerEntry>,
    node_path: Vec<NodeId>,
}

#[derive(Default)]
struct RestyleSlot(Option<Box<RestyleCache>>);

impl Clone for RestyleSlot {
    fn clone(&self) -> Self {
        Self(None)
    }
}

impl std::fmt::Debug for RestyleSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RestyleSlot")
    }
}

fn reset_cache_slots<T: Copy>(slots: &mut Box<[Option<T>]>, len: usize) {
    if slots.len() != len {
        *slots = vec![None; len].into_boxed_slice();
    } else {
        slots.fill(None);
    }
}

impl RestyleCache {
    /// Resets per-pass scratch and drops persistent caches compiled for another index.
    fn prepare(&mut self, index: &RuleIndex, caps: &CacheCaps) {
        if self.index_id != index.id || index.id == 0 {
            self.lazy_decls.clear();
            self.lazy_ranges.clear();
            self.lazy_custom_names.clear();
            self.decl_arena.clear();
            self.inline_cache.clear();
            self.tag_bucket_cache.clear();
            self.class_bucket_cache.clear();
            self.index_sibling_values = index_uses_sibling_values(index);
        }
        self.index_id = index.id;
        self.class_buf_a.clear();
        self.class_buf_b.clear();
        self.candidates.clear();
        self.pseudo_candidates.clear();
        self.seen_epoch.clear();
        self.expanded.clear();
        self.winners.clear();
        self.winners.reserve(WINNERS_INITIAL_CAP);
        self.matched.clear();
        self.custom_atoms = CustomAtoms::default();
        self.scratch_shorthand.clear();
        self.tag_buf.clear();
        self.hints.clear();
        reset_cache_slots(&mut self.equiv_cache, caps.equiv);
        if let Some(cold_apply) = self.cold_apply.as_mut() {
            cold_apply.clear();
        }
        reset_cache_slots(&mut self.share_cache, caps.share);
        reset_cache_slots(&mut self.post_cache, caps.post);
        self.post_arena.clear();
        reset_cache_slots(&mut self.pseudo_cache, caps.pseudo);
        self.pseudo_arena.clear();
        self.scope_stacks
            .resize(index.scopes.len(), SmallVec::new());
        for stack in &mut self.scope_stacks {
            stack.clear();
        }
        self.scope_undo.clear();
        self.container_stack.clear();
        self.node_path.clear();
    }
}

/// Resolved per-document styles indexed by flat node index.
#[derive(Clone, Debug, Default)]
pub struct DocumentStyles {
    pub pool: StylePool,
    pub node_styles: Vec<StyleId>,
    pub pseudo_styles: FxHashMap<(u32, PseudoElement), StyleId>,
    parent_dependent_non_inherited: bool,
    restyle_cache: RestyleSlot,
}

impl DocumentStyles {
    pub fn style_for(&self, node_idx: usize) -> StyleId {
        self.node_styles
            .get(node_idx)
            .copied()
            .unwrap_or(StyleId::INITIAL)
    }

    pub fn pseudo_style_for(&self, node_idx: usize, pseudo: PseudoElement) -> Option<StyleId> {
        self.pseudo_styles.get(&(node_idx as u32, pseudo)).copied()
    }

    /// Drop interning lookup tables once the document enters read-only layout/paint.
    pub fn release_intern_tables(&mut self) {
        self.pool.release_lookup_tables();
        self.restyle_cache.0 = None;
    }

    pub fn restyle_for_class_change<D: DomView>(
        &mut self,
        dom: &D,
        index: &RuleIndex,
        changed: NodeId,
        class_name: &str,
        env: ResolveEnv,
        limits: &StyleLimits,
    ) -> usize {
        let scope = index.feature_set().scope_for_class(class_name);
        self.restyle_by_scope(dom, index, changed, env, limits, scope)
    }

    pub fn restyle_for_id_change<D: DomView>(
        &mut self,
        dom: &D,
        index: &RuleIndex,
        changed: NodeId,
        id_name: &str,
        env: ResolveEnv,
        limits: &StyleLimits,
    ) -> usize {
        let scope = index.feature_set().scope_for_id(id_name);
        self.restyle_by_scope(dom, index, changed, env, limits, scope)
    }

    pub fn restyle_for_attr_change<D: DomView>(
        &mut self,
        dom: &D,
        index: &RuleIndex,
        changed: NodeId,
        attr_name: &str,
        env: ResolveEnv,
        limits: &StyleLimits,
    ) -> usize {
        let scope = index.feature_set().scope_for_attr(attr_name);
        self.restyle_by_scope(dom, index, changed, env, limits, scope)
    }

    fn restyle_by_scope<D: DomView>(
        &mut self,
        dom: &D,
        index: &RuleIndex,
        changed: NodeId,
        env: ResolveEnv,
        limits: &StyleLimits,
        scope: InvalidationScope,
    ) -> usize {
        self.pool.reset_pass_counters();
        if !scope.self_dirty && !scope.descendants && !scope.siblings && !scope.document {
            return 0;
        }
        if scope.document {
            let presence = scan_doc_presence(dom);
            let mut resolver = Resolver::new_with_presence(
                dom,
                index,
                limits,
                env,
                dom.is_quirks_mode(),
                presence,
            );
            return resolver.restyle_from(dom.root(), self);
        }
        let cache = {
            let slot = &mut self.restyle_cache.0;
            let boxed = slot.get_or_insert_with(|| Box::new(RestyleCache::default()));
            let index_id = boxed.index_id;
            let mut cache = std::mem::take(&mut **boxed);
            cache.index_id = index_id;
            cache
        };
        let mut resolver = Resolver::new_incremental_cached(
            dom,
            index,
            limits,
            env,
            dom.is_quirks_mode(),
            Some(cache),
        );
        let known = sibling_index_and_count(dom, changed);
        let mut count = resolver.restyle_from_with(changed, self, Some(known), !scope.descendants);
        if scope.siblings {
            let (mut index, total) = known;
            let mut next = dom.next_sibling(changed);
            while let Some(sibling) = next {
                next = dom.next_sibling(sibling);
                if dom.is_element(sibling) {
                    index = index.saturating_add(1);
                    let siblings = Some((index, total));
                    count += resolver.restyle_from_with(sibling, self, siblings, false);
                }
            }
        }
        let slot = &mut self.restyle_cache.0;
        let boxed = slot.get_or_insert_with(|| Box::new(RestyleCache::default()));
        **boxed = resolver.into_restyle_cache();
        count
    }
}

/// Builds the document index on the heap; its ~3 KB temp stays out of entry frames.
#[inline(never)]
fn boxed_rule_index<M: MediaEnv>(
    ua_css: &str,
    author_sheets: &[&str],
    media: &M,
    limits: &StyleLimits,
    presence: Option<&DocPresence>,
) -> Box<RuleIndex> {
    Box::new(build_rule_index_with_presence(
        ua_css,
        author_sheets,
        media,
        limits,
        presence,
    ))
}

pub fn resolve_document<D: DomView, M: MediaEnv, F: FontMetrics>(
    dom: &D,
    media: &M,
    fonts: &F,
    config: &SandConfig,
    author_sheets: &[&str],
) -> DocumentStyles {
    let presence = scan_doc_presence(dom);
    let index = boxed_rule_index(
        &config.ua_stylesheet,
        author_sheets,
        media,
        &config.limits,
        Some(&presence),
    );
    let mut resolver = Resolver::new_with_presence(
        dom,
        &index,
        &config.limits,
        resolve_env(media, fonts),
        config.quirks_mode,
        presence,
    );
    resolver.resolve_whole_document(dom.node_count(), dom.root())
}

/// Resolve styles for all elements in `dom` using a pre-built `RuleIndex`.
pub fn resolve_document_with_index<D: DomView, M: MediaEnv, F: FontMetrics>(
    dom: &D,
    index: &RuleIndex,
    media: &M,
    fonts: &F,
    config: &SandConfig,
) -> DocumentStyles {
    let mut resolver = Resolver::new_with_presence(
        dom,
        index,
        &config.limits,
        resolve_env(media, fonts),
        config.quirks_mode,
        scan_doc_presence(dom),
    );
    resolver.resolve_whole_document(dom.node_count(), dom.root())
}

pub fn restyle_subtree<D: DomView, M: MediaEnv, F: FontMetrics>(
    dom: &D,
    root: NodeId,
    styles: &mut DocumentStyles,
    media: &M,
    fonts: &F,
    config: &SandConfig,
    author_sheets: &[&str],
) {
    styles.pool.reset_pass_counters();
    let index = boxed_rule_index(
        &config.ua_stylesheet,
        author_sheets,
        media,
        &config.limits,
        None,
    );
    let mut resolver = Resolver::new_with_presence(
        dom,
        &index,
        &config.limits,
        resolve_env(media, fonts),
        config.quirks_mode,
        scan_doc_presence(dom),
    );
    resolver.restyle_from(root, styles);
}

pub(crate) fn line_height_or_fallback(boxed: &ComputedBox) -> f32 {
    boxed.line_height_px().unwrap_or(boxed.font_size * 1.2)
}

/// True when every inherited CSS property is identical between two styles.
pub fn inherited_eq(pool: &StylePool, a: StyleId, b: StyleId) -> bool {
    if a == b {
        return true;
    }
    let left = pool.get(a);
    let right = pool.get(b);
    let flags = crate::computed::types::INHERITED_FLAGS;
    left.display == right.display
        && left.writing_mode == right.writing_mode
        && left.text_orientation == right.text_orientation
        && left.direction == right.direction
        && (left.flags & flags) == (right.flags & flags)
        && left.font_size.to_bits() == right.font_size.to_bits()
        && left.line_height == right.line_height
        && left.font_family == right.font_family
        && left.generic_family == right.generic_family
        && left.font_weight.to_bits() == right.font_weight.to_bits()
        && left.font_style == right.font_style
        && left.text_align == right.text_align
        && left.white_space == right.white_space
        && left.text_wrap == right.text_wrap
        && left.word_break == right.word_break
        && left.overflow_wrap == right.overflow_wrap
        && left.line_break == right.line_break
        && left.custom_props == right.custom_props
        && pool.rare_layout(left.rare_layout).inherited_projection()
            == pool.rare_layout(right.rare_layout).inherited_projection()
        && pool.paint(left.paint).inherited_projection()
            == pool.paint(right.paint).inherited_projection()
        && inherited_ext_eq(pool, left.ext, right.ext)
}

fn inherited_ext_eq(pool: &StylePool, a: ExtId, b: ExtId) -> bool {
    let inherited = |id| {
        pool.ext_style(id)
            .0
            .iter()
            .filter(|entry| property_meta(entry.0).inherited)
    };
    a == b || inherited(a).eq(inherited(b))
}

fn resolve_env<M: MediaEnv, F: FontMetrics>(media: &M, fonts: &F) -> ResolveEnv {
    ResolveEnv {
        viewport_width: media.viewport_width(),
        viewport_height: media.viewport_height(),
        container_width: media.viewport_width(),
        container_height: media.viewport_height(),
        sibling_index: 1,
        sibling_count: 1,
        dark_mode: media.prefers_dark_color_scheme(),
        root_font_size: fonts.root_font_size(),
        ch_ratio: fonts.ch_ratio(),
        ex_ratio: fonts.ex_ratio(),
        ic_ratio: fonts.ic_ratio(),
        cap_ratio: fonts.cap_ratio(),
    }
}

#[derive(Clone, Copy)]
struct ContainerEntry {
    node: NodeId,
    kind: u8,
    names: FontFamilyId,
}

#[derive(Clone, Copy)]
struct ShareKey {
    parent_equiv: u32,
    parent_style: StyleId,
    parent_flex_grid: bool,
    state: ElementState,
    fingerprint: u64,
    inline_hash: u64,
    lang_hash: u64,
    attr_hash: u64,
    pos_bits: u8,
    container_chain: u64,
}

#[derive(Clone, Copy)]
struct MissFlags(u8);

impl MissFlags {
    const IS_DOCUMENT_ROOT: u8 = 1 << 0;
    const EQUIV_SHAREABLE: u8 = 1 << 1;
    const SHAREABLE: u8 = 1 << 2;
    const HAS_HINTS: u8 = 1 << 3;
    const HAS_CHILDREN: u8 = 1 << 4;
    const SIBLING_VALUES: u8 = 1 << 5;

    fn new(
        is_document_root: bool,
        equiv_shareable: bool,
        shareable: bool,
        has_hints: bool,
        has_children: bool,
        sibling_values: bool,
    ) -> Self {
        let bits = u8::from(is_document_root)
            | (u8::from(equiv_shareable) << 1)
            | (u8::from(shareable) << 2)
            | (u8::from(has_hints) << 3)
            | (u8::from(has_children) << 4)
            | (u8::from(sibling_values) << 5);
        Self(bits)
    }

    fn has(self, bit: u8) -> bool {
        self.0 & bit != 0
    }
}

#[derive(Clone, Copy)]
struct NodeAttrScan {
    inline_hash: u64,
    attr_key: Option<u64>,
    has_hints: bool,
    has_cellpadding: bool,
    /// The inline style calls sibling-index() or sibling-count().
    has_sibling: bool,
}

#[derive(Clone, Copy)]
struct NodeClassScan {
    fingerprint: u64,
    structural: bool,
    bloom: AncestorFilter,
    triggers_anc_structural: bool,
    triggers_parent_structural: bool,
    referenced_id: bool,
}

#[derive(Clone, Copy)]
struct ShareEntry {
    parent_equiv: u32,
    parent_style: StyleId,
    parent_flex_grid: bool,
    state: ElementState,
    fingerprint: u64,
    inline_hash: u64,
    lang_hash: u64,
    attr_hash: u64,
    pos_bits: u8,
    container_chain: u64,
    node: NodeId,
    style: StyleId,
    equiv_id: u32,
    before: Option<StyleId>,
    after: Option<StyleId>,
    marker: Option<StyleId>,
}

/// Key fields of a post-match cache entry, before its match arena span is known.
#[derive(Clone, Copy)]
struct PostMatchKey {
    hash: u32,
    parent_style: StyleId,
    parent_flex_grid: bool,
    inline_hash: u64,
    container_chain: u64,
    node: NodeId,
    style: StyleId,
}

#[derive(Clone, Copy)]
struct PostMatchEntry {
    hash: u32,
    parent_style: StyleId,
    parent_flex_grid: bool,
    inline_hash: u64,
    container_chain: u64,
    node: NodeId,
    match_start: u32,
    match_len: u16,
    style: StyleId,
}

#[derive(Clone, Copy)]
struct PseudoMatchEntry {
    hash: u64,
    parent_style: StyleId,
    parent_flex_grid: bool,
    container_chain: u64,
    pseudo: u8,
    match_start: u32,
    match_len: u16,
    style: StyleId,
}

#[derive(Clone, Copy)]
struct EquivEntry {
    hash: u32,
    parent_equiv: u32,
    style: StyleId,
    parent_flex_grid: bool,
    state: ElementState,
    lang_hash: u64,
    attr_hash: u64,
    pos_bits: u8,
    container_chain: u64,
    node: NodeId,
    equiv_id: u32,
}

struct Frame {
    parent_style: StyleId,
    parent_equiv: u32,
    parent_flex_grid: bool,
    filter: AncestorFilter,
    sibling_bloom: AncestorFilter,
    next: Option<NodeId>,
    depth: u32,
    scope_undo_len: usize,
    container_undo_len: usize,
    anc_structural: bool,
    parent_structural: bool,
    table_has_cellpadding: bool,
    /// One-based index of `next` among its element siblings; zero means unknown.
    elem_index: u32,
    /// Element child count of the frame's parent; zero means unknown.
    elem_count: u32,
}

impl Frame {
    /// Frame for a node with document-root defaults: initial parent style, depth one.
    fn new(node: NodeId) -> Self {
        Self {
            parent_style: StyleId::INITIAL,
            parent_equiv: 1,
            parent_flex_grid: false,
            filter: AncestorFilter::new(),
            sibling_bloom: AncestorFilter::new(),
            next: Some(node),
            depth: 1,
            scope_undo_len: 0,
            container_undo_len: 0,
            anc_structural: false,
            parent_structural: false,
            table_has_cellpadding: false,
            elem_index: 0,
            elem_count: 0,
        }
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn push_frame(
    stack: &mut Vec<Frame>,
    parent_style: StyleId,
    parent_equiv: u32,
    parent_flex_grid: bool,
    filter: AncestorFilter,
    node: NodeId,
    depth: u32,
    scope_undo_len: usize,
    container_undo_len: usize,
    anc_structural: bool,
    table_has_cellpadding: bool,
    parent_structural: bool,
    elem_count: u32,
) {
    let mut frame = Frame::new(node);
    frame.parent_style = parent_style;
    frame.parent_equiv = parent_equiv;
    frame.parent_flex_grid = parent_flex_grid;
    frame.filter = filter;
    frame.depth = depth;
    frame.scope_undo_len = scope_undo_len;
    frame.container_undo_len = container_undo_len;
    frame.anc_structural = anc_structural;
    frame.table_has_cellpadding = table_has_cellpadding;
    frame.parent_structural = parent_structural;
    frame.elem_count = elem_count;
    stack.push(frame);
}

/// Ancestor context of a restyle root: parent style, filter and structural flags.
struct RestyleRoot {
    parent_style: StyleId,
    parent_flex_grid: bool,
    filter: AncestorFilter,
    depth: u32,
    anc_structural: bool,
    parent_structural: bool,
    table_has_cellpadding: bool,
}

/// A contents box passes its parent's flex/grid flag down instead of starting a new one.
#[inline]
fn flex_grid_for_child(pool: &StylePool, style: StyleId, parent_flex_grid: bool) -> bool {
    let display = pool.get(style).display;
    if display == DisplayMode::Contents {
        return parent_flex_grid;
    }
    is_flex_grid(display)
}

fn container_info(pool: &StylePool, style: StyleId) -> Option<(u8, FontFamilyId)> {
    let rare = pool.rare_layout(pool.get(style).rare_layout);
    let kind = rare.container_type;
    let names = rare.container_name;
    let is_normal = kind == CONTAINER_TYPE_NORMAL;
    (!is_normal || !pool.font_families(names).is_empty()).then_some((kind, names))
}

fn names_contain(pool: &StylePool, names: FontFamilyId, query: &str) -> bool {
    pool.font_families(names).iter().any(|name| name == query)
}

/// Ancestor container a query resolves against: outer `None` fails the query, `Some(None)`
/// is a style query that only needed a matching container name.
#[inline(never)]
fn select_container(
    stack: &[ContainerEntry],
    pool: &StylePool,
    requirement: ContainerRequirement,
    query_name: Option<&str>,
) -> Option<Option<ContainerEntry>> {
    match requirement {
        ContainerRequirement::StyleOnly => {
            let named = query_name.is_none_or(|name| {
                stack
                    .iter()
                    .rev()
                    .any(|entry| names_contain(pool, entry.names, name))
            });
            named.then_some(None)
        }
        ContainerRequirement::InlineSize | ContainerRequirement::Size => stack
            .iter()
            .rev()
            .find(|entry| {
                let kind_ok = match requirement {
                    ContainerRequirement::Size => entry.kind == CONTAINER_TYPE_SIZE,
                    _ => entry.kind != CONTAINER_TYPE_NORMAL,
                };
                kind_ok && query_name.is_none_or(|name| names_contain(pool, entry.names, name))
            })
            .copied()
            .map(Some),
    }
}

/// Evaluates a container query against the ancestor metrics and the parent custom properties.
#[inline(never)]
fn eval_container_condition(
    query: &CompiledContainerQuery,
    metrics: &ContainerMetrics,
    pool: &StylePool,
    parent_style: StyleId,
) -> bool {
    let custom = pool.get(parent_style).custom_props;
    let lookup = |name: &str| {
        pool.lookup_atom(name.trim())
            .and_then(|atom| pool.get_custom_prop(custom, atom))
    };
    eval_compiled_container_condition(query, metrics, &lookup)
}

struct Resolver<'a, D: DomView> {
    dom: &'a D,
    index: &'a RuleIndex,
    limits: &'a StyleLimits,
    env: ResolveEnv,
    quirks: bool,
    class_buf_a: String,
    class_buf_b: String,
    candidates: Candidates,
    pseudo_candidates: Candidates,
    seen_epoch: Vec<u32>,
    seen_gen: u32,
    attr_memo: AttrMemo<'a>,
    expanded: Vec<IndexedDecl>,
    lazy_decls: Vec<IndexedDecl>,
    lazy_ranges: Vec<(u32, u32)>,
    lazy_custom_names: Vec<TextSpan>,
    /// Shared text arena for lazy and inline declaration values and custom names.
    decl_arena: String,
    winners: Vec<WinnerEntry>,
    matched: SmallVec<[(u32, u16); 16]>,
    custom_atoms: CustomAtoms,
    scratch_shorthand: Vec<ExpandedDecl>,
    tag_buf: String,
    tag_bucket_cache: Vec<(u32, u32)>,
    class_bucket_cache: Vec<(u32, u32)>,
    hints: Vec<(PropertyId, String)>,
    equiv_cache: Box<[Option<EquivEntry>]>,
    cold_apply: Box<ColdApplyState>,
    share_cache: Box<[Option<ShareEntry>]>,
    share_mask: usize,
    post_cache: Box<[Option<PostMatchEntry>]>,
    post_mask: usize,
    post_cache_dirty: bool,
    post_arena: Vec<(u32, u16)>,
    pseudo_cache: Box<[Option<PseudoMatchEntry>]>,
    pseudo_mask: usize,
    pseudo_cache_dirty: bool,
    pseudo_arena: Vec<(u32, u16)>,
    match_cache: MatchCache,
    inline_cache: FxHashMap<String, Vec<IndexedDecl>>,
    is_restyle: bool,
    parent_dependent_non_inherited: bool,
    next_equiv: u32,
    doc_state_mask: ElementState,
    doc_bloom: Option<AncestorFilter>,
    scope_stacks: Vec<SmallVec<[u32; 4]>>,
    scope_undo: Vec<usize>,
    container_stack: Vec<ContainerEntry>,
    /// Innermost container's node id plus one, or zero. It fixes the whole chain exactly.
    container_chain_id: u64,
    node_path: Vec<NodeId>,
    current_depth: u32,
    has_scopes: bool,
    has_lazy_rules: bool,
    track_ancestor_filter: bool,
    /// Whether the index's rule declarations call sibling-index() or sibling-count().
    index_sibling_values: bool,
    /// A declaration seen in this pass calls sibling-index() or sibling-count().
    saw_sibling_value: bool,
}

impl<'a, D: DomView> Resolver<'a, D> {
    fn new_with_presence(
        dom: &'a D,
        index: &'a RuleIndex,
        limits: &'a StyleLimits,
        env: ResolveEnv,
        quirks: bool,
        presence: DocPresence,
    ) -> Self {
        Self::new_inner(dom, index, limits, env, quirks, Some(presence), None)
    }

    fn new_incremental_cached(
        dom: &'a D,
        index: &'a RuleIndex,
        limits: &'a StyleLimits,
        env: ResolveEnv,
        quirks: bool,
        cache: Option<RestyleCache>,
    ) -> Self {
        Self::new_inner(dom, index, limits, env, quirks, None, cache)
    }

    fn new_inner(
        dom: &'a D,
        index: &'a RuleIndex,
        limits: &'a StyleLimits,
        env: ResolveEnv,
        quirks: bool,
        presence: Option<DocPresence>,
        cache: Option<RestyleCache>,
    ) -> Self {
        let (doc_state_mask, doc_bloom, cache_node_hint) = match presence {
            Some(p) => (p.state_mask, p.bloom, dom.node_count()),
            None => (ElementState(u32::MAX), None, 16),
        };
        let caps = cache_caps(
            cache_node_hint,
            index.author_rule_count as usize,
            index.has_pseudo_rules,
        );
        let mut cache = cache.unwrap_or_default();
        cache.prepare(index, &caps);
        Self {
            dom,
            index,
            limits,
            env,
            quirks,
            class_buf_a: cache.class_buf_a,
            class_buf_b: cache.class_buf_b,
            candidates: cache.candidates,
            pseudo_candidates: cache.pseudo_candidates,
            seen_epoch: cache.seen_epoch,
            seen_gen: 0,
            attr_memo: AttrMemo::default(),
            expanded: cache.expanded,
            lazy_decls: cache.lazy_decls,
            lazy_ranges: cache.lazy_ranges,
            lazy_custom_names: cache.lazy_custom_names,
            decl_arena: cache.decl_arena,
            winners: cache.winners,
            matched: cache.matched,
            custom_atoms: cache.custom_atoms,
            scratch_shorthand: cache.scratch_shorthand,
            tag_buf: cache.tag_buf,
            tag_bucket_cache: cache.tag_bucket_cache,
            class_bucket_cache: cache.class_bucket_cache,
            hints: cache.hints,
            equiv_cache: cache.equiv_cache,
            cold_apply: cache
                .cold_apply
                .unwrap_or_else(|| Box::new(ColdApplyState::default())),
            share_cache: cache.share_cache,
            share_mask: caps.share - 1,
            post_cache: cache.post_cache,
            post_mask: caps.post - 1,
            post_cache_dirty: false,
            post_arena: cache.post_arena,
            pseudo_cache: cache.pseudo_cache,
            pseudo_mask: caps.pseudo.saturating_sub(1),
            pseudo_cache_dirty: false,
            pseudo_arena: cache.pseudo_arena,
            match_cache: MatchCache::default(),
            inline_cache: cache.inline_cache,
            is_restyle: false,
            parent_dependent_non_inherited: false,
            next_equiv: 2,
            doc_state_mask,
            doc_bloom,
            scope_stacks: cache.scope_stacks,
            scope_undo: cache.scope_undo,
            container_stack: cache.container_stack,
            container_chain_id: 0,
            node_path: cache.node_path,
            current_depth: 0,
            has_scopes: !index.scopes.is_empty(),
            has_lazy_rules: index.has_lazy_rules,
            track_ancestor_filter: index.track_ancestor_filter,
            index_sibling_values: cache.index_sibling_values,
            saw_sibling_value: cache.index_sibling_values,
        }
    }

    fn into_restyle_cache(self) -> RestyleCache {
        let index_id = self.index.id;
        RestyleCache {
            index_id,
            index_sibling_values: self.index_sibling_values,
            lazy_decls: self.lazy_decls,
            lazy_ranges: self.lazy_ranges,
            lazy_custom_names: self.lazy_custom_names,
            decl_arena: self.decl_arena,
            inline_cache: self.inline_cache,
            tag_bucket_cache: self.tag_bucket_cache,
            class_bucket_cache: self.class_bucket_cache,
            class_buf_a: self.class_buf_a,
            class_buf_b: self.class_buf_b,
            candidates: self.candidates,
            pseudo_candidates: self.pseudo_candidates,
            seen_epoch: self.seen_epoch,
            expanded: self.expanded,
            winners: self.winners,
            matched: self.matched,
            custom_atoms: self.custom_atoms,
            scratch_shorthand: self.scratch_shorthand,
            tag_buf: self.tag_buf,
            hints: self.hints,
            equiv_cache: self.equiv_cache,
            cold_apply: Some(self.cold_apply),
            share_cache: self.share_cache,
            post_cache: self.post_cache,
            post_arena: self.post_arena,
            pseudo_cache: self.pseudo_cache,
            pseudo_arena: self.pseudo_arena,
            scope_stacks: self.scope_stacks,
            scope_undo: self.scope_undo,
            container_stack: self.container_stack,
            node_path: self.node_path,
        }
    }

    fn env_with_container(&self, node: NodeId, known_siblings: Option<(u32, u32)>) -> ResolveEnv {
        let mut env = self.env;
        if let Some((index, count)) = known_siblings {
            env.sibling_index = index;
            env.sibling_count = count;
        } else {
            let (index, count) = sibling_index_and_count(self.dom, node);
            env.sibling_index = index;
            env.sibling_count = count;
        }
        let size = self
            .container_stack
            .iter()
            .rev()
            .find(|entry| entry.kind != CONTAINER_TYPE_NORMAL)
            .and_then(|entry| self.dom.container_size(entry.node));
        let (width, height) = size.unwrap_or((env.viewport_width, env.viewport_height));
        env.container_width = width;
        env.container_height = height;
        env
    }

    fn push_container(&mut self, node: NodeId, pool: &StylePool, style: StyleId) {
        let Some((kind, names)) = container_info(pool, style) else {
            return;
        };
        self.container_chain_id = u64::from(node.0) + 1;
        self.container_stack
            .push(ContainerEntry { node, kind, names });
    }

    fn pop_containers_to(&mut self, target: usize) {
        if self.container_stack.len() <= target {
            return;
        }
        self.container_stack.truncate(target);
        let innermost = self.container_stack.last();
        self.container_chain_id = innermost.map_or(0, |entry| u64::from(entry.node.0) + 1);
    }

    /// Pushes one matched rule's declarations, keyed by origin, layer, specificity and hops.
    #[inline]
    fn push_rule_winners(&mut self, index: &RuleIndex, rule_idx: usize, hops: u16) {
        let Some(rule) = index.rules.get(rule_idx) else {
            return;
        };
        let Some(meta) = index.rule_meta.get(rule_idx) else {
            return;
        };
        let lazy_range = match self.lazy_ranges.get(rule_idx) {
            Some(&range) if range.0 != u32::MAX => Some(range),
            _ => None,
        };
        let (decls, base) = match lazy_range {
            Some((start, len)) => {
                let end = (start as usize).saturating_add(len as usize);
                let decls = self.lazy_decls.get(start as usize..end).unwrap_or(&[]);
                (decls, src_handle(SRC_LAZY, start))
            }
            None => {
                let start = meta.decl_start as usize;
                let end = start.saturating_add(meta.decl_len as usize);
                let decls = index.decls.get(start..end).unwrap_or(&[]);
                (decls, src_handle(SRC_EAGER, meta.decl_start))
            }
        };
        let specificity = rule.selector.specificity;
        let normal = CascadeKey::new(
            meta.origin,
            false,
            meta.layer_rank,
            hops,
            specificity,
            meta.source_order,
        );
        let important = CascadeKey::new(
            meta.origin,
            true,
            meta.layer_rank,
            hops,
            specificity,
            meta.source_order,
        );
        self.winners.reserve(decls.len());
        let mut src = base;
        for decl in decls {
            self.winners.push(WinnerEntry {
                key: if decl.important { important } else { normal },
                compiled: decl.compiled,
                src,
                property: decl.property,
            });
            src = src.wrapping_add(1);
        }
    }

    fn ensure_rule_decls(&mut self, rule_idx: usize) {
        if self
            .lazy_ranges
            .get(rule_idx)
            .is_some_and(|range| range.0 != u32::MAX)
        {
            return;
        }
        let Some(raw) = self
            .index
            .rule_meta
            .get(rule_idx)
            .and_then(RuleMeta::raw_decl)
        else {
            return;
        };
        self.compile_rule_decls(rule_idx, raw);
    }

    #[cold]
    #[inline(never)]
    fn compile_rule_decls(&mut self, rule_idx: usize, raw: (u16, u32, u32)) {
        let new_start = self.lazy_decls.len() as u32;
        let index = self.index;
        let base = index.custom_names.len() as u32;
        let mut custom =
            CustomNameSink::new(&mut self.lazy_custom_names, base, &mut self.decl_arena);
        index.compile_lazy_decls(
            raw,
            self.limits,
            &mut self.scratch_shorthand,
            &mut self.lazy_decls,
            &mut custom,
        );
        let len = (self.lazy_decls.len() as u32).saturating_sub(new_start);
        if self.lazy_ranges.len() <= rule_idx {
            self.lazy_ranges.resize(rule_idx + 1, (u32::MAX, 0));
        }
        if let Some(range) = self.lazy_ranges.get_mut(rule_idx) {
            *range = (new_start, len);
        }
    }

    /// Allocates the styles table and walks the whole document from a root frame.
    #[inline(never)]
    fn resolve_whole_document(&mut self, node_count: usize, root: NodeId) -> DocumentStyles {
        let mut styles = DocumentStyles {
            node_styles: vec![StyleId::INITIAL; node_count],
            ..DocumentStyles::default()
        };
        styles.pool.reset_pass_counters();
        self.walk_subtree(Frame::new(root), &mut styles);
        styles.parent_dependent_non_inherited = self.parent_dependent_non_inherited;
        styles
    }

    fn walk_stack(&mut self, stack: &mut Vec<Frame>, styles: &mut DocumentStyles) -> usize {
        let mut visited = 0usize;
        let has_scopes = self.has_scopes;
        let has_sibling_cond = self.index.has_sibling_cond;
        while let Some(frame) = stack.last_mut() {
            let Some(node) = frame.next else {
                if let Some(popped) = stack.pop() {
                    self.pop_scopes_to(popped.scope_undo_len);
                    self.pop_containers_to(popped.container_undo_len);
                }
                continue;
            };
            if has_scopes {
                self.pop_scopes_to(frame.scope_undo_len);
                frame.scope_undo_len = self.scope_undo.len();
            }
            self.pop_containers_to(frame.container_undo_len);
            frame.container_undo_len = self.container_stack.len();
            let is_element = self.dom.is_element(node);
            if is_element {
                frame.elem_index = frame.elem_index.saturating_add(1);
            }
            let (depth, filter, sibling_bloom) = (frame.depth, frame.filter, frame.sibling_bloom);
            let known_siblings =
                (frame.elem_count > 0).then_some((frame.elem_index, frame.elem_count));
            let pushed = has_scopes && is_element && self.enter_scopes(node, depth, filter);
            let frame_index = stack.len() - 1;
            let bloom = self.visit_node(node, stack, styles, pushed, sibling_bloom, known_siblings);
            let dom = self.dom;
            if let Some(frame) = stack.get_mut(frame_index) {
                if has_sibling_cond {
                    frame.sibling_bloom = frame.sibling_bloom.union(bloom);
                }
                frame.next = dom.next_sibling(node);
            }
            visited += 1;
        }
        visited
    }

    fn walk_subtree(&mut self, start: Frame, styles: &mut DocumentStyles) -> usize {
        let mut stack = vec![start];
        self.walk_stack(&mut stack, styles)
    }

    fn restyle_from(&mut self, root: NodeId, styles: &mut DocumentStyles) -> usize {
        self.restyle_from_with(root, styles, None, false)
    }

    /// Walks a restyle root's parent chain once; cold, one call per restyle entry.
    #[cold]
    #[inline(never)]
    fn prepare_restyle_root(&mut self, root: NodeId, styles: &mut DocumentStyles) -> RestyleRoot {
        let dom = self.dom;
        let parent_node = dom.parent(root);
        let parent_style = parent_node.map_or(StyleId::INITIAL, |p| styles.style_for(p.as_usize()));
        let mut chain = Vec::new();
        let mut current = parent_node;
        while let Some(node) = current {
            chain.push(node);
            current = dom.parent(node);
        }
        if let Some(&node) = chain.iter().rev().find(|&&node| dom.is_element(node)) {
            let boxed = styles.pool.get(styles.style_for(node.as_usize()));
            let (font_size, line_height) = (boxed.font_size, line_height_or_fallback(boxed));
            self.env.root_font_size = font_size;
            styles.pool.root_line_height = line_height;
        }
        let parent_flex_grid = chain
            .iter()
            .find_map(|&node| {
                let display = styles.pool.get(styles.style_for(node.as_usize())).display;
                (display != DisplayMode::Contents).then_some(is_flex_grid(display))
            })
            .unwrap_or(false);
        self.container_stack.clear();
        self.container_chain_id = 0;
        let mut filter = AncestorFilter::new();
        let mut lower = String::new();
        let mut table_has_cellpadding = false;
        let mut chain_structural = false;
        let mut parent_structural = false;
        for (index, &node) in chain.iter().rev().enumerate() {
            let depth = index as u32 + 1;
            if dom.is_element(node) {
                let style = styles.style_for(node.as_usize());
                self.push_container(node, &styles.pool, style);
                if self.has_scopes {
                    self.set_path_node(node, depth);
                    self.enter_scopes(node, depth, filter);
                }
                let scan = self.scan_node_classes(node, filter, AncestorFilter::new(), false);
                chain_structural |= scan.triggers_anc_structural;
                if index + 1 == chain.len() {
                    parent_structural = scan.triggers_parent_structural;
                }
                push_ancestor_keys(dom, node, &mut filter, &mut lower);
                if is_table_element(dom, node) {
                    table_has_cellpadding = dom.attr_value(node, "cellpadding").is_some();
                }
            }
        }
        let anc_structural = chain_structural
            || (!self.index.structural_ancestor_masks.is_empty()
                && self.ancestor_triggers_structural(filter));
        RestyleRoot {
            parent_style,
            parent_flex_grid,
            filter,
            depth: chain.len() as u32 + 1,
            anc_structural,
            parent_structural,
            table_has_cellpadding,
        }
    }

    fn restyle_from_with(
        &mut self,
        root: NodeId,
        styles: &mut DocumentStyles,
        known_siblings: Option<(u32, u32)>,
        prune_descendants: bool,
    ) -> usize {
        self.is_restyle = true;
        let dom = self.dom;
        let old_root = styles.node_styles.get(root.as_usize()).copied();
        let all_old = styles.node_styles.len() >= dom.node_count();
        styles
            .node_styles
            .resize(dom.node_count(), StyleId::INITIAL);
        let prepared = self.prepare_restyle_root(root, styles);
        let root_pushed =
            self.has_scopes && self.enter_scopes(root, prepared.depth, prepared.filter);
        let mut stack = vec![Frame {
            parent_style: prepared.parent_style,
            parent_equiv: 1,
            parent_flex_grid: prepared.parent_flex_grid,
            filter: prepared.filter,
            sibling_bloom: AncestorFilter::new(),
            next: None,
            depth: prepared.depth,
            scope_undo_len: 0,
            container_undo_len: 0,
            anc_structural: prepared.anc_structural,
            parent_structural: prepared.parent_structural,
            table_has_cellpadding: prepared.table_has_cellpadding,
            elem_index: 0,
            elem_count: 0,
        }];
        self.visit_node(
            root,
            &mut stack,
            styles,
            root_pushed,
            AncestorFilter::new(),
            known_siblings,
        );
        let prune = prune_descendants
            && all_old
            && !self.index.has_non_inherited_inherit_keyword
            && !styles.parent_dependent_non_inherited
            && !self.parent_dependent_non_inherited
            && old_root.is_some_and(|old| {
                let new = styles.style_for(root.as_usize());
                let container_safe = !self.index.has_container_rules
                    || (container_info(&styles.pool, old).is_none()
                        && container_info(&styles.pool, new).is_none());
                inherited_eq(&styles.pool, old, new) && container_safe
            });
        if prune {
            stack.truncate(1);
        }
        let visited = 1 + self.walk_stack(&mut stack, styles);
        styles.parent_dependent_non_inherited |= self.parent_dependent_non_inherited;
        visited
    }

    #[inline(never)]
    fn visit_node(
        &mut self,
        node: NodeId,
        stack: &mut Vec<Frame>,
        styles: &mut DocumentStyles,
        node_pushed_scope: bool,
        sib_bloom: AncestorFilter,
        known_siblings: Option<(u32, u32)>,
    ) -> AncestorFilter {
        let Some(frame) = stack.last() else {
            return AncestorFilter::new();
        };
        let parent_structural = frame.parent_structural;
        let (
            parent_style,
            parent_equiv,
            parent_flex_grid,
            filter,
            depth,
            anc_structural,
            table_has_cellpadding,
        ) = (
            frame.parent_style,
            frame.parent_equiv,
            frame.parent_flex_grid,
            frame.filter,
            frame.depth,
            frame.anc_structural,
            frame.table_has_cellpadding,
        );
        if !self.dom.is_element(node) {
            return self.visit_non_element(node, stack, styles);
        }
        if self.has_scopes {
            self.begin_scoped_node(node, depth);
        }
        let node_state = self.dom.element_state(node);
        let first_child = self.dom.first_child(node);
        let build_bloom =
            (first_child.is_some() && self.track_ancestor_filter) || self.index.has_sibling_cond;
        let class_scan = self.scan_node_classes(node, filter, sib_bloom, build_bloom);
        let is_table = first_child.is_some() && is_table_element(self.dom, node);
        let attr_scan = scan_node_attrs(
            &mut self.attr_memo,
            self.dom,
            self.index,
            node,
            table_has_cellpadding,
            is_table,
        );
        let is_document_root = parent_style == StyleId::INITIAL && self.is_document_root(node);
        let pos_bits = self.position_bits(node);
        let lang_hash = if self.index.has_lang_rules {
            self.node_lang_hash(node)
        } else {
            0
        };
        let scoped = is_document_root || node_pushed_scope;
        let has_referenced_id = class_scan.referenced_id;
        if attr_scan.has_sibling {
            self.saw_sibling_value = true;
        }
        let sibling_values = self.saw_sibling_value;
        let base_shareable = !scoped
            && !sibling_values
            && !self.index.has_unscoped_nth_or_sib
            && !anc_structural
            && !parent_structural
            && !self.sib_structural(sib_bloom)
            && attr_scan.attr_key.is_some()
            && !has_referenced_id
            && !class_scan.structural;
        let shareable = base_shareable && !attr_scan.has_hints;
        let equiv_shareable = base_shareable
            || (!scoped
                && !self.index.has_non_rightmost_structural
                && attr_scan.attr_key.is_some()
                && !has_referenced_id
                && !class_scan.triggers_anc_structural
                && !class_scan.triggers_parent_structural);
        let key = ShareKey {
            parent_equiv,
            parent_style,
            parent_flex_grid,
            state: node_state,
            fingerprint: class_scan.fingerprint,
            inline_hash: attr_scan.inline_hash,
            lang_hash,
            attr_hash: attr_scan.attr_key.unwrap_or_default(),
            pos_bits,
            container_chain: self.container_chain_id,
        };
        let hit = if shareable {
            let slot = share_slot(&key) & self.share_mask;
            self.lookup_share(slot, &key, node, styles)
        } else {
            u64::MAX
        };
        let (style, child_equiv) = if hit != u64::MAX {
            let entry_style = StyleId(hit as u32);
            let entry_equiv = (hit >> 32) as u32;
            let equiv = if first_child.is_some() && entry_equiv == 0 {
                self.equiv_for(node, &key, entry_style)
            } else {
                entry_equiv
            };
            (entry_style, equiv)
        } else {
            let flags = MissFlags::new(
                is_document_root,
                equiv_shareable,
                shareable,
                attr_scan.has_hints,
                first_child.is_some(),
                sibling_values,
            );
            let packed = self.resolve_node_miss(node, styles, &key, filter, flags, known_siblings);
            (StyleId(packed as u32), (packed >> 32) as u32)
        };
        if let Some(slot) = styles.node_styles.get_mut(node.as_usize()) {
            *slot = style;
        }
        self.push_container(node, &styles.pool, style);
        if let Some(child) = first_child {
            self.push_child_frame(
                stack,
                styles,
                style,
                child_equiv,
                child,
                is_table,
                &class_scan,
                &attr_scan,
            );
        }
        class_scan.bloom
    }

    /// Handles a non-element node: records its initial style and descends into its child.
    #[inline(never)]
    fn visit_non_element(
        &mut self,
        node: NodeId,
        stack: &mut Vec<Frame>,
        styles: &mut DocumentStyles,
    ) -> AncestorFilter {
        let Some(frame) = stack.last() else {
            return AncestorFilter::new();
        };
        let (parent_style, parent_equiv, parent_flex_grid, filter, depth) = (
            frame.parent_style,
            frame.parent_equiv,
            frame.parent_flex_grid,
            frame.filter,
            frame.depth,
        );
        let (anc_structural, table_has_cellpadding) =
            (frame.anc_structural, frame.table_has_cellpadding);
        if let Some(slot) = styles.node_styles.get_mut(node.as_usize()) {
            *slot = StyleId::INITIAL;
        }
        if let Some(child) = self.dom.first_child(node) {
            let undo_len = self.scope_undo.len();
            push_frame(
                stack,
                parent_style,
                parent_equiv,
                parent_flex_grid,
                filter,
                child,
                depth + 1,
                undo_len,
                self.container_stack.len(),
                anc_structural,
                table_has_cellpadding,
                false,
                count_element_siblings(self.dom, child),
            );
        }
        AncestorFilter::new()
    }

    /// Pushes the first child frame of a resolved element; outlined for register pressure.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn push_child_frame(
        &mut self,
        stack: &mut Vec<Frame>,
        styles: &mut DocumentStyles,
        style: StyleId,
        child_equiv: u32,
        child: NodeId,
        is_table: bool,
        class_scan: &NodeClassScan,
        attr_scan: &NodeAttrScan,
    ) {
        let Some(frame) = stack.last() else {
            return;
        };
        let (parent_flex_grid, filter, depth) = (frame.parent_flex_grid, frame.filter, frame.depth);
        let (anc_structural, table_has_cellpadding) =
            (frame.anc_structural, frame.table_has_cellpadding);
        let child_filter = filter.union(class_scan.bloom);
        let child_anc_structural = anc_structural
            || class_scan.triggers_anc_structural
            || (!self.index.structural_ancestor_masks.is_empty()
                && self.ancestor_triggers_structural(child_filter));
        let child_table_has_cellpadding = if is_table {
            attr_scan.has_cellpadding
        } else {
            table_has_cellpadding
        };
        let undo_len = self.scope_undo.len();
        let child_flex_grid = flex_grid_for_child(&styles.pool, style, parent_flex_grid);
        push_frame(
            stack,
            style,
            child_equiv,
            child_flex_grid,
            child_filter,
            child,
            depth + 1,
            undo_len,
            self.container_stack.len(),
            child_anc_structural,
            child_table_has_cellpadding,
            class_scan.triggers_parent_structural,
            count_element_siblings(self.dom, child),
        );
    }

    /// Starts scope tracking for an element; cold, scoped rules are rare.
    #[cold]
    #[inline(never)]
    fn begin_scoped_node(&mut self, node: NodeId, depth: u32) {
        self.current_depth = depth;
        self.set_path_node(node, depth);
    }

    /// Language hash for `:lang()` matching; called only when a sheet uses it.
    #[cold]
    #[inline(never)]
    fn node_lang_hash(&self, node: NodeId) -> u64 {
        hash_optional_text(self.dom.lang_value(node))
    }

    /// True for the document root element, whose resolve resets the root caches.
    #[cold]
    #[inline(never)]
    fn is_document_root(&self, node: NodeId) -> bool {
        !self
            .dom
            .parent(node)
            .is_some_and(|p| self.dom.is_element(p))
    }

    #[inline(never)]
    fn resolve_node_miss(
        &mut self,
        node: NodeId,
        styles: &mut DocumentStyles,
        key: &ShareKey,
        filter: AncestorFilter,
        flags: MissFlags,
        known_siblings: Option<(u32, u32)>,
    ) -> u64 {
        self.hints.clear();
        if flags.has(MissFlags::HAS_HINTS) {
            self.collect_hints(node);
        }
        let style = self.resolve_uncached(
            node,
            key.parent_style,
            key.state,
            filter,
            key.inline_hash,
            key.parent_flex_grid,
            known_siblings,
            flags.has(MissFlags::SIBLING_VALUES),
            &mut styles.pool,
        );
        if flags.has(MissFlags::IS_DOCUMENT_ROOT) {
            self.reset_root_caches(styles, style);
        }
        let child_flex_grid = flex_grid_for_child(&styles.pool, style, key.parent_flex_grid);
        if self.index.has_pseudo_rules {
            let before = self.container_stack.len();
            self.push_container(node, &styles.pool, style);
            self.resolve_pseudo_styles(
                node,
                filter,
                style,
                styles,
                key.state,
                child_flex_grid,
                known_siblings,
            );
            self.pop_containers_to(before);
        }
        let my_equiv = if !flags.has(MissFlags::HAS_CHILDREN) {
            0
        } else if flags.has(MissFlags::EQUIV_SHAREABLE) {
            self.equiv_for(node, key, style)
        } else {
            self.alloc_equiv()
        };
        let skip_share = self.index.has_container_rules
            && container_info(&styles.pool, style)
                .is_some_and(|(kind, _)| kind != CONTAINER_TYPE_NORMAL);
        if flags.has(MissFlags::SHAREABLE) && !skip_share {
            self.store_miss_share(node, key, styles, style, my_equiv);
        }
        u64::from(style.0) | (u64::from(my_equiv) << 32)
    }

    #[cold]
    #[inline(never)]
    fn collect_hints(&mut self, node: NodeId) {
        collect_presentational_hints_into(self.dom, node, &mut self.hints);
    }

    #[cold]
    #[inline(never)]
    fn reset_root_caches(&mut self, styles: &DocumentStyles, style: StyleId) {
        self.env.root_font_size = styles.pool.get(style).font_size;
        if self.post_cache_dirty {
            self.post_cache.fill(None);
            self.post_cache_dirty = false;
        }
        if self.pseudo_cache_dirty {
            self.pseudo_cache.fill(None);
            self.pseudo_cache_dirty = false;
        }
    }

    #[inline(never)]
    fn store_miss_share(
        &mut self,
        node: NodeId,
        key: &ShareKey,
        styles: &DocumentStyles,
        style: StyleId,
        equiv_id: u32,
    ) {
        let pseudos = if styles.pseudo_styles.is_empty() {
            (None, None, None)
        } else {
            let idx = node.as_usize();
            (
                styles.pseudo_style_for(idx, PseudoElement::Before),
                styles.pseudo_style_for(idx, PseudoElement::After),
                styles.pseudo_style_for(idx, PseudoElement::Marker),
            )
        };
        let entry = ShareEntry {
            parent_equiv: key.parent_equiv,
            parent_style: key.parent_style,
            parent_flex_grid: key.parent_flex_grid,
            state: key.state,
            fingerprint: key.fingerprint,
            inline_hash: key.inline_hash,
            lang_hash: key.lang_hash,
            attr_hash: key.attr_hash,
            pos_bits: key.pos_bits,
            container_chain: key.container_chain,
            node,
            style,
            equiv_id,
            before: pseudos.0,
            after: pseudos.1,
            marker: pseudos.2,
        };
        let slot = share_slot(key) & self.share_mask;
        self.store_share(slot, entry);
    }

    fn sib_structural(&self, sib_bloom: AncestorFilter) -> bool {
        !self.index.structural_sibling_masks.is_empty()
            && self
                .index
                .structural_sibling_masks
                .iter()
                .any(|&mask| sib_bloom.matches_mask(mask))
    }

    fn ancestor_triggers_structural(&self, filter: AncestorFilter) -> bool {
        self.index
            .structural_ancestor_masks
            .iter()
            .any(|&mask| filter.matches_mask(mask))
    }

    #[inline(never)]
    fn scan_node_classes(
        &self,
        node: NodeId,
        filter: AncestorFilter,
        sib_bloom: AncestorFilter,
        build_bloom: bool,
    ) -> NodeClassScan {
        let dom = self.dom;
        let index = self.index;
        let mut fingerprint = 0u64;
        let mut bloom = AncestorFilter::new();
        let mut structural = false;
        let mut triggers_anc_structural = false;
        let mut triggers_parent_structural = false;
        let exact_anc = index.has_structural_ancestor_exact;
        let exact_parent = index.has_structural_parent_exact;
        let check_tags = !index.structural_tags.is_empty();
        let check_classes = !index.structural_classes.is_empty();
        if let Some(tag) = dom.tag_name(node) {
            fingerprint = fnv_str_lower(tag);
            if build_bloom || check_tags {
                with_ascii_lower(tag, |lower| {
                    if build_bloom {
                        bloom.push_str(lower);
                    }
                    if check_tags {
                        structural = index.is_structural_tag_for(lower, filter, sib_bloom);
                    }
                });
            }
            if exact_anc {
                triggers_anc_structural = index.is_structural_ancestor_tag(tag);
            }
            if exact_parent {
                triggers_parent_structural = index.is_structural_parent_tag(tag);
            }
        }
        let id = dom.id_str(node);
        fingerprint = (fingerprint ^ u64::from(id.is_some())).wrapping_mul(0x0000_0100_0000_01B3);
        if exact_anc {
            triggers_anc_structural |= id.is_some_and(|id| index.is_structural_ancestor_id(id));
        }
        if exact_parent {
            triggers_parent_structural |= id.is_some_and(|id| index.is_structural_parent_id(id));
        }
        if let Some(id) = id.filter(|_| build_bloom) {
            bloom.push_str(id);
        }
        dom.for_each_class(node, &mut |class| {
            for byte in class.bytes() {
                fingerprint ^= u64::from(byte);
                fingerprint = fingerprint.wrapping_mul(0x0000_0100_0000_01B3);
            }
            fingerprint ^= 0xff;
            fingerprint = fingerprint.wrapping_mul(0x0000_0100_0000_01B3);
            if check_classes {
                structural |= index.is_structural_class_for(class, filter, sib_bloom);
            }
            if exact_anc {
                triggers_anc_structural |= index.is_structural_ancestor_class(class);
            }
            if exact_parent {
                triggers_parent_structural |= index.is_structural_parent_class(class);
            }
            if build_bloom {
                bloom.push_str(class);
            }
        });
        let referenced_id = id.is_some_and(|id| {
            !index.referenced_ids.is_empty() && index.is_referenced_id(id, self.quirks)
        });
        NodeClassScan {
            fingerprint,
            structural,
            bloom,
            triggers_anc_structural,
            triggers_parent_structural,
            referenced_id,
        }
    }

    fn position_bits(&self, node: NodeId) -> u8 {
        let mut bits = 0u8;
        if self.index.has_universal_pos_pseudo {
            let first = !has_element_sibling(self.dom, node, false);
            let last = !has_element_sibling(self.dom, node, true);
            let empty = self.dom.is_empty_for_pseudo(node);
            bits = u8::from(first) | (u8::from(last) << 1) | (u8::from(empty) << 2);
        }
        if self.index.has_namespace_rules {
            bits |= (self.dom.namespace(node) as u8 & 0x3) << 3;
        }
        bits
    }

    #[inline(never)]
    fn lookup_share(
        &mut self,
        slot: usize,
        key: &ShareKey,
        node: NodeId,
        styles: &mut DocumentStyles,
    ) -> u64 {
        for candidate in [slot, slot ^ 1] {
            let Some(entry) = self.share_cache.get(candidate).and_then(|e| e.as_ref()) else {
                continue;
            };
            if entry.inline_hash != key.inline_hash {
                continue;
            }
            if key.inline_hash != 0
                && self.dom.inline_style(entry.node) != self.dom.inline_style(node)
            {
                continue;
            }
            let same = entry.parent_equiv == key.parent_equiv
                && entry.parent_style == key.parent_style
                && entry.parent_flex_grid == key.parent_flex_grid
                && entry.state == key.state
                && entry.fingerprint == key.fingerprint
                && entry.attr_hash == key.attr_hash
                && (!self.index.has_lang_rules
                    || (entry.lang_hash == key.lang_hash
                        && (key.lang_hash == 0
                            || self.dom.lang_value(entry.node) == self.dom.lang_value(node))))
                && entry.pos_bits == key.pos_bits
                && entry.container_chain == key.container_chain
                && self.dom.tag_name(entry.node) == self.dom.tag_name(node)
                && same_classes_filtered(
                    self.dom,
                    entry.node,
                    node,
                    &mut self.class_buf_a,
                    &mut self.class_buf_b,
                    None,
                )
                && self.same_hashed_attrs(key.attr_hash, entry.node, node);
            if same {
                let has_pseudos = entry.before.is_some()
                    || entry.after.is_some()
                    || entry.marker.is_some()
                    || !styles.pseudo_styles.is_empty();
                if has_pseudos {
                    apply_shared_pseudos(styles, node, entry, self.is_restyle);
                }
                return u64::from(entry.style.0) | (u64::from(entry.equiv_id) << 32);
            }
        }
        u64::MAX
    }

    fn store_share(&mut self, slot: usize, entry: ShareEntry) {
        let target = [slot, slot ^ 1]
            .into_iter()
            .find(|&candidate| matches!(self.share_cache.get(candidate), Some(None)))
            .unwrap_or(slot);
        if let Some(slot_ref) = self.share_cache.get_mut(target) {
            *slot_ref = Some(entry);
        }
    }

    fn alloc_equiv(&mut self) -> u32 {
        let id = self.next_equiv;
        self.next_equiv = self.next_equiv.wrapping_add(1).max(2);
        id
    }

    #[inline(never)]
    fn equiv_for(&mut self, node: NodeId, key: &ShareKey, style: StyleId) -> u32 {
        let hash = self.equiv_hash(node, key, style);
        let slot = (hash as usize) & (self.equiv_cache.len() - 1);
        let cached = self.equiv_cache.get(slot).copied().flatten();
        let hit = match cached {
            Some(entry)
                if entry.hash == hash
                    && entry.parent_equiv == key.parent_equiv
                    && entry.style == style
                    && entry.parent_flex_grid == key.parent_flex_grid
                    && entry.state == key.state
                    && entry.attr_hash == key.attr_hash
                    && (!self.index.has_lang_rules
                        || (entry.lang_hash == key.lang_hash
                            && (key.lang_hash == 0
                                || self.dom.lang_value(entry.node)
                                    == self.dom.lang_value(node))))
                    && entry.pos_bits == key.pos_bits
                    && entry.container_chain == key.container_chain
                    && self.same_hashed_attrs(key.attr_hash, entry.node, node)
                    && self.same_equiv_features(entry.node, node) =>
            {
                Some(entry.equiv_id)
            }
            _ => None,
        };
        if let Some(equiv_id) = hit {
            return equiv_id;
        }
        let equiv_id = self.alloc_equiv();
        if let Some(slot_ref) = self.equiv_cache.get_mut(slot) {
            *slot_ref = Some(EquivEntry {
                hash,
                parent_equiv: key.parent_equiv,
                style,
                parent_flex_grid: key.parent_flex_grid,
                state: key.state,
                lang_hash: key.lang_hash,
                attr_hash: key.attr_hash,
                pos_bits: key.pos_bits,
                container_chain: key.container_chain,
                node,
                equiv_id,
            });
        }
        equiv_id
    }

    fn equiv_hash(&self, node: NodeId, key: &ShareKey, style: StyleId) -> u32 {
        let mut hash = u64::from(key.parent_equiv).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        hash ^= u64::from(style.0).rotate_left(32);
        hash ^= u64::from(key.parent_flex_grid) << 63;
        hash = (hash ^ u64::from(key.state.0)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        hash ^= key.attr_hash.rotate_left(23)
            ^ key.lang_hash.rotate_left(29)
            ^ key.container_chain.rotate_left(37);
        if self.index.has_universal_pos_pseudo || self.index.has_namespace_rules {
            hash ^= u64::from(key.pos_bits) << 56;
        }
        if !self.index.ancestor_tags.is_empty() {
            let tag = self.dom.tag_name(node).unwrap_or_default();
            fold_bytes(&mut hash, tag.as_bytes());
        }
        self.dom.for_each_class(node, &mut |class| {
            if is_ancestor_class(self.index, class) {
                fold_bytes(&mut hash, class.as_bytes());
            }
        });
        (hash ^ (hash >> 32)) as u32
    }

    /// Past 64 tests `attr_hash` is a hash, not an exact mask, so compare the attributes.
    fn same_hashed_attrs(&self, attr_hash: u64, a: NodeId, b: NodeId) -> bool {
        !self.index.attr_key_hashed
            || attr_hash == 0
            || same_referenced_attrs(self.dom, self.index, a, b)
    }

    fn same_equiv_features(&mut self, a: NodeId, b: NodeId) -> bool {
        let tag_same =
            self.index.ancestor_tags.is_empty() || self.dom.tag_name(a) == self.dom.tag_name(b);
        let index = self.index;
        tag_same
            && same_classes_filtered(
                self.dom,
                a,
                b,
                &mut self.class_buf_a,
                &mut self.class_buf_b,
                Some(index),
            )
    }

    fn set_path_node(&mut self, node: NodeId, depth: u32) {
        let index = depth as usize;
        if self.node_path.len() <= index {
            self.node_path.resize(index + 1, node);
        }
        if let Some(slot) = self.node_path.get_mut(index) {
            *slot = node;
        }
    }

    fn pop_scopes_to(&mut self, target: usize) {
        while self.scope_undo.len() > target {
            let Some(sid) = self.scope_undo.pop() else {
                break;
            };
            if let Some(stack) = self.scope_stacks.get_mut(sid) {
                stack.pop();
            }
        }
    }

    #[inline(never)]
    fn enter_scopes(&mut self, node: NodeId, depth: u32, filter: AncestorFilter) -> bool {
        if self.scope_stacks.is_empty() {
            return false;
        }
        let index = self.index;
        let dom = self.dom;
        let quirks = self.quirks;
        let mut pushed = false;
        for (sid, scope) in index.scopes.iter().enumerate() {
            let stack = self
                .scope_stacks
                .get(sid)
                .map_or(&[][..], |stack| stack.as_slice());
            let disabled = disabled_scope_roots(stack);
            let mut limited_roots: SmallVec<[u32; 4]> = SmallVec::new();
            for &entry in stack.iter().rev() {
                if entry & SCOPE_LIMITED == 0
                    && !disabled.contains(&entry)
                    && self.scope_limit_matches_at(node, scope, filter, entry)
                {
                    limited_roots.push(entry);
                }
            }
            let rooted = self.scope_bloom_may_match(scope.root_bloom_mask)
                && index.matches_scope_matcher(dom, node, &scope.root_matcher, filter, quirks);
            for root_depth in limited_roots {
                self.scope_stacks[sid].push(SCOPE_LIMITED | root_depth);
                self.scope_undo.push(sid);
                pushed = true;
            }
            if rooted {
                self.scope_stacks[sid].push(depth);
                self.scope_undo.push(sid);
                pushed = true;
            }
        }
        pushed
    }

    #[cold]
    #[inline(never)]
    fn scope_limit_matches_at(
        &self,
        node: NodeId,
        scope: &ScopeDef,
        filter: AncestorFilter,
        root_depth: u32,
    ) -> bool {
        let Some(root) = self.node_path.get(root_depth as usize).copied() else {
            return false;
        };
        let Some(limit) = scope.limit.as_ref() else {
            return false;
        };
        if !self.scope_bloom_may_match(scope.limit_bloom_mask) {
            return false;
        }
        if !selectors_use_scope(&limit.selectors) {
            return scope.limit_matcher.as_ref().is_some_and(|matcher| {
                self.index
                    .matches_scope_matcher(self.dom, node, matcher, filter, self.quirks)
            });
        }
        matches_scope_list(self.dom, node, limit, filter, Some(root))
    }

    fn scope_bloom_may_match(&self, mask: [u64; 2]) -> bool {
        self.doc_bloom.is_none_or(|bloom| bloom.matches_mask(mask))
    }

    fn rule_passes_presence(&self, rule: &IndexedRule, node_state: ElementState) -> bool {
        rule_passes_presence_with(rule, node_state, self.doc_state_mask, self.doc_bloom)
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn resolve_uncached(
        &mut self,
        node: NodeId,
        parent_style: StyleId,
        node_state: ElementState,
        filter: AncestorFilter,
        inline_hash: u64,
        parent_flex_grid: bool,
        known_siblings: Option<(u32, u32)>,
        sibling_values: bool,
        pool: &mut StylePool,
    ) -> StyleId {
        let dom = self.dom;
        let index = self.index;
        self.candidates.clear();
        let query = BucketQuery {
            dom,
            atoms: &index.atoms,
            buckets: &index.normal,
            node,
            filter,
            is_root: dom.parent(node).is_none_or(|p| !dom.is_element(p)),
        };
        gather_bucket_candidates(
            &query,
            &mut self.candidates,
            &mut self.tag_buf,
            &mut self.seen_epoch,
            &mut self.seen_gen,
            Some(&mut self.tag_bucket_cache),
            Some(&mut self.class_bucket_cache),
        );
        self.match_candidates(node, node_state, filter, parent_style, pool);
        canonical_matched(&mut self.matched);
        let container_chain = self.container_chain_id;
        let post_cacheable = !sibling_values && self.hints.is_empty() && self.matched.len() <= 64;
        let post_hash = post_match_hash(
            parent_style,
            parent_flex_grid,
            inline_hash,
            container_chain,
            &self.matched,
        ) as u32;
        let post_slot = (post_hash as usize) & self.post_mask;
        if post_cacheable {
            let hit = self.lookup_post_match(
                post_hash,
                parent_style,
                parent_flex_grid,
                inline_hash,
                container_chain,
                node,
                &self.matched,
            );
            if let Some(style) = hit {
                return style;
            }
        }
        let resolved =
            self.resolve_matched(node, parent_style, parent_flex_grid, pool, known_siblings);
        if post_cacheable {
            self.store_post_match(
                post_slot,
                PostMatchKey {
                    hash: post_hash,
                    parent_style,
                    parent_flex_grid,
                    inline_hash,
                    container_chain,
                    node,
                    style: resolved,
                },
            );
        }
        resolved
    }

    /// Filters the gathered bucket candidates into `self.matched`.
    #[inline(never)]
    fn match_candidates(
        &mut self,
        node: NodeId,
        node_state: ElementState,
        filter: AncestorFilter,
        parent_style: StyleId,
        pool: &mut StylePool,
    ) {
        let index = self.index;
        let rules = index.rules.as_slice();
        let rule_meta = index.rule_meta.as_slice();
        let rule_filters = index.rule_filters.as_slice();
        let doc_filtered = index.doc_presence_filtered;
        let doc_state_mask = self.doc_state_mask;
        let doc_bloom = self.doc_bloom;
        let quirks = self.quirks;
        let ctx = MatchContext {
            scope_root: None,
            ancestor_filter: Some(filter),
            doc_state_mask: Some(doc_state_mask),
            doc_bloom,
            ..MatchContext::default()
        };
        self.matched.clear();
        let candidates = core::mem::take(&mut self.candidates);
        for &idx in candidates.iter() {
            let rule_idx = idx as usize;
            let Some(rule_filter) = rule_filters.get(rule_idx) else {
                continue;
            };
            let flags = rule_filter.flags;
            if (node_state.0 & rule_filter.requires_state.0) != rule_filter.requires_state.0 {
                continue;
            }
            if flags & RuleFilter::ANCESTOR != 0 && !filter.matches_mask(rule_filter.ancestor_mask)
            {
                continue;
            }
            let rule = rules.get(rule_idx);
            if !doc_filtered {
                let Some(rule) = rule else {
                    continue;
                };
                if !rule_passes_presence_with(rule, node_state, doc_state_mask, doc_bloom) {
                    continue;
                }
            }
            if flags & RuleFilter::TRIVIAL != 0 && !quirks {
                self.matched.push((idx, UNSCOPED_HOPS));
                continue;
            }
            let Some(rule) = rule else {
                continue;
            };
            let meta = rule_meta.get(rule_idx);
            if flags & RuleFilter::CONTAINER != 0 {
                let Some(meta) = meta else {
                    continue;
                };
                if !self.container_matches(meta, parent_style, pool) {
                    continue;
                }
            }
            let hops = if flags & RuleFilter::SCOPED != 0 {
                let Some(meta) = meta else {
                    continue;
                };
                match self.match_rule_selector(node, rule, meta, &ctx) {
                    Some(hops) => hops,
                    None => continue,
                }
            } else {
                if !matches_selector_presence_checked(
                    self.dom,
                    node,
                    &rule.selector,
                    &ctx,
                    &mut self.match_cache,
                ) {
                    continue;
                }
                UNSCOPED_HOPS
            };
            self.matched.push((idx, hops));
        }
        self.candidates = candidates;
    }

    /// Records a post-match cache entry for a resolved style; cold, one per miss.
    #[cold]
    #[inline(never)]
    fn store_post_match(&mut self, slot: usize, key: PostMatchKey) {
        if self.post_arena.len() + self.matched.len() > ARENA_CAP {
            return;
        }
        let match_start = self.post_arena.len() as u32;
        let match_len = self.matched.len() as u16;
        self.post_arena.extend_from_slice(&self.matched);
        let Some(entry) = self.post_cache.get_mut(slot) else {
            return;
        };
        *entry = Some(PostMatchEntry {
            hash: key.hash,
            parent_style: key.parent_style,
            parent_flex_grid: key.parent_flex_grid,
            inline_hash: key.inline_hash,
            container_chain: key.container_chain,
            node: key.node,
            match_start,
            match_len,
            style: key.style,
        });
        self.post_cache_dirty = true;
    }

    #[inline(never)]
    fn resolve_matched(
        &mut self,
        node: NodeId,
        parent_style: StyleId,
        parent_flex_grid: bool,
        pool: &mut StylePool,
        known_siblings: Option<(u32, u32)>,
    ) -> StyleId {
        let index = self.index;
        let dom = self.dom;
        let match_count = self.matched.len();
        if self.has_lazy_rules {
            let mut pos = 0;
            while pos < match_count {
                let Some(&(idx, _)) = self.matched.get(pos) else {
                    break;
                };
                pos += 1;
                self.ensure_rule_decls(idx as usize);
            }
        }
        let (env, limits) = (self.env_with_container(node, known_siblings), self.limits);
        self.winners.clear();
        let mut pos = 0;
        while pos < match_count {
            let Some(&(idx, hops)) = self.matched.get(pos) else {
                break;
            };
            pos += 1;
            self.push_rule_winners(index, idx as usize, hops);
        }
        for (order, (property, _)) in self.hints.iter().enumerate() {
            let key = simple_key(Origin::PresentationalHint, false, order as u32);
            self.winners.push(WinnerEntry {
                key,
                compiled: CompiledValue::Raw,
                src: src_handle(SRC_HINT, order as u32),
                property: *property,
            });
        }
        let saved_names = self.lazy_custom_names.len();
        let saved_arena = self.decl_arena.len();
        let mut inline_overflow = false;
        let inline = dom.inline_style(node).map(|style_text| {
            let (decls, overflow) = inline_decls(
                style_text,
                limits,
                &mut self.inline_cache,
                &mut self.expanded,
                &mut self.lazy_custom_names,
                &mut self.decl_arena,
                index.custom_names.len() as u32,
            );
            inline_overflow = overflow;
            decls
        });
        if let Some(decls) = inline {
            for (order, decl) in decls.iter().enumerate() {
                let key = simple_key(Origin::Inline, decl.important, order as u32);
                let src = src_handle(SRC_INLINE, order as u32);
                push_winner(&mut self.winners, key, src, decl);
            }
        }
        let sources = WinnerSources {
            eager: &index.decls,
            lazy: &self.lazy_decls,
            hints: &self.hints,
            inline: inline.unwrap_or(&[]),
            eager_arena: &index.decl_arena,
            lazy_arena: &self.decl_arena,
            inline_arena: &self.decl_arena,
        };
        if !self.parent_dependent_non_inherited && !index.has_non_inherited_inherit_keyword {
            let dependent = self.winners.iter().any(|&entry| {
                let value = sources.decl(entry).map_or("", |decl| decl.value);
                decl_is_parent_dependent(entry.property, entry.compiled, value)
            });
            self.parent_dependent_non_inherited = dependent;
        }
        let resolved = apply_declarations_with_scratch(
            parent_style,
            parent_flex_grid,
            &mut self.winners,
            &sources,
            env,
            limits,
            &index.properties,
            pool,
            &mut self.cold_apply,
            CustomNames {
                eager: &index.custom_names,
                lazy: &self.lazy_custom_names,
                eager_arena: &index.decl_arena,
                lazy_arena: &self.decl_arena,
            },
            &mut self.custom_atoms,
        );
        if inline_overflow {
            self.rollback_inline_arena(saved_names, saved_arena);
        }
        if self.winners.capacity() > WINNERS_CAP {
            self.winners = Vec::with_capacity(WINNERS_INITIAL_CAP);
        }
        if self.expanded.capacity() > 256 {
            self.expanded = Vec::new();
        }
        resolved
    }

    /// Drops the arena text and name spans of an uncached inline style; cold.
    #[cold]
    #[inline(never)]
    fn rollback_inline_arena(&mut self, names_len: usize, arena_len: usize) {
        self.lazy_custom_names.truncate(names_len);
        self.decl_arena.truncate(arena_len);
        self.custom_atoms = CustomAtoms::default();
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn lookup_post_match(
        &self,
        hash: u32,
        parent_style: StyleId,
        parent_flex_grid: bool,
        inline_hash: u64,
        container_chain: u64,
        node: NodeId,
        matched: &[(u32, u16)],
    ) -> Option<StyleId> {
        let slot = (hash as usize) & self.post_mask;
        let entry = self.post_cache.get(slot)?.as_ref()?;
        let start = entry.match_start as usize;
        let end = start + usize::from(entry.match_len);
        let same = entry.hash == hash
            && entry.parent_style == parent_style
            && entry.parent_flex_grid == parent_flex_grid
            && entry.inline_hash == inline_hash
            && entry.container_chain == container_chain
            && self.post_arena.get(start..end) == Some(matched)
            && (inline_hash == 0
                || self.dom.inline_style(entry.node) == self.dom.inline_style(node));
        same.then_some(entry.style)
    }

    /// `rule_passes_presence` already checked this rule against the same document masks.
    #[inline(never)]
    fn match_rule_selector(
        &mut self,
        node: NodeId,
        rule: &IndexedRule,
        meta: &RuleMeta,
        ctx: &MatchContext,
    ) -> Option<u16> {
        if let Some(sid) = meta.scope_id() {
            let stack = self
                .scope_stacks
                .get(sid as usize)
                .map_or(&[][..], |stack| stack.as_slice());
            let disabled = disabled_scope_roots(stack);
            let mut scoped = ctx.clone();
            for &entry in stack.iter().rev() {
                if entry & SCOPE_LIMITED != 0 || disabled.contains(&entry) {
                    continue;
                }
                let Some(root) = self.node_path.get(entry as usize).copied() else {
                    continue;
                };
                let hops = self
                    .current_depth
                    .saturating_sub(entry)
                    .min(u32::from(u16::MAX - 1)) as u16;
                scoped.scope_root = Some(root);
                if matches_selector_presence_checked(
                    self.dom,
                    node,
                    &rule.selector,
                    &scoped,
                    &mut self.match_cache,
                ) {
                    return Some(hops);
                }
            }
            return None;
        }
        let selector = &rule.selector;
        matches_selector_presence_checked(self.dom, node, selector, ctx, &mut self.match_cache)
            .then_some(UNSCOPED_HOPS)
    }

    #[cold]
    #[inline(never)]
    fn container_matches(&self, meta: &RuleMeta, parent_style: StyleId, pool: &StylePool) -> bool {
        let Some(id) = meta.container_query_id() else {
            return true;
        };
        let Some(query) = self.index.container_queries.get(id as usize) else {
            return false;
        };
        let selected = select_container(
            &self.container_stack,
            pool,
            query.type_requirement(),
            query.name.as_deref(),
        );
        let Some(entry) = selected else {
            return false;
        };
        let metrics = entry.map_or_else(ContainerMetrics::default, |entry| {
            let (width, height) = self.dom.container_size(entry.node).unwrap_or((0.0, 0.0));
            ContainerMetrics {
                name: None,
                width: Some(width),
                height: Some(height),
                inline_size: Some(width),
                block_size: Some(height),
            }
        });
        eval_container_condition(query, &metrics, pool, parent_style)
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn resolve_pseudo_styles(
        &mut self,
        node: NodeId,
        filter: AncestorFilter,
        parent_style: StyleId,
        styles: &mut DocumentStyles,
        node_state: ElementState,
        parent_flex_grid: bool,
        known_siblings: Option<(u32, u32)>,
    ) {
        if !self.index.has_pseudo_rules {
            return;
        }
        let list_item = styles.pool.get(parent_style).display == DisplayMode::ListItem;
        let pseudos = [
            PseudoElement::Before,
            PseudoElement::After,
            PseudoElement::Marker,
        ];
        for (slot, pseudo) in pseudos.into_iter().enumerate() {
            let require_content = slot != 2 || !list_item;
            let present = (slot == 2 || self.index.pseudo_has_content[slot])
                && self.gather_pseudo_candidates(slot, node, node_state, require_content, filter);
            if present {
                self.resolve_pseudo_style(
                    node,
                    pseudo,
                    filter,
                    parent_style,
                    styles,
                    require_content,
                    parent_flex_grid,
                    known_siblings,
                );
            } else {
                drop_pseudo_style(styles, node, pseudo, self.is_restyle);
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn gather_pseudo_candidates(
        &mut self,
        slot: usize,
        node: NodeId,
        node_state: ElementState,
        require_content: bool,
        filter: AncestorFilter,
    ) -> bool {
        let dom = self.dom;
        let index = self.index;
        self.pseudo_candidates.clear();
        let buckets = &index.pseudo_buckets[slot];
        if buckets.is_empty() {
            return false;
        }
        let query = BucketQuery {
            dom,
            atoms: &index.atoms,
            buckets,
            node,
            filter,
            is_root: dom.parent(node).is_none_or(|p| !dom.is_element(p)),
        };
        gather_bucket_candidates(
            &query,
            &mut self.pseudo_candidates,
            &mut self.tag_buf,
            &mut self.seen_epoch,
            &mut self.seen_gen,
            None,
            None,
        );
        self.pseudo_candidates.iter().any(|&idx| {
            let Some(rule) = index.rules.get(idx as usize) else {
                return false;
            };
            let has_content = index
                .rule_meta
                .get(idx as usize)
                .is_some_and(|meta| meta.has_content_decl());
            (!require_content || has_content) && self.rule_passes_presence(rule, node_state)
        })
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn resolve_pseudo_style(
        &mut self,
        node: NodeId,
        pseudo: PseudoElement,
        filter: AncestorFilter,
        parent_style: StyleId,
        styles: &mut DocumentStyles,
        require_content: bool,
        parent_flex_grid: bool,
        known_siblings: Option<(u32, u32)>,
    ) {
        let node_state = self.dom.element_state(node);
        let mut matched: SmallVec<[(u32, u16); 16]> = SmallVec::new();
        let index = self.index;
        let ctx = MatchContext {
            scope_root: None,
            ancestor_filter: Some(filter),
            doc_state_mask: Some(self.doc_state_mask),
            doc_bloom: self.doc_bloom,
            ..MatchContext::default()
        };
        let candidate_count = self.pseudo_candidates.len();
        let mut pos = 0;
        while pos < candidate_count {
            let Some(&idx) = self.pseudo_candidates.get(pos) else {
                break;
            };
            pos += 1;
            let Some(rule) = index.rules.get(idx as usize) else {
                continue;
            };
            let Some(meta) = index.rule_meta.get(idx as usize) else {
                continue;
            };
            if !self.rule_passes_presence(rule, node_state) {
                continue;
            }
            if meta.container_query_id().is_some()
                && !self.container_matches(meta, parent_style, &styles.pool)
            {
                continue;
            }
            let Some(hops) = self.match_rule_selector(node, rule, meta, &ctx) else {
                continue;
            };
            matched.push((idx, hops));
        }
        canonical_matched(&mut matched);
        let has_content = matched.iter().any(|&(idx, _)| {
            index
                .rule_meta
                .get(idx as usize)
                .is_some_and(|meta| meta.has_content_decl())
        });
        if matched.is_empty() || (require_content && !has_content) {
            drop_pseudo_style(styles, node, pseudo, self.is_restyle);
            return;
        }
        let pseudo_slot = pseudo as u8;
        let container_chain = self.container_chain_id;
        let seed = u64::from(parent_style.0).rotate_left(32)
            ^ u64::from(pseudo_slot)
            ^ container_chain.rotate_left(19)
            ^ (u64::from(parent_flex_grid) << 40);
        let pseudo_hash = matched_hash(seed, &matched);
        let cached = if self.saw_sibling_value {
            None
        } else {
            self.lookup_pseudo_match(
                pseudo_hash,
                parent_style,
                parent_flex_grid,
                container_chain,
                pseudo_slot,
                &matched,
            )
        };
        if let Some(style) = cached {
            styles
                .pseudo_styles
                .insert((node.as_usize() as u32, pseudo), style);
            return;
        }
        if self.has_lazy_rules {
            for &(idx, _) in &matched {
                self.ensure_rule_decls(idx as usize);
            }
        }
        self.winners.clear();
        for &(idx, hops) in &matched {
            self.push_rule_winners(index, idx as usize, hops);
        }
        if self.winners.is_empty() {
            drop_pseudo_style(styles, node, pseudo, self.is_restyle);
            return;
        }
        let (env, limits) = (self.env_with_container(node, known_siblings), self.limits);
        let sources = WinnerSources {
            eager: &index.decls,
            lazy: &self.lazy_decls,
            hints: &[],
            inline: &[],
            eager_arena: &index.decl_arena,
            lazy_arena: &self.decl_arena,
            inline_arena: "",
        };
        let pseudo_id = apply_declarations_with_scratch(
            parent_style,
            parent_flex_grid,
            &mut self.winners,
            &sources,
            env,
            limits,
            &index.properties,
            &mut styles.pool,
            &mut self.cold_apply,
            CustomNames {
                eager: &index.custom_names,
                lazy: &self.lazy_custom_names,
                eager_arena: &index.decl_arena,
                lazy_arena: &self.decl_arena,
            },
            &mut self.custom_atoms,
        );
        if self.winners.capacity() > WINNERS_CAP {
            self.winners = Vec::with_capacity(WINNERS_INITIAL_CAP);
        }
        styles
            .pseudo_styles
            .insert((node.as_usize() as u32, pseudo), pseudo_id);
        let Ok(match_len) = u16::try_from(matched.len()) else {
            return;
        };
        let arena_len = self.pseudo_arena.len();
        if self.saw_sibling_value || arena_len + matched.len() > ARENA_CAP {
            return;
        }
        let match_start = arena_len as u32;
        self.pseudo_arena.extend_from_slice(&matched);
        let cache_slot = (pseudo_hash as usize) & self.pseudo_mask;
        if let Some(slot) = self.pseudo_cache.get_mut(cache_slot) {
            *slot = Some(PseudoMatchEntry {
                hash: pseudo_hash,
                parent_style,
                parent_flex_grid,
                container_chain,
                pseudo: pseudo_slot,
                match_start,
                match_len,
                style: pseudo_id,
            });
            self.pseudo_cache_dirty = true;
        }
    }

    fn lookup_pseudo_match(
        &self,
        hash: u64,
        parent_style: StyleId,
        parent_flex_grid: bool,
        container_chain: u64,
        pseudo: u8,
        matched: &[(u32, u16)],
    ) -> Option<StyleId> {
        let slot = (hash as usize) & self.pseudo_mask;
        let entry = self.pseudo_cache.get(slot)?.as_ref()?;
        let start = entry.match_start as usize;
        let end = start + usize::from(entry.match_len);
        let same = entry.hash == hash
            && entry.parent_style == parent_style
            && entry.parent_flex_grid == parent_flex_grid
            && entry.container_chain == container_chain
            && entry.pseudo == pseudo
            && self.pseudo_arena.get(start..end) == Some(matched);
        same.then_some(entry.style)
    }
}

type Candidates = SmallVec<[u32; 32]>;

/// Scoped rules count hops down from their root; unscoped rules have infinite distance.
const UNSCOPED_HOPS: u16 = u16::MAX;

/// High bit marks a scope-stack entry that disables the root at the stored depth.
const SCOPE_LIMITED: u32 = 1 << 31;

/// Roots on a scope stack that a limit already disabled, stripped of the marker bit.
#[inline(never)]
fn disabled_scope_roots(stack: &[u32]) -> SmallVec<[u32; 4]> {
    let mut out = SmallVec::new();
    for &entry in stack.iter().rev() {
        if entry & SCOPE_LIMITED != 0 {
            out.push(entry & !SCOPE_LIMITED);
        }
    }
    out
}

/// Winner buffer capacity kept between elements; one huge element frees the rest.
const WINNERS_CAP: usize = 512;

/// Winner buffer capacity pre-reserved once per resolver for typical elements.
const WINNERS_INITIAL_CAP: usize = 64;

const PSEUDO_CACHE_SLOTS: usize = 128;
const ARENA_CAP: usize = 32_768;
const SIMPLE_AUTHOR_RULES: usize = 32;

struct CacheCaps {
    share: usize,
    equiv: usize,
    post: usize,
    pseudo: usize,
}

fn sized(simple: bool, small: usize, large: usize) -> usize {
    if simple {
        small
    } else {
        large
    }
}

/// Picks the small/large pair of the first tier whose exclusive upper bound exceeds the count.
#[inline(never)]
fn tier(node_count: usize, simple: bool, tiers: &[(usize, usize, usize)]) -> usize {
    let mut chosen = tiers[tiers.len() - 1];
    for &entry in tiers {
        if node_count < entry.0 {
            chosen = entry;
            break;
        }
    }
    sized(simple, chosen.1, chosen.2)
}

fn cache_caps(node_count: usize, author_rules: usize, has_pseudo_rules: bool) -> CacheCaps {
    let simple = author_rules <= SIMPLE_AUTHOR_RULES;
    let share = tier(
        node_count,
        simple,
        &[
            (64, 16, 16),
            (256, 32, 32),
            (512, 64, 64),
            (4096, 128, 1024),
            (usize::MAX, 256, 2048),
        ],
    );
    let equiv = tier(
        node_count,
        simple,
        &[
            (64, 32, 32),
            (256, 32, 128),
            (1024, 64, 256),
            (4096, 128, 1024),
            (usize::MAX, 256, 2048),
        ],
    );
    let post = tier(
        node_count,
        simple,
        &[
            (64, 32, 32),
            (256, 64, 64),
            (512, 128, 128),
            (2048, 128, 512),
            (8192, 256, 1024),
            (usize::MAX, 256, 2048),
        ],
    );
    let pseudo = if !has_pseudo_rules {
        0
    } else if node_count < 256 {
        32
    } else if simple {
        64
    } else {
        PSEUDO_CACHE_SLOTS
    };
    CacheCaps {
        share,
        equiv,
        post,
        pseudo,
    }
}

fn matched_hash(seed: u64, matched: &[(u32, u16)]) -> u64 {
    let mut hash = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    for &(idx, hops) in matched {
        hash = (hash ^ u64::from(idx)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        hash = (hash ^ u64::from(hops)).wrapping_mul(0x94D0_49BB_1331_11EB);
    }
    hash ^ (hash >> 32)
}

fn post_match_hash(
    parent_style: StyleId,
    parent_flex_grid: bool,
    inline_hash: u64,
    container_chain: u64,
    matched: &[(u32, u16)],
) -> u64 {
    let seed = u64::from(parent_style.0).rotate_left(32)
        ^ inline_hash
        ^ container_chain.rotate_left(21)
        ^ (u64::from(parent_flex_grid) << 40);
    matched_hash(seed, matched)
}

fn share_slot(key: &ShareKey) -> usize {
    let mut hash = u64::from(key.parent_equiv).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    hash ^= u64::from(key.parent_style.0).rotate_left(32);
    hash ^= u64::from(key.parent_flex_grid) << 63;
    hash = hash.rotate_left(27) ^ u64::from(key.state.0);
    hash = hash.wrapping_mul(0xBF58_476D_1CE4_E5B9) ^ key.fingerprint;
    hash ^= key.inline_hash.rotate_left(17)
        ^ key.lang_hash.rotate_left(11)
        ^ key.attr_hash.rotate_left(41);
    hash = hash.wrapping_mul(0x94D0_49BB_1331_11EB);
    hash ^= (u64::from(key.pos_bits) << 56) ^ key.container_chain.rotate_left(13);
    (hash ^ (hash >> 32)) as usize
}

fn inline_style_scan<D: DomView>(dom: &D, node: NodeId) -> (u64, bool) {
    let Some(text) = dom.inline_style(node) else {
        return (0, false);
    };
    (hash_optional_text(Some(text)), contains_sibling_func(text))
}

/// Whether a declaration text calls sibling-index() or sibling-count().
fn contains_sibling_func(text: &str) -> bool {
    const INDEX: &[u8] = b"sibling-index(";
    const COUNT: &[u8] = b"sibling-count(";
    text.as_bytes()
        .windows(INDEX.len())
        .any(|window| window.eq_ignore_ascii_case(INDEX) || window.eq_ignore_ascii_case(COUNT))
}

/// Whether any rule declaration in the index may call sibling-index() or sibling-count().
fn index_uses_sibling_values(index: &RuleIndex) -> bool {
    contains_sibling_func(&index.lazy_decl_arena) || contains_sibling_func(&index.decl_arena)
}

fn hash_optional_text(value: Option<&str>) -> u64 {
    let Some(value) = value else {
        return 0;
    };
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in value.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01B3);
    }
    // Keep present-value hashes nonzero so absent values never collide.
    hash.max(1)
}

fn parse_inline_decls(
    style_text: &str,
    limits: &StyleLimits,
    custom: &mut CustomNameSink<'_>,
) -> Vec<IndexedDecl> {
    let raw = parse_declaration_list(style_text, limits);
    let mut decls = Vec::new();
    let mut scratch = Vec::new();
    for decl in &raw {
        let name = decl.name_span.slice(style_text);
        let value = decl.value_span.slice(style_text);
        expand_raw_decl_into(
            name,
            value,
            decl.important,
            limits,
            &mut scratch,
            &mut decls,
            custom,
        );
    }
    decls
}

/// Unique inline style texts kept in the per-pass parse cache.
const INLINE_CACHE_SLOTS: usize = 128;
/// Byte cap on inline style text kept in the shared declaration arena.
const INLINE_ARENA_CAP: usize = 64 * 1024;

/// Parses and caches an inline style; the flag marks a parse that must be rolled back.
fn inline_decls<'c>(
    style_text: &str,
    limits: &StyleLimits,
    cache: &'c mut FxHashMap<String, Vec<IndexedDecl>>,
    overflow: &'c mut Vec<IndexedDecl>,
    names: &mut Vec<TextSpan>,
    arena: &mut String,
    base: u32,
) -> (&'c [IndexedDecl], bool) {
    if !cache.contains_key(style_text) {
        let mut custom = CustomNameSink::new(names, base, arena);
        let decls = parse_inline_decls(style_text, limits, &mut custom);
        let full = cache.len() >= INLINE_CACHE_SLOTS
            || style_text.len() > INLINE_ARENA_CAP
            || arena.len() > INLINE_ARENA_CAP;
        if full {
            *overflow = decls;
            return (overflow.as_slice(), true);
        }
        cache.insert(style_text.to_owned(), decls);
    }
    (cache.get(style_text).map_or(&[], Vec::as_slice), false)
}

#[inline(never)]
fn apply_shared_pseudos(
    styles: &mut DocumentStyles,
    node: NodeId,
    entry: &ShareEntry,
    is_restyle: bool,
) {
    if entry.before.is_none()
        && entry.after.is_none()
        && entry.marker.is_none()
        && styles.pseudo_styles.is_empty()
    {
        return;
    }
    let pseudos = [
        (PseudoElement::Before, entry.before),
        (PseudoElement::After, entry.after),
        (PseudoElement::Marker, entry.marker),
    ];
    for (pseudo, style) in pseudos {
        let key = (node.as_usize() as u32, pseudo);
        match style {
            Some(id) => {
                styles.pseudo_styles.insert(key, id);
            }
            None => drop_pseudo_style(styles, node, pseudo, is_restyle),
        }
    }
}

/// Removes a pseudo style left over from an earlier pass when a restyle no longer matches it.
#[inline]
fn drop_pseudo_style(
    styles: &mut DocumentStyles,
    node: NodeId,
    pseudo: PseudoElement,
    is_restyle: bool,
) {
    if is_restyle {
        styles
            .pseudo_styles
            .remove(&(node.as_usize() as u32, pseudo));
    }
}

fn simple_key(origin: Origin, important: bool, order: u32) -> CascadeKey {
    CascadeKey::new(origin, important, 0, 0, Specificity::ZERO, order)
}

fn push_winner(out: &mut Vec<WinnerEntry>, key: CascadeKey, src: u32, decl: &IndexedDecl) {
    out.push(WinnerEntry {
        key,
        compiled: decl.compiled,
        src,
        property: decl.property,
    });
}

fn rule_passes_presence_with(
    rule: &IndexedRule,
    node_state: ElementState,
    doc_state_mask: ElementState,
    doc_bloom: Option<AncestorFilter>,
) -> bool {
    if (node_state.0 & rule.requires_state.0) != rule.requires_state.0 {
        return false;
    }
    let required = rule.selector.required_states;
    if (doc_state_mask.0 & required.0) != required.0 {
        return false;
    }
    doc_bloom.is_none_or(|bloom| bloom.matches_mask(rule.selector.doc_bloom_mask))
}

struct BucketQuery<'a, D: DomView> {
    dom: &'a D,
    atoms: &'a AtomTable,
    buckets: &'a RuleBuckets,
    node: NodeId,
    filter: AncestorFilter,
    is_root: bool,
}

const UNCACHED_BUCKET_RANGE: (u32, u32) = (u32::MAX, 0);

/// Which rule bucket a cached lookup reads.
#[derive(Clone, Copy)]
enum BucketKind {
    Tag,
    Class,
}

/// Resolves one tag or class bucket range from its name.
fn lookup_bucket(
    buckets: &RuleBuckets,
    atoms: &AtomTable,
    name: Option<&str>,
    kind: BucketKind,
) -> (u32, u32) {
    let Some(name) = name else {
        return (0, 0);
    };
    match kind {
        BucketKind::Tag => with_ascii_lower(name, |lower| buckets.tag_range_for(atoms, lower)),
        BucketKind::Class => buckets.class_range_for(atoms, name),
    }
}

/// Cached bucket slice for one atom; non-generic so it is emitted once.
#[inline(never)]
fn cached_bucket<'a>(
    cache: &mut Vec<(u32, u32)>,
    buckets: &'a RuleBuckets,
    atoms: &AtomTable,
    atom: AtomId,
    name: Option<&str>,
    kind: BucketKind,
) -> &'a [u32] {
    let index = atom.as_u32() as usize;
    if cache.len() <= index {
        cache.resize(index + 1, UNCACHED_BUCKET_RANGE);
    }
    let Some(slot) = cache.get_mut(index) else {
        return bucket_slice(buckets, lookup_bucket(buckets, atoms, name, kind));
    };
    if *slot == UNCACHED_BUCKET_RANGE {
        *slot = lookup_bucket(buckets, atoms, name, kind);
    }
    bucket_slice(buckets, *slot)
}

fn bucket_slice(buckets: &RuleBuckets, range: (u32, u32)) -> &[u32] {
    let start = range.0 as usize;
    let end = range.1 as usize;
    buckets.bucket_rules.get(start..end).unwrap_or(&[])
}

fn extend_tag_fallback<D: DomView>(
    dom: &D,
    node: NodeId,
    atoms: &AtomTable,
    buckets: &RuleBuckets,
    tag_buf: &mut String,
    out: &mut Candidates,
) {
    let Some(tag) = dom.tag_name(node) else {
        return;
    };
    extend_tag_bucket(out, buckets, atoms, tag, tag_buf);
}

/// Extends `out` with a tag bucket, lowercasing into `tag_buf` only when needed.
#[inline(never)]
fn extend_tag_bucket(
    out: &mut Candidates,
    buckets: &RuleBuckets,
    atoms: &AtomTable,
    tag: &str,
    tag_buf: &mut String,
) {
    let lower = if tag.bytes().any(|b| b.is_ascii_uppercase()) {
        tag_buf.clear();
        tag_buf.push_str(tag);
        tag_buf.make_ascii_lowercase();
        tag_buf.as_str()
    } else {
        tag
    };
    extend_bucket(out, buckets.rules_for_tag(atoms, lower));
}

fn collect_tag_candidates<D: DomView>(
    dom: &D,
    node: NodeId,
    atoms: &AtomTable,
    buckets: &RuleBuckets,
    tag_buf: &mut String,
    out: &mut Candidates,
    cache: Option<&mut Vec<(u32, u32)>>,
) {
    let Some(cache) = cache else {
        extend_tag_fallback(dom, node, atoms, buckets, tag_buf, out);
        return;
    };
    let Some(atom) = dom.tag_atom(node) else {
        extend_tag_fallback(dom, node, atoms, buckets, tag_buf, out);
        return;
    };
    let name = dom.tag_name(node);
    extend_bucket(
        out,
        cached_bucket(cache, buckets, atoms, atom, name, BucketKind::Tag),
    );
}

fn collect_class_candidates<D: DomView>(
    dom: &D,
    node: NodeId,
    atoms: &AtomTable,
    buckets: &RuleBuckets,
    out: &mut Candidates,
    seen: &mut SeenBuckets<'_>,
    cache: Option<&mut Vec<(u32, u32)>>,
) {
    if let Some(cache) = cache {
        let handled = dom.for_each_class_atom(node, &mut |atom, class| {
            let slice = cached_bucket(cache, buckets, atoms, atom, Some(class), BucketKind::Class);
            seen.add(out, slice);
        });
        if handled {
            return;
        }
    }
    dom.for_each_class(node, &mut |class| {
        seen.add(out, buckets.rules_for_class(atoms, class));
    });
}

#[inline(never)]
fn gather_bucket_candidates<D: DomView>(
    query: &BucketQuery<'_, D>,
    out: &mut Candidates,
    tag_buf: &mut String,
    seen_epoch: &mut Vec<u32>,
    seen_gen: &mut u32,
    tag_cache: Option<&mut Vec<(u32, u32)>>,
    class_cache: Option<&mut Vec<(u32, u32)>>,
) {
    let dom = query.dom;
    let atoms = query.atoms;
    let buckets = query.buckets;
    let node = query.node;
    let filter = query.filter;
    *seen_gen = (*seen_gen).wrapping_add(1);
    if *seen_gen == 0 {
        seen_epoch.fill(0);
        *seen_gen = 1;
    }
    let bucket_base = buckets.bucket_rules.as_ptr() as usize;
    let mut seen = SeenBuckets::new(seen_epoch, *seen_gen, bucket_base);
    if query.is_root {
        extend_bucket(out, &buckets.root_rules);
    }
    if !buckets.tag_ranges.is_empty() {
        collect_tag_candidates(dom, node, atoms, buckets, tag_buf, out, tag_cache);
    }
    if !buckets.id_ranges.is_empty() {
        if let Some(id) = dom.id_str(node) {
            extend_bucket(out, buckets.rules_for_id(atoms, id));
        }
    }
    if !buckets.class_ranges.is_empty() {
        collect_class_candidates(dom, node, atoms, buckets, out, &mut seen, class_cache);
    }
    if !buckets.attr_ranges.is_empty() || !buckets.by_attr.is_empty() {
        extend_attr_candidates(dom, node, atoms, buckets, &mut seen, out);
    }
    extend_bucket(out, buckets.universal_rules());
    for &(idx, mask) in buckets.universal_anc_rules() {
        if filter.matches_mask(mask) {
            out.push(idx);
        }
    }
    if seen.overflow {
        shell_sort(out);
        out.dedup();
    }
}

/// Adds attribute buckets; attribute selectors are rare, so this stays off the hot frame.
#[cold]
#[inline(never)]
fn extend_attr_candidates<D: DomView>(
    dom: &D,
    node: NodeId,
    atoms: &AtomTable,
    buckets: &RuleBuckets,
    seen: &mut SeenBuckets<'_>,
    out: &mut Candidates,
) {
    let used_attr_buckets = dom.for_each_attr_name(node, |attr| {
        with_ascii_lower(attr, |lower| {
            seen.add(out, buckets.rules_for_attr(atoms, lower));
        });
    });
    if !used_attr_buckets {
        extend_bucket(out, &buckets.by_attr);
    }
}

const SEEN_BUCKET_LIMIT: usize = 8;

/// Bucket slices already added for one element, so a repeated class token adds one bucket once.
struct SeenBuckets<'a> {
    ptrs: [usize; SEEN_BUCKET_LIMIT],
    len: usize,
    overflow: bool,
    epoch: &'a mut Vec<u32>,
    gen: u32,
    base: usize,
}

impl<'a> SeenBuckets<'a> {
    fn new(epoch: &'a mut Vec<u32>, gen: u32, base: usize) -> Self {
        Self {
            ptrs: [0; SEEN_BUCKET_LIMIT],
            len: 0,
            overflow: false,
            epoch,
            gen,
            base,
        }
    }

    fn mark(&mut self, key: usize) -> bool {
        if key < self.base {
            return true;
        }
        let offset = key - self.base;
        if !offset.is_multiple_of(std::mem::size_of::<u32>()) {
            return true;
        }
        let idx = offset / std::mem::size_of::<u32>();
        if idx >= self.epoch.len() {
            self.epoch.resize(idx + 1, 0);
        }
        if self.epoch.get(idx) == Some(&self.gen) {
            return false;
        }
        if let Some(slot) = self.epoch.get_mut(idx) {
            *slot = self.gen;
        }
        true
    }

    /// Appends a bucket once; past the fixed table the epoch array keeps it deduplicated.
    fn add(&mut self, out: &mut Candidates, bucket: &[u32]) {
        if bucket.is_empty() {
            return;
        }
        let key = bucket.as_ptr() as usize;
        if self.overflow {
            if self.mark(key) {
                out.extend_from_slice(bucket);
            }
            return;
        }
        for &known in self.ptrs.iter().take(self.len) {
            if known == key {
                return;
            }
        }
        if let Some(slot) = self.ptrs.get_mut(self.len) {
            *slot = key;
            self.len += 1;
            out.extend_from_slice(bucket);
            return;
        }
        self.overflow = true;
        let ptrs = self.ptrs;
        for known in ptrs {
            self.mark(known);
        }
        self.mark(key);
        out.extend_from_slice(bucket);
    }
}

/// Compact in-place shellsort avoiding std pdqsort monomorphization bloat in wasm.
#[inline(never)]
fn shell_sort<T: Ord + Copy>(slice: &mut [T]) {
    const GAPS: [usize; 8] = [701, 301, 132, 57, 23, 10, 4, 1];
    let len = slice.len();
    for &gap in &GAPS {
        if gap >= len {
            continue;
        }
        for i in gap..len {
            let val = slice[i];
            let mut j = i;
            while j >= gap && slice[j - gap] > val {
                slice[j] = slice[j - gap];
                j -= gap;
            }
            slice[j] = val;
        }
    }
}

/// Canonical matched order: ascending rule index with duplicates removed, so the post-match
/// cache key and the winner order do not depend on the bucket visit order.
fn canonical_matched(matched: &mut SmallVec<[(u32, u16); 16]>) {
    if !matched.is_sorted_by_key(|entry| entry.0) {
        shell_sort(matched);
    }
    matched.dedup_by_key(|entry| entry.0);
}

fn extend_bucket(out: &mut Candidates, bucket: &[u32]) {
    if bucket.is_empty() {
        return;
    }
    out.extend_from_slice(bucket);
}

/// One-based element sibling index of `node` and the parent's element child count.
fn sibling_index_and_count<D: DomView>(dom: &D, node: NodeId) -> (u32, u32) {
    let (mut before, mut after) = (0u32, 0u32);
    let mut cur = dom.prev_sibling(node);
    while let Some(prev) = cur {
        if dom.is_element(prev) {
            before = before.saturating_add(1);
        }
        cur = dom.prev_sibling(prev);
    }
    let mut cur = dom.next_sibling(node);
    while let Some(next) = cur {
        if dom.is_element(next) {
            after = after.saturating_add(1);
        }
        cur = dom.next_sibling(next);
    }
    let index = before.saturating_add(1);
    (index, index.saturating_add(after))
}

/// Counts element children starting at `first_child`, in one pass.
fn count_element_siblings<D: DomView>(dom: &D, first_child: NodeId) -> u32 {
    let mut count = 0u32;
    let mut current = Some(first_child);
    while let Some(node) = current {
        if dom.is_element(node) {
            count = count.saturating_add(1);
        }
        current = dom.next_sibling(node);
    }
    count
}

fn has_element_sibling<D: DomView>(dom: &D, node: NodeId, forward: bool) -> bool {
    let step = |current| {
        if forward {
            dom.next_sibling(current)
        } else {
            dom.prev_sibling(current)
        }
    };
    let mut current = step(node);
    while let Some(sibling) = current {
        if dom.is_element(sibling) {
            return true;
        }
        current = step(sibling);
    }
    false
}

fn matches_scope_list<D: DomView>(
    dom: &D,
    node: NodeId,
    list: &SelectorList,
    filter: AncestorFilter,
    scope_root: Option<NodeId>,
) -> bool {
    let plain = list
        .selectors
        .iter()
        .all(|selector| !selector.flags.has_attrs);
    let ctx = MatchContext {
        scope_root,
        ancestor_filter: plain.then_some(filter),
        ..MatchContext::default()
    };
    matches_selector_list(dom, node, list, &ctx).is_some()
}

fn selectors_use_scope(selectors: &[CompiledSelector]) -> bool {
    selectors
        .iter()
        .any(|selector| ops_use_scope(&selector.ops))
}

fn ops_use_scope(ops: &[SelectorOp]) -> bool {
    ops.iter().any(|op| match op {
        SelectorOp::Pseudo(PseudoClass::Scope) | SelectorOp::Anchor => true,
        SelectorOp::Is(list) | SelectorOp::Not(list) | SelectorOp::Has(list) => {
            selectors_use_scope(list)
        }
        SelectorOp::Pseudo(PseudoClass::Host(Some(list)))
        | SelectorOp::Pseudo(PseudoClass::HostContext(list)) => selectors_use_scope(list),
        SelectorOp::Pseudo(PseudoClass::Nth(nth)) => nth
            .of
            .as_deref()
            .is_some_and(|list| selectors_use_scope(list)),
        _ => false,
    })
}

fn push_ancestor_keys<D: DomView>(
    dom: &D,
    node: NodeId,
    filter: &mut AncestorFilter,
    lower: &mut String,
) {
    if let Some(tag) = dom.tag_name(node) {
        if tag.bytes().any(|b| b.is_ascii_uppercase()) {
            lower.clear();
            lower.push_str(tag);
            lower.make_ascii_lowercase();
            filter.push_str(lower);
        } else {
            filter.push_str(tag);
        }
    }
    if let Some(id) = dom.id_str(node) {
        filter.push_str(id);
    }
    dom.for_each_class(node, &mut |class| filter.push_str(class));
}

fn is_ancestor_class(index: &RuleIndex, class: &str) -> bool {
    index
        .atoms
        .get(class)
        .is_some_and(|atom| index.ancestor_classes.contains(&atom))
}

/// Appends the class tokens a sharing check compares; `index` limits them to ancestor classes.
fn fill_classes_filtered<D: DomView>(
    dom: &D,
    node: NodeId,
    buf: &mut String,
    index: Option<&RuleIndex>,
) {
    buf.clear();
    dom.for_each_class(node, &mut |class| {
        if index.is_some_and(|index| !is_ancestor_class(index, class)) {
            return;
        }
        buf.push_str(class);
        buf.push('\0');
    });
}

fn same_classes_filtered<D: DomView>(
    dom: &D,
    a: NodeId,
    b: NodeId,
    buf_a: &mut String,
    buf_b: &mut String,
    index: Option<&RuleIndex>,
) -> bool {
    fill_classes_filtered(dom, a, buf_a, index);
    fill_classes_filtered(dom, b, buf_b, index);
    buf_a == buf_b
}

fn attrs_match_one_way<D: DomView>(
    dom: &D,
    index: &RuleIndex,
    from: NodeId,
    other: NodeId,
) -> bool {
    let mut same = true;
    dom.for_each_attr_name(from, |name| {
        if !same {
            return;
        }
        let Some(tests) = index.attr_tests_for_name(name) else {
            return;
        };
        let (value, other) = (dom.attr_value(from, name), dom.attr_value(other, name));
        let passes = |value: Option<&str>, idx| value.is_some_and(|v| index.eval_attr_pred(idx, v));
        let same_tests = |&idx: &u32| passes(value, idx) == passes(other, idx);
        same = value == other || (!tests.by_value && tests.preds.iter().all(same_tests));
    });
    same
}

fn same_referenced_attrs<D: DomView>(dom: &D, index: &RuleIndex, a: NodeId, b: NodeId) -> bool {
    attrs_match_one_way(dom, index, a, b) && attrs_match_one_way(dom, index, b, a)
}

fn is_table_element<D: DomView>(dom: &D, node: NodeId) -> bool {
    dom.tag_name(node)
        .is_some_and(|tag| tag.eq_ignore_ascii_case("table"))
}

const ATTR_MEMO_SLOTS: usize = 256;

/// Attributes with fewer tests are cheaper to test than to look up.
const ATTR_MEMO_MIN_TESTS: usize = 4;

#[derive(Clone, Copy)]
struct AttrMemoEntry<'a> {
    tests: &'a AttrTests,
    value: &'a str,
    key: u64,
}

/// Remembers which tests an attribute value passes, because elements repeat class texts.
#[derive(Default)]
struct AttrMemo<'a> {
    slots: Vec<Option<AttrMemoEntry<'a>>>,
}

impl<'a> AttrMemo<'a> {
    fn key_for(&mut self, index: &RuleIndex, tests: &'a AttrTests, value: &'a str) -> u64 {
        if tests.preds.len() < ATTR_MEMO_MIN_TESTS {
            return attr_tests_key(index, tests, value);
        }
        if self.slots.is_empty() {
            self.slots.resize(ATTR_MEMO_SLOTS, None);
        }
        let mut hash = FNV_START;
        fold_bytes(&mut hash, value.as_bytes());
        let slot = (hash ^ (hash >> 32)) as usize % ATTR_MEMO_SLOTS;
        if let Some(entry) = self.slots[slot] {
            if std::ptr::eq(entry.tests, tests) && entry.value == value {
                return entry.key;
            }
        }
        let key = attr_tests_key(index, tests, value);
        self.slots[slot] = Some(AttrMemoEntry { tests, value, key });
        key
    }
}

/// Key of the tests that `value` passes: a mask, or a set hash if the page has too many.
fn attr_tests_key(index: &RuleIndex, tests: &AttrTests, value: &str) -> u64 {
    let mut key = 0u64;
    for &idx in &tests.preds {
        if !index.eval_attr_pred(idx, value) {
            continue;
        }
        if index.attr_key_hashed {
            mix_attr_hash(&mut key, attr_test_hash(idx));
        } else {
            key |= 1u64 << idx;
        }
    }
    key
}

/// Joins the keys of two attributes. A hash of tests must stay nonzero, a mask has no spare bit.
fn join_attr_keys(index: &RuleIndex, key: u64, other: u64) -> u64 {
    if index.attr_key_hashed && other != 0 {
        return (key ^ other) | 1;
    }
    key | other
}

fn is_cell_tag(tag: &str) -> bool {
    tag.eq_ignore_ascii_case("td") || tag.eq_ignore_ascii_case("th")
}

#[inline(never)]
fn scan_node_attrs<'a, D: DomView>(
    memo: &mut AttrMemo<'a>,
    dom: &'a D,
    index: &'a RuleIndex,
    node: NodeId,
    table_has_cellpadding: bool,
    is_table: bool,
) -> NodeAttrScan {
    let fast = index.attr_predicates.is_empty() && index.structural_attrs.is_empty();
    if fast {
        let cell_hint = table_has_cellpadding && dom.tag_name(node).is_some_and(is_cell_tag);
        let has_hints = cell_hint || dom.has_any_attr_matching(node, is_presentational_hint_attr);
        let has_cellpadding = is_table && dom.attr_value(node, "cellpadding").is_some();
        let (inline_hash, has_sibling) = inline_style_scan(dom, node);
        return NodeAttrScan {
            inline_hash,
            attr_key: Some(0),
            has_hints,
            has_cellpadding,
            has_sibling,
        };
    }
    scan_node_attrs_slow(memo, dom, index, node, table_has_cellpadding, is_table)
}

/// Attributes with selectors or sharing tests; cold, most pages have neither.
#[cold]
#[inline(never)]
fn scan_node_attrs_slow<'a, D: DomView>(
    memo: &mut AttrMemo<'a>,
    dom: &'a D,
    index: &'a RuleIndex,
    node: NodeId,
    table_has_cellpadding: bool,
    _is_table: bool,
) -> NodeAttrScan {
    let is_cell = dom.tag_name(node).is_some_and(is_cell_tag);
    let mut has_hints = is_cell && table_has_cellpadding;
    let mut has_cellpadding = false;
    let mut has_style = false;
    let mut key = 0u64;
    let mut rejected = false;
    let supported = dom.for_each_attr_name(node, |name| {
        has_hints |= is_presentational_hint_attr(name);
        has_cellpadding |= name.eq_ignore_ascii_case("cellpadding");
        if name.eq_ignore_ascii_case("style") {
            has_style = true;
        }
        if rejected {
            return;
        }
        if index.is_structural_attr_for(name) {
            rejected = true;
            return;
        }
        let Some(tests) = index.attr_tests_for_name(name) else {
            return;
        };
        let actual = dom.attr_value(node, name).unwrap_or("");
        if tests.by_value {
            mix_attr_hash(&mut key, fnv_pair(name, actual));
            return;
        }
        key = join_attr_keys(index, key, memo.key_for(index, tests, actual));
    });
    if !supported {
        let referenced = |attr: &str| {
            index.is_referenced_attr_for_sharing(attr) || index.is_structural_attr_for(attr)
        };
        let attr_key = (!dom.has_any_attr_matching(node, referenced)).then_some(0);
        let (inline_hash, has_sibling) = inline_style_scan(dom, node);
        return NodeAttrScan {
            inline_hash,
            attr_key,
            has_hints: true,
            has_cellpadding: dom.attr_value(node, "cellpadding").is_some(),
            has_sibling,
        };
    }
    let (inline_hash, has_sibling) = if has_style {
        let style = dom.attr_value(node, "style");
        (
            hash_optional_text(style),
            style.is_some_and(contains_sibling_func),
        )
    } else {
        (0, false)
    };
    let attr_key = (!rejected).then_some(key);
    NodeAttrScan {
        inline_hash,
        attr_key,
        has_hints,
        has_cellpadding,
        has_sibling,
    }
}

/// Adds one element of a set. The low bit keeps the hash of a set that is not empty nonzero.
fn mix_attr_hash(acc: &mut u64, elem: u64) {
    *acc = (*acc ^ elem.rotate_left((elem & 63) as u32)) | 1;
}

const FNV_START: u64 = 0xcbf2_9ce4_8422_2325;

fn attr_test_hash(idx: u32) -> u64 {
    let mut hash = FNV_START;
    fold_bytes(&mut hash, &idx.to_le_bytes());
    hash
}

fn fnv_str_lower(name: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in name.bytes() {
        hash ^= u64::from(byte.to_ascii_lowercase());
        hash = hash.wrapping_mul(0x0000_0100_0000_01B3);
    }
    hash
}

fn fnv_pair(name: &str, value: &str) -> u64 {
    let mut hash = fnv_str_lower(name);
    fold_bytes(&mut hash, b"\xff");
    fold_bytes(&mut hash, value.as_bytes());
    hash
}

fn fold_bytes(hash: &mut u64, bytes: &[u8]) {
    for &byte in bytes {
        *hash ^= u64::from(byte);
        *hash = (*hash).wrapping_mul(0x0000_0100_0000_01B3);
    }
}

#[cfg(test)]
mod restyle_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::computed::{
        ComputedBox, Direction, DisplayMode, GenericFamily, LengthPct, LengthPctAuto, Rgba8,
        TextAlign,
    };
    use crate::dom::{DefaultFontMetrics, DefaultMediaEnv, NamespaceId, TestDom};

    fn element(dom: &mut TestDom, parent: NodeId, tag: &str, attrs: &[(&str, &str)]) -> NodeId {
        let node = dom.create_element(tag);
        for (name, value) in attrs {
            dom.set_attr(node, name, value);
        }
        dom.append_child(parent, node);
        node
    }

    fn resolve(dom: &TestDom, ua: &str, sheets: &[&str]) -> DocumentStyles {
        let config = SandConfig {
            ua_stylesheet: ua.to_owned(),
            ..SandConfig::default()
        };
        let media = DefaultMediaEnv::default();
        resolve_document(dom, &media, &DefaultFontMetrics, &config, sheets)
    }

    fn computed(styles: &DocumentStyles, node: NodeId) -> ComputedBox {
        *styles.pool.get(styles.style_for(node.as_usize()))
    }

    fn color_of(styles: &DocumentStyles, node: NodeId) -> Rgba8 {
        let boxed = computed(styles, node);
        styles.pool.paint(boxed.paint).color
    }

    #[test]
    fn attributes_share_by_the_tests_they_pass() {
        let mut css = String::from("[class^=\"x-\"] b { color: red } ");
        for i in 0..80 {
            css.push_str(&format!("[data-k=\"{i}\"] {{ color: red }} "));
        }
        let index = index_of(&css);
        assert!(index.attr_key_hashed);
        let mut dom = TestDom::new();
        let root = dom.root();
        let mut key = |attrs: &[(&str, &str)]| {
            let node = element(&mut dom, root, "p", attrs);
            let mut memo = AttrMemo::default();
            let scan = scan_node_attrs(&mut memo, &dom, &index, node, false, false);
            let first = scan.attr_key.expect("no structural attributes");
            let again = scan_node_attrs(&mut memo, &dom, &index, node, false, false);
            assert_eq!(again.attr_key, Some(first));
            (node, first)
        };
        let (plain, plain_key) = key(&[("class", "one")]);
        let (other, other_key) = key(&[("class", "two"), ("data-k", "none")]);
        let (icon, icon_key) = key(&[("class", "x-icon")]);
        let (menu, menu_key) = key(&[("class", "x-menu")]);
        assert_eq!((plain_key, other_key), (0, 0));
        assert_eq!(icon_key, menu_key);
        assert_ne!(icon_key, 0);
        assert!(same_referenced_attrs(&dom, &index, plain, other));
        assert!(same_referenced_attrs(&dom, &index, icon, menu));
        assert!(!same_referenced_attrs(&dom, &index, icon, plain));
        assert!(!same_referenced_attrs(&dom, &index, plain, icon));
    }

    fn index_of(css: &str) -> RuleIndex {
        let media = DefaultMediaEnv::default();
        build_rule_index("", &[css], &media, &StyleLimits::default())
    }

    /// Attribute indices whose mixed hashes XOR to zero, so any split of them collides.
    fn xor_dependent_attrs(names: &[String]) -> Vec<usize> {
        let mut basis: Vec<(u64, u128)> = Vec::new();
        for index in 0..names.len() {
            let mut value = 0u64;
            mix_attr_hash(&mut value, attr_test_hash(index as u32));
            value &= !1;
            let mut members = 1u128 << index;
            for &(other, other_members) in &basis {
                if value ^ other < value {
                    value ^= other;
                    members ^= other_members;
                }
            }
            if value == 0 {
                return (0..names.len()).filter(|i| members >> i & 1 == 1).collect();
            }
            basis.push((value, members));
        }
        Vec::new()
    }

    #[test]
    fn colliding_overflow_attrs_do_not_share_descendant_styles() {
        let names: Vec<String> = (0..80).map(|i| format!("data-a{i}")).collect();
        let dependent = xor_dependent_attrs(&names);
        let (&lone, rest) = dependent.split_first().expect("80 values in 63 bits");
        let mut dom = TestDom::new();
        let document = dom.root();
        let root = element(&mut dom, document, "html", &[]);
        let attrs = |keep: &dyn Fn(usize) -> bool| -> Vec<(&str, &str)> {
            let kept = names.iter().enumerate().filter(|(i, _)| keep(*i));
            kept.map(|(_, name)| (name.as_str(), "")).collect()
        };
        element(&mut dom, root, "p", &attrs(&|_| true));
        let first = element(&mut dom, root, "div", &attrs(&|i| i == lone));
        let first_span = element(&mut dom, first, "span", &[]);
        let second = element(&mut dom, root, "div", &attrs(&|i| rest.contains(&i)));
        let second_span = element(&mut dom, second, "span", &[]);
        let mut css = String::new();
        for (i, name) in names.iter().enumerate() {
            let red = if i == lone { 255 } else { 0 };
            css.push_str(&format!("[{name}] span {{ color: rgb({red}, 0, 0) }} "));
        }
        let styles = resolve(&dom, "", &[&css]);
        assert_eq!(color_of(&styles, first_span), Rgba8([255, 0, 0, 255]));
        assert_eq!(color_of(&styles, second_span), Rgba8::BLACK);
    }

    #[test]
    fn origins_layers_scope_and_conditions() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let plain = element(&mut dom, root, "div", &[]);
        let inline = element(&mut dom, root, "div", &[("style", "display: grid")]);
        let styles = resolve(&dom, "div { display: block; }", &["div { display: flex; }"]);
        assert_eq!(computed(&styles, plain).display, DisplayMode::Flex);
        assert_eq!(computed(&styles, inline).display, DisplayMode::Grid);
        let styles = resolve(&dom, "", &["div { display: flex !important; }"]);
        assert_eq!(computed(&styles, inline).display, DisplayMode::Flex);
        let ua_imp = "div { display: block !important; }";
        let author_imp = "div { display: flex !important; }";
        let styles = resolve(&dom, ua_imp, &[author_imp]);
        assert_eq!(computed(&styles, plain).display, DisplayMode::Block);
        let id = element(&mut dom, root, "div", &[("id", "x"), ("class", "c")]);
        let sheets = ["div { display: block } .c { display: flex } #x { display: grid }"];
        assert_eq!(
            computed(&resolve(&dom, "", &sheets), id).display,
            DisplayMode::Grid
        );
        let sheets = ["div { display: block !important; display: flex; }"];
        assert_eq!(
            computed(&resolve(&dom, "", &sheets), id).display,
            DisplayMode::Block
        );
        let layered = "@layer base, theme; @layer base { div { display: block } } \
                       @layer theme { div { display: flex } }";
        assert_eq!(
            computed(&resolve(&dom, "", &[layered]), plain).display,
            DisplayMode::Flex
        );
        let important = "@layer base, theme; @layer base { div { display: grid !important } } \
                         @layer theme { div { display: flex !important } }";
        let styles = resolve(&dom, "", &[important]);
        assert_eq!(computed(&styles, plain).display, DisplayMode::Grid);
        let outer = element(&mut dom, root, "div", &[("class", "outer")]);
        let inner = element(&mut dom, outer, "div", &[("class", "inner")]);
        let span = element(&mut dom, inner, "span", &[]);
        let scoped = "@scope (.outer) { span { display: block } } \
                      @scope (.inner) { span { display: flex } }";
        let styles = resolve(&dom, "", &[scoped]);
        assert_eq!(computed(&styles, span).display, DisplayMode::Flex);
        let limited = "@scope (.outer) to (.inner) { span { display: grid } }";
        assert_eq!(
            computed(&resolve(&dom, "", &[limited]), span).display,
            DisplayMode::Inline
        );
        let css = "@media (min-width: 1000px) { div { display: flex } } \
                   @media (prefers-color-scheme: dark) { div { color: rgb(255, 255, 255) } } \
                   @supports (display: grid) { div { width: 10px } }";
        let styles = resolve(&dom, "", &[css]);
        assert_eq!(computed(&styles, plain).display, DisplayMode::Flex);
        assert_eq!(computed(&styles, plain).width, LengthPctAuto::Px(10.0));
        assert_eq!(color_of(&styles, plain), Rgba8::BLACK);
        let media = DefaultMediaEnv {
            width: 800.0,
            dark: true,
            ..Default::default()
        };
        let config = SandConfig::default();
        let styles = resolve_document(&dom, &media, &DefaultFontMetrics, &config, &[css]);
        assert_eq!(computed(&styles, plain).display, DisplayMode::Inline);
        assert_eq!(color_of(&styles, plain), Rgba8::WHITE);
    }

    #[test]
    fn vars_calc_and_borders() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let node = element(&mut dom, root, "div", &[]);
        let css = "div { --accent: rgb(1, 2, 3); color: var(--accent); \
                   background-color: var(--missing, rgb(0, 0, 255)); }";
        let styles = resolve(&dom, "", &[css]);
        let boxed = computed(&styles, node);
        assert_eq!(color_of(&styles, node), Rgba8::rgba(1, 2, 3, 255));
        assert_eq!(
            styles.pool.paint(boxed.paint).background_color,
            Rgba8::rgba(0, 0, 255, 255)
        );
        let cycle = "div { color: rgb(0, 0, 255); color: var(--x); \
                     --x: var(--y); --y: var(--x); }";
        assert_eq!(color_of(&resolve(&dom, "", &[cycle]), node), Rgba8::BLACK);
        let units = "div { font-size: 20px; width: calc(10px + 50%); height: 2em; \
                     margin-top: 2rem; padding-left: 10vw; }";
        let styles = resolve(&dom, "", &[units]);
        let boxed = computed(&styles, node);
        assert_eq!(
            boxed.width,
            LengthPctAuto::Calc {
                px: 10.0,
                pct: 50.0
            }
        );
        assert_eq!(boxed.height, LengthPctAuto::Px(40.0));
        assert_eq!(boxed.margin[0], LengthPctAuto::Px(32.0));
        assert_eq!(boxed.padding[3], LengthPct::Px(128.0));
        let solid = element(&mut dom, root, "div", &[("class", "solid")]);
        let none = element(&mut dom, root, "div", &[("class", "none")]);
        let mixed = element(&mut dom, root, "div", &[("class", "mixed")]);
        let border = ".solid { border-width: 5px; border-style: solid; } \
                      .none { border-width: 5px; border-style: none; } \
                      .mixed { border-width: 4px; border-style: solid none solid none; }";
        let styles = resolve(&dom, "", &[border]);
        assert_eq!(computed(&styles, solid).border_width, [5.0; 4]);
        let none_box = computed(&styles, none);
        assert_eq!(none_box.border_width, [0.0; 4]);
        assert_eq!(computed(&styles, mixed).border_width, [4.0, 0.0, 4.0, 0.0]);
    }

    #[test]
    fn rem_uses_computed_root_font_size() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let html = element(&mut dom, root, "html", &[]);
        let div = element(&mut dom, html, "div", &[]);
        let css = "html { font-size: 62.5%; } div { width: 2rem; }";
        let styles = resolve(&dom, "", &[css]);
        assert_eq!(computed(&styles, div).width, LengthPctAuto::Px(20.0));
    }

    #[test]
    fn hints_inheritance_and_logical() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let cell = element(&mut dom, root, "td", &[("width", "50%")]);
        let parent = element(&mut dom, root, "div", &[]);
        let child = element(&mut dom, parent, "span", &[]);
        let reset = element(&mut dom, parent, "span", &[("class", "reset")]);
        let css = "div { color: rgb(10, 20, 30); font-size: 20px; \
                   background-color: rgb(1, 2, 3); } \
                   .reset { font-size: initial; color: inherit; }";
        let styles = resolve(&dom, "", &[css]);
        assert_eq!(computed(&styles, cell).width, LengthPctAuto::Pct(50.0));
        let child_box = computed(&styles, child);
        assert_eq!(color_of(&styles, child), Rgba8::rgba(10, 20, 30, 255));
        assert_eq!(child_box.font_size, 20.0);
        assert_eq!(
            styles.pool.paint(child_box.paint).background_color,
            Rgba8::TRANSPARENT
        );
        assert_eq!(computed(&styles, reset).font_size, 16.0);
        let styles = resolve(&dom, "", &["td { width: 80px; }"]);
        assert_eq!(computed(&styles, cell).width, LengthPctAuto::Px(80.0));
        let ltr = element(&mut dom, root, "div", &[("class", "ltr")]);
        let rtl = element(&mut dom, root, "div", &[("class", "rtl")]);
        let logical = ".ltr { margin-inline-start: 10px; padding-inline-end: 4px; } \
                       .rtl { direction: rtl; margin-inline-start: 10px; \
                       padding-inline-end: 4px; }";
        let styles = resolve(&dom, "", &[logical]);
        let ltr_box = computed(&styles, ltr);
        assert_eq!(ltr_box.margin[3], LengthPctAuto::Px(10.0));
        let ltr_pad = ltr_box.padding[1];
        assert_eq!(ltr_pad, LengthPct::Px(4.0));
        let rtl_box = computed(&styles, rtl);
        assert_eq!(rtl_box.direction, Direction::Rtl);
        assert_eq!(rtl_box.margin[1], LengthPctAuto::Px(10.0));
        let rtl_pad = rtl_box.padding[3];
        assert_eq!(rtl_pad, LengthPct::Px(4.0));
    }

    #[test]
    fn style_sharing_and_restyle() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let parent = element(&mut dom, root, "div", &[]);
        let first = element(&mut dom, parent, "span", &[("class", "a")]);
        let second = element(&mut dom, parent, "span", &[("class", "a")]);
        let third = element(&mut dom, parent, "span", &[("class", "b")]);
        let inline = element(
            &mut dom,
            parent,
            "span",
            &[("class", "a"), ("style", "display: block")],
        );
        let css = ".a { display: flex; color: rgb(1, 2, 3); } .b { display: grid; }";
        let styles = resolve(&dom, "", &[css]);
        let shared = styles.style_for(second.as_usize());
        assert_eq!(styles.style_for(first.as_usize()), shared);
        assert_ne!(styles.style_for(third.as_usize()), shared);
        assert_eq!(computed(&styles, first).display, DisplayMode::Flex);
        assert_eq!(computed(&styles, inline).display, DisplayMode::Block);
        let structural = ".a { display: flex; } span:first-child { color: rgb(9, 9, 9); }";
        let styles = resolve(&dom, "", &[structural]);
        assert_eq!(color_of(&styles, first), Rgba8::rgba(9, 9, 9, 255));
        assert_eq!(color_of(&styles, second), Rgba8::BLACK);
        let row = element(&mut dom, root, "tr", &[]);
        let hinted = element(&mut dom, row, "td", &[("width", "50%")]);
        let plain = element(&mut dom, row, "td", &[]);
        let styles = resolve(&dom, "", &[]);
        assert_eq!(computed(&styles, hinted).width, LengthPctAuto::Pct(50.0));
        assert_eq!(computed(&styles, plain).width, LengthPctAuto::Auto);
        let container = element(&mut dom, root, "div", &[("class", "box")]);
        let a = element(&mut dom, container, "span", &[("class", "a")]);
        let b = element(&mut dom, container, "span", &[("class", "b")]);
        let sheets = [".box { color: rgb(10, 20, 30); } .a { display: flex; } \
                       .b { display: grid; } span { width: 10px; }"];
        let media = DefaultMediaEnv::default();
        let fonts = DefaultFontMetrics;
        let config = SandConfig::default();
        let mut styles = resolve_document(&dom, &media, &fonts, &config, &sheets);
        dom.set_attr(a, "class", "b");
        dom.set_attr(b, "style", "display: block");
        restyle_subtree(
            &dom,
            container,
            &mut styles,
            &media,
            &fonts,
            &config,
            &sheets,
        );
        let fresh = resolve_document(&dom, &media, &fonts, &config, &sheets);
        for index in 0..dom.node_count() {
            let left = computed(&styles, NodeId(index as u32));
            let right = computed(&fresh, NodeId(index as u32));
            assert_eq!(left.display, right.display, "node {index} display");
            assert_eq!(left.width, right.width, "node {index} width");
            let left_color = styles.pool.paint(left.paint).color;
            let right_color = fresh.pool.paint(right.paint).color;
            assert_eq!(left_color, right_color, "node {index} color");
        }
    }

    #[test]
    fn sharing_keys_separate_languages() {
        let red = Rgba8::rgba(255, 0, 0, 255);
        let mut dom = TestDom::new();
        let root = dom.root();
        let container = element(&mut dom, root, "div", &[]);
        let fr = element(&mut dom, container, "div", &[("lang", "fr")]);
        let en = element(&mut dom, container, "div", &[("lang", "en")]);
        let fr_child = element(&mut dom, fr, "p", &[]);
        let en_child = element(&mut dom, en, "p", &[]);
        let css = "div:lang(fr), p:lang(fr) { color: rgb(255, 0, 0); }";
        let styles = resolve(&dom, "", &[css]);
        assert_eq!(color_of(&styles, fr), red);
        assert_eq!(color_of(&styles, en), Rgba8::BLACK);
        assert_eq!(color_of(&styles, fr_child), red);
        assert_eq!(color_of(&styles, en_child), Rgba8::BLACK);
    }

    #[test]
    fn sharing_keys_separate_class_and_style_attributes() {
        let red = Rgba8::rgba(255, 0, 0, 255);
        let mut dom = TestDom::new();
        let root = dom.root();
        let container = element(&mut dom, root, "div", &[]);
        let empty = element(&mut dom, container, "p", &[("class", "")]);
        let absent = element(&mut dom, container, "p", &[]);
        let styles = resolve(&dom, "", &["[class] { color: rgb(255, 0, 0); }"]);
        assert_eq!(color_of(&styles, empty), red);
        assert_eq!(color_of(&styles, absent), Rgba8::BLACK);
        let mut dom = TestDom::new();
        let root = dom.root();
        let container = element(&mut dom, root, "div", &[]);
        let single = element(&mut dom, container, "p", &[("class", "a b")]);
        let double = element(&mut dom, container, "p", &[("class", "a  b")]);
        let styles = resolve(&dom, "", &["[class=\"a b\"] { color: rgb(255, 0, 0); }"]);
        assert_eq!(color_of(&styles, single), red);
        assert_eq!(color_of(&styles, double), Rgba8::BLACK);
        let mut dom = TestDom::new();
        let root = dom.root();
        let container = element(&mut dom, root, "div", &[]);
        let styled = element(&mut dom, container, "div", &[("style", "")]);
        let plain = element(&mut dom, container, "div", &[]);
        let a = element(&mut dom, styled, "span", &[]);
        let b = element(&mut dom, plain, "span", &[]);
        let styles = resolve(&dom, "", &["div[style] span { color: rgb(255, 0, 0); }"]);
        assert_eq!(color_of(&styles, a), red);
        assert_eq!(color_of(&styles, b), Rgba8::BLACK);
    }

    #[test]
    fn sharing_keys_separate_namespaces() {
        let red = Rgba8::rgba(255, 0, 0, 255);
        let mut dom = TestDom::new();
        let root = dom.root();
        let parent = element(&mut dom, root, "div", &[]);
        let html = element(&mut dom, parent, "title", &[]);
        let svg = element(&mut dom, parent, "title", &[]);
        dom.set_namespace(svg, NamespaceId::Svg);
        let ua = "@namespace url(http://www.w3.org/1999/xhtml); title { display: none; }";
        let styles = resolve(&dom, ua, &[]);
        assert_eq!(computed(&styles, html).display, DisplayMode::None);
        assert_eq!(computed(&styles, svg).display, DisplayMode::Inline);
        let mut dom = TestDom::new();
        let root = dom.root();
        let container = element(&mut dom, root, "div", &[]);
        let html_wrap = element(&mut dom, container, "div", &[]);
        let svg_wrap = element(&mut dom, container, "div", &[]);
        let html_a = element(&mut dom, html_wrap, "a", &[]);
        let svg_a = element(&mut dom, svg_wrap, "a", &[]);
        dom.set_namespace(svg_a, NamespaceId::Svg);
        let html_span = element(&mut dom, html_a, "span", &[]);
        let svg_span = element(&mut dom, svg_a, "span", &[]);
        let css =
            "@namespace s url(http://www.w3.org/2000/svg); s|a span { color: rgb(255, 0, 0); }";
        let styles = resolve(&dom, "", &[css]);
        assert_eq!(color_of(&styles, html_span), Rgba8::BLACK);
        assert_eq!(color_of(&styles, svg_span), red);
    }

    #[test]
    fn sharing_keys_separate_host_context_ancestors() {
        let red = Rgba8::rgba(255, 0, 0, 255);
        let mut dom = TestDom::new();
        let root = dom.root();
        let container = element(&mut dom, root, "div", &[]);
        let dark = element(&mut dom, container, "div", &[("class", "dark")]);
        let light = element(&mut dom, container, "div", &[("class", "light")]);
        let a = element(&mut dom, dark, "span", &[("class", "b")]);
        let b = element(&mut dom, light, "span", &[("class", "b")]);
        let css = ":host-context(.dark).b { color: rgb(255, 0, 0); }";
        let styles = resolve(&dom, "", &[css]);
        assert_eq!(color_of(&styles, a), red);
        assert_eq!(color_of(&styles, b), Rgba8::BLACK);
    }

    #[test]
    fn scope_specificity_precedes_proximity() {
        let red = Rgba8::rgba(255, 0, 0, 255);
        let blue = Rgba8::rgba(0, 0, 255, 255);
        let mut dom = TestDom::new();
        let root = dom.root();
        let card = element(&mut dom, root, "div", &[("class", "card")]);
        let inside = element(&mut dom, card, "span", &[("id", "x")]);
        let outside = element(&mut dom, root, "span", &[("id", "x")]);
        let css = "@scope (.card) { #x { color: rgb(255, 0, 0); } } \
                   span { color: rgb(0, 0, 255); }";
        let styles = resolve(&dom, "", &[css]);
        assert_eq!(color_of(&styles, inside), red);
        assert_eq!(color_of(&styles, outside), blue);
        let mut dom = TestDom::new();
        let root = dom.root();
        let card = element(&mut dom, root, "div", &[("class", "card")]);
        let child = element(&mut dom, card, "span", &[]);
        let css = "@scope (.card) { span { color: rgb(255, 0, 0); } } \
                   span { color: rgb(0, 0, 255); }";
        let styles = resolve(&dom, "", &[css]);
        assert_eq!(color_of(&styles, child), red);
    }

    #[test]
    fn scope_donut_and_scope_limit_use_active_root() {
        let red = Rgba8::rgba(255, 0, 0, 255);
        let mut dom = TestDom::new();
        let root = dom.root();
        let outer = element(&mut dom, root, "div", &[("class", "card")]);
        let p_outer = element(&mut dom, outer, "p", &[]);
        let inner = element(&mut dom, outer, "div", &[("class", "card")]);
        let p_inner = element(&mut dom, inner, "p", &[]);
        let outside = element(&mut dom, root, "p", &[]);
        let css = "@scope (.card) to (.card) { p { color: rgb(255, 0, 0); } }";
        let styles = resolve(&dom, "", &[css]);
        assert_eq!(color_of(&styles, p_outer), red);
        assert_eq!(color_of(&styles, p_inner), red);
        assert_eq!(color_of(&styles, outside), Rgba8::BLACK);
        let mut dom = TestDom::new();
        let root = dom.root();
        let card = element(&mut dom, root, "div", &[("class", "card")]);
        let stop = element(&mut dom, card, "div", &[("class", "stop")]);
        let stopped_p = element(&mut dom, stop, "p", &[]);
        let deep = element(&mut dom, card, "div", &[]);
        let deep_p = element(&mut dom, deep, "p", &[]);
        let css = "@scope (.card) to (:scope > .stop) { p { color: rgb(255, 0, 0); } }";
        let styles = resolve(&dom, "", &[css]);
        assert_eq!(color_of(&styles, stopped_p), Rgba8::BLACK);
        assert_eq!(color_of(&styles, deep_p), red);
        let mut dom = TestDom::new();
        let root = dom.root();
        let outer = element(&mut dom, root, "div", &[("class", "card")]);
        let inner = element(&mut dom, outer, "div", &[("class", "card")]);
        let stop = element(&mut dom, inner, "div", &[("class", "stop")]);
        let stopped = element(&mut dom, stop, "p", &[]);
        let styles = resolve(&dom, "", &[css]);
        assert_eq!(color_of(&styles, stopped), red);
    }

    #[test]
    fn seen_buckets_dedup_repeated_buckets_past_limit() {
        let arena: Vec<u32> = (0..10u32).flat_map(|i| [i, 100 + i]).collect();
        let buckets: Vec<&[u32]> = (0..10).map(|i| &arena[i * 2..i * 2 + 2]).collect();
        let mut out = Candidates::new();
        let mut epoch = Vec::new();
        let mut seen = SeenBuckets::new(&mut epoch, 1, arena.as_ptr() as usize);
        for &bucket in &buckets[..9] {
            seen.add(&mut out, bucket);
        }
        for _ in 0..1000 {
            seen.add(&mut out, buckets[8]);
        }
        seen.add(&mut out, buckets[9]);
        assert_eq!(out.len(), 20);
        assert!(seen.overflow);
    }

    #[test]
    fn targeted_restyle_skips_unused_class_and_unrelated_trees() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let toggle = element(&mut dom, root, "div", &[("class", "toggle")]);
        let panel = element(&mut dom, toggle, "div", &[("class", "panel")]);
        let other = element(&mut dom, root, "div", &[("class", "other")]);
        let leaf = element(&mut dom, other, "span", &[]);
        let css = ".panel { display: flex; } .open .panel { display: block; }";
        let media = DefaultMediaEnv::default();
        let fonts = DefaultFontMetrics;
        let limits = StyleLimits::default();
        let index = build_rule_index("", &[css], &media, &limits);
        let mut styles = resolve(&dom, "", &[css]);
        let leaf_style = styles.style_for(leaf.as_usize());
        assert_eq!(computed(&styles, panel).display, DisplayMode::Flex);
        let env = resolve_env(&media, &fonts);
        let unused = styles.restyle_for_class_change(&dom, &index, toggle, "unused", env, &limits);
        assert_eq!(unused, 0);
        dom.set_attr(toggle, "class", "toggle open");
        let count = styles.restyle_for_class_change(&dom, &index, toggle, "open", env, &limits);
        assert_eq!(count, 2);
        assert_eq!(computed(&styles, panel).display, DisplayMode::Block);
        assert_eq!(styles.style_for(leaf.as_usize()), leaf_style);
    }

    #[test]
    fn non_inherited_class_change_prunes_descendants() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let card = element(&mut dom, root, "div", &[("class", "card")]);
        let child = element(&mut dom, card, "div", &[("class", "child")]);
        let css = ".card.open { background-color: rgb(30, 41, 59); }";
        let media = DefaultMediaEnv::default();
        let fonts = DefaultFontMetrics;
        let limits = StyleLimits::default();
        let index = build_rule_index("", &[css], &media, &limits);
        let mut styles = resolve(&dom, "", &[css]);
        let child_style = styles.style_for(child.as_usize());
        dom.set_attr(card, "class", "card open");
        let env = resolve_env(&media, &fonts);
        let count = styles.restyle_for_class_change(&dom, &index, card, "open", env, &limits);
        assert_eq!(count, 1);
        assert_eq!(styles.style_for(child.as_usize()), child_style);
    }
    #[test]
    fn inherit_keyword_and_inline_inherit_block_pruning() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let card = element(&mut dom, root, "div", &[("class", "card")]);
        let child = element(
            &mut dom,
            card,
            "div",
            &[("style", "background-color: inherit")],
        );
        let css = ".card.open { background-color: rgb(10, 20, 30); }";
        let media = DefaultMediaEnv::default();
        let fonts = DefaultFontMetrics;
        let limits = StyleLimits::default();
        let index = build_rule_index("", &[css], &media, &limits);
        assert!(index_of(".child { background-color: inherit }").has_non_inherited_inherit_keyword);
        let mut styles = resolve(&dom, "", &[css]);
        dom.set_attr(card, "class", "card open");
        let env = resolve_env(&media, &fonts);
        let count = styles.restyle_for_class_change(&dom, &index, card, "open", env, &limits);
        assert!(count > 1);
        let paint = styles.pool.paint(computed(&styles, child).paint);
        assert_eq!(paint.background_color, Rgba8([10, 20, 30, 255]));
    }

    #[test]
    fn pass_counters_reset_between_restyles() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let node = element(&mut dom, root, "div", &[]);
        let media = DefaultMediaEnv::default();
        let fonts = DefaultFontMetrics;
        let config = SandConfig::default();
        let mut styles = resolve_document(&dom, &media, &fonts, &config, &[]);
        styles.pool.set_pass_limits(9, 10);
        let css1 = "div { --base: 1234; --x: var(--base) var(--base) }";
        restyle_subtree(&dom, root, &mut styles, &media, &fonts, &config, &[css1]);
        let Some(atom) = styles.pool.lookup_atom("--x") else {
            panic!("atom");
        };
        let value = |styles: &DocumentStyles| {
            let id = styles.style_for(node.as_usize());
            let custom = styles.pool.get(id).custom_props;
            styles.pool.get_custom_prop(custom, atom).map(str::to_owned)
        };
        assert_eq!(value(&styles).as_deref(), Some("1234 1234"));
        let css2 = "div { --base: 5678; --x: var(--base) var(--base) }";
        restyle_subtree(&dom, root, &mut styles, &media, &fonts, &config, &[css2]);
        assert_eq!(value(&styles).as_deref(), Some("5678 5678"));
    }

    #[test]
    fn pseudo_element_before_style() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let btn = element(&mut dom, root, "div", &[("class", "btn")]);
        let css = ".btn::before { content: \"hi\"; color: #ff0000; display: inline-block; }";
        let styles = resolve(&dom, "", &[css]);
        let before = styles
            .pseudo_style_for(btn.as_usize(), PseudoElement::Before)
            .unwrap();
        let boxed = *styles.pool.get(before);
        assert_eq!(boxed.display, DisplayMode::InlineBlock);
        assert_eq!(color_of(&styles, btn), Rgba8::BLACK);
        let color = styles.pool.paint(boxed.paint).color;
        assert_eq!(color, Rgba8::rgba(255, 0, 0, 255));
        let rare = styles.pool.rare_layout(boxed.rare_layout);
        assert_eq!(styles.pool.atom_text(rare.content), "\"hi\"");
        assert_ne!(styles.style_for(btn.as_usize()), before);
        assert!(styles
            .pseudo_style_for(btn.as_usize(), PseudoElement::After)
            .is_none());
    }

    #[test]
    fn registered_non_inheriting_property_uses_initial_value() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let parent = element(&mut dom, root, "div", &[("class", "parent")]);
        let child = element(&mut dom, parent, "div", &[("class", "child")]);
        let css = "@property --accent { syntax: \"<color>\"; inherits: false; \
                   initial-value: #ff0000; } \
                   .parent { --accent: #00ff00; } .child { color: var(--accent); }";
        let styles = resolve(&dom, "", &[css]);
        assert_eq!(color_of(&styles, child), Rgba8::rgba(255, 0, 0, 255));
    }

    #[test]
    fn pseudo_gating_skips_rules_without_content() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let div = element(&mut dom, root, "div", &[]);
        let styles = resolve(&dom, "", &["*, ::before, ::after { color: red; }"]);
        assert!(styles.pseudo_styles.is_empty());
        assert_eq!(color_of(&styles, div), Rgba8::rgba(255, 0, 0, 255));
    }

    #[test]
    fn container_query_uses_layout_size_of_ancestor() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let n = element(&mut dom, root, "div", &[("id", "n")]);
        let b = element(&mut dom, n, "b", &[]);
        let css = "#n { container-type: inline-size; } \
                   @container (width < 720px) { #n b { display: flex; } }";
        let styles = resolve(&dom, "", &[css]);
        assert_eq!(computed(&styles, b).display, DisplayMode::Flex);
        dom.set_container_size(n, (800.0, 0.0));
        let styles = resolve(&dom, "", &[css]);
        assert_eq!(computed(&styles, b).display, DisplayMode::Inline);
    }

    #[test]
    fn container_query_uses_nearest_ancestor_container() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let outer = element(&mut dom, root, "div", &[("class", "outer")]);
        let inner = element(&mut dom, outer, "div", &[("class", "inner")]);
        let b = element(&mut dom, inner, "b", &[]);
        dom.set_container_size(outer, (800.0, 0.0));
        dom.set_container_size(inner, (100.0, 0.0));
        let css = ".outer, .inner { container-type: inline-size; } \
                   @container (width > 700px) { .inner b { display: flex; } } \
                   @container (width < 200px) { .inner b { display: grid; } }";
        let styles = resolve(&dom, "", &[css]);
        assert_eq!(computed(&styles, b).display, DisplayMode::Grid);
    }

    #[test]
    fn named_container_query_skips_unnamed_nearer_container() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let outer = element(&mut dom, root, "div", &[("class", "outer")]);
        let inner = element(&mut dom, outer, "div", &[("class", "inner")]);
        let b = element(&mut dom, inner, "b", &[]);
        dom.set_container_size(outer, (800.0, 0.0));
        dom.set_container_size(inner, (100.0, 0.0));
        let css = ".outer { container: card / inline-size; } \
                   .inner { container-type: inline-size; } \
                   @container card (width > 700px) { .inner b { display: flex; } }";
        let styles = resolve(&dom, "", &[css]);
        assert_eq!(computed(&styles, b).display, DisplayMode::Flex);
    }

    #[test]
    fn height_query_skips_inline_size_container() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let outer = element(&mut dom, root, "div", &[("class", "outer")]);
        let inner = element(&mut dom, outer, "div", &[("class", "inner")]);
        let b = element(&mut dom, inner, "b", &[]);
        dom.set_container_size(outer, (100.0, 300.0));
        dom.set_container_size(inner, (800.0, 0.0));
        let css = ".outer { container-type: size; } \
                   .inner { container-type: inline-size; } \
                   @container (height > 200px) { .inner b { display: flex; } }";
        let styles = resolve(&dom, "", &[css]);
        assert_eq!(computed(&styles, b).display, DisplayMode::Flex);
    }

    #[test]
    fn container_query_needs_an_ancestor_container() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let bare = element(&mut dom, root, "div", &[("id", "bare")]);
        let b = element(&mut dom, bare, "b", &[]);
        let n = element(&mut dom, root, "div", &[("id", "n")]);
        let css = "#n { container-type: inline-size; } \
                   @container (width < 720px) { #bare b { display: flex; } #n { display: flex; } }";
        let styles = resolve(&dom, "", &[css]);
        assert_eq!(computed(&styles, b).display, DisplayMode::Inline);
        assert_eq!(computed(&styles, n).display, DisplayMode::Inline);
    }

    #[test]
    fn equal_subtrees_under_different_containers_do_not_share() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let first = element(&mut dom, root, "div", &[("class", "box")]);
        let item_a = element(&mut dom, first, "span", &[("class", "item")]);
        let second = element(&mut dom, root, "div", &[("class", "box")]);
        let item_b = element(&mut dom, second, "span", &[("class", "item")]);
        dom.set_container_size(first, (100.0, 0.0));
        dom.set_container_size(second, (900.0, 0.0));
        let css = ".box { container-type: inline-size; } \
                   @container (width < 500px) { .item { display: flex; } }";
        let styles = resolve(&dom, "", &[css]);
        assert_eq!(computed(&styles, item_a).display, DisplayMode::Flex);
        assert_eq!(computed(&styles, item_b).display, DisplayMode::Inline);
    }

    #[test]
    fn contents_child_blockifies_only_under_flex_or_grid() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let flex = element(&mut dom, root, "div", &[("class", "flex")]);
        let pic1 = element(&mut dom, flex, "picture", &[("class", "c")]);
        let src1 = element(&mut dom, pic1, "source", &[]);
        let inherited = element(&mut dom, pic1, "span", &[("class", "inh")]);
        let block = element(&mut dom, root, "div", &[("class", "block")]);
        let pic2 = element(&mut dom, block, "picture", &[("class", "c")]);
        let src2 = element(&mut dom, pic2, "source", &[]);
        let css = ".flex { display: flex; } .block { display: block; } \
                   .c { display: contents; } .inh { display: inherit; }";
        let styles = resolve(&dom, "", &[css]);
        assert_eq!(computed(&styles, pic1).display, DisplayMode::Contents);
        assert_eq!(computed(&styles, pic2).display, DisplayMode::Contents);
        assert_eq!(computed(&styles, src1).display, DisplayMode::Block);
        assert_eq!(computed(&styles, inherited).display, DisplayMode::Contents);
        assert_eq!(computed(&styles, src2).display, DisplayMode::Inline);
    }

    #[test]
    fn ua_namespace_rules_respect_declared_and_default_namespaces() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let html = element(&mut dom, root, "html", &[]);
        let html_title = element(&mut dom, html, "title", &[]);
        let svg = element(&mut dom, html, "svg", &[]);
        dom.set_namespace(svg, NamespaceId::Svg);
        let svg_title = element(&mut dom, svg, "title", &[]);
        dom.set_namespace(svg_title, NamespaceId::Svg);
        let math = element(&mut dom, html, "math", &[]);
        dom.set_namespace(math, NamespaceId::MathMl);
        let quoted = element(&mut dom, html, "div", &[("data-x", "*|svg")]);
        let ua = "@namespace url(http://www.w3.org/1999/xhtml); \
                  @namespace mathml url(http://www.w3.org/1998/Math/MathML); \
                  title { display: none; } *|svg { display: inline-block; } \
                  mathml|math { display: grid; }";
        let styles = resolve(&dom, ua, &[]);
        assert_eq!(computed(&styles, html_title).display, DisplayMode::None);
        assert_eq!(computed(&styles, svg_title).display, DisplayMode::Inline);
        assert_eq!(computed(&styles, svg).display, DisplayMode::InlineBlock);
        assert_eq!(computed(&styles, math).display, DisplayMode::Grid);
        let author = ["title { display: block; } [data-x=\"*|svg\"] { display: grid; }"];
        let styles = resolve(&dom, ua, &author);
        assert_eq!(computed(&styles, svg_title).display, DisplayMode::Block);
        assert_eq!(computed(&styles, quoted).display, DisplayMode::Grid);
    }

    #[test]
    fn th_internal_center_inherits_non_initial_parent_text_align() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let table = element(&mut dom, root, "table", &[]);
        let tr = element(&mut dom, table, "tr", &[("style", "text-align: left")]);
        let th = element(&mut dom, tr, "th", &[]);
        let th_var = element(
            &mut dom,
            tr,
            "th",
            &[("style", "--t: -moz-center-or-inherit; text-align: var(--t)")],
        );
        let table2 = element(&mut dom, root, "table", &[]);
        let tr2 = element(&mut dom, table2, "tr", &[]);
        let th2 = element(&mut dom, tr2, "th", &[]);
        let styles = resolve(&dom, crate::ua_defaults::DEFAULT_HTML_UA_CSS, &[]);
        assert_eq!(computed(&styles, th).text_align, TextAlign::Left);
        assert_eq!(computed(&styles, th_var).text_align, TextAlign::Left);
        assert_eq!(computed(&styles, th2).text_align, TextAlign::Center);
    }

    #[test]
    fn scope_selectors_are_relative_to_scope_root() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let scope_root = element(&mut dom, root, "div", &[("class", "m")]);
        let child = element(&mut dom, scope_root, "div", &[]);
        let outer = element(&mut dom, root, "div", &[("class", "n")]);
        let inner_root = element(&mut dom, outer, "div", &[("class", "n")]);
        let inner_child = element(&mut dom, inner_root, "div", &[]);
        let s_root = element(&mut dom, root, "div", &[("class", "s")]);
        let a_root = element(&mut dom, root, "div", &[("class", "a")]);
        let css = "@scope (.m) { div { margin-top: 1px } } \
                   @scope (.n) { div { margin-top: 2px } } \
                   @scope (.s) { :scope { margin-top: 3px } } \
                   @scope (.a) { & { margin-top: 4px } }";
        let styles = resolve(&dom, "", &[css]);
        assert_eq!(
            computed(&styles, scope_root).margin[0],
            LengthPctAuto::Px(0.0)
        );
        assert_eq!(computed(&styles, child).margin[0], LengthPctAuto::Px(1.0));
        assert_eq!(
            computed(&styles, inner_root).margin[0],
            LengthPctAuto::Px(2.0)
        );
        assert_eq!(
            computed(&styles, inner_child).margin[0],
            LengthPctAuto::Px(2.0)
        );
        assert_eq!(computed(&styles, s_root).margin[0], LengthPctAuto::Px(3.0));
        assert_eq!(computed(&styles, a_root).margin[0], LengthPctAuto::Px(4.0));
    }

    #[test]
    fn scope_limit_blocks_outer_roots_but_not_new_inner_root() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let m1 = element(&mut dom, root, "div", &[("class", "m")]);
        let stop1 = element(&mut dom, m1, "div", &[("class", "stop")]);
        let b1 = element(&mut dom, stop1, "b", &[]);
        let m2 = element(&mut dom, root, "div", &[("class", "m")]);
        let stop2 = element(&mut dom, m2, "div", &[("class", "stop")]);
        let m3 = element(&mut dom, stop2, "div", &[("class", "m")]);
        let b2 = element(&mut dom, m3, "b", &[]);
        let css = "@scope (.m) to (.stop) { b { margin-top: 1px } }";
        let styles = resolve(&dom, "", &[css]);
        assert_eq!(computed(&styles, b1).margin[0], LengthPctAuto::Px(0.0));
        assert_eq!(computed(&styles, b2).margin[0], LengthPctAuto::Px(1.0));
    }

    #[test]
    fn empty_var_substitution_is_unset_but_custom_property_stays_empty() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let parent = element(&mut dom, root, "div", &[("class", "p")]);
        let button = element(&mut dom, parent, "button", &[]);
        let custom = element(&mut dom, root, "div", &[("class", "c")]);
        let longer = element(&mut dom, root, "div", &[("class", "l")]);
        let ua = "button { font-family: sans-serif; }";
        let css = ".p { font-family: system-ui; } \
                   button { --e: ; font-family: var(--e); } \
                   .c { --e: ; --a: var(--e); background-color: rgb(1, 2, 3); \
                        background-color: var(--a, rgb(255, 0, 0)); } \
                   .l { --e: ; color: var(--e) rgb(1, 2, 3); }";
        let styles = resolve(&dom, ua, &[css]);
        assert_eq!(
            computed(&styles, button).generic_family,
            GenericFamily::SystemUi
        );
        let custom_box = computed(&styles, custom);
        assert_eq!(
            styles.pool.paint(custom_box.paint).background_color,
            Rgba8::TRANSPARENT
        );
        assert_eq!(color_of(&styles, longer), Rgba8::rgba(1, 2, 3, 255));
    }

    #[test]
    fn custom_property_names_resolve_through_decl_ids() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let wrap = element(&mut dom, root, "div", &[]);
        let styled = element(&mut dom, wrap, "p", &[]);
        let inline = element(&mut dom, wrap, "p", &[("style", "--bg: red")]);
        let css = "p { --accent: blue; --bg: green } div { p { --pad: 4px } }";
        let styles = resolve(&dom, "", &[css]);
        let pool = &styles.pool;
        let accent = pool.lookup_atom("--accent").expect("accent atom");
        let bg = pool.lookup_atom("--bg").expect("bg atom");
        let pad = pool.lookup_atom("--pad").expect("pad atom");
        let pa = computed(&styles, styled).custom_props;
        let pb = computed(&styles, inline).custom_props;
        assert_eq!(pool.get_custom_prop(pa, accent), Some("blue"));
        assert_eq!(pool.get_custom_prop(pa, bg), Some("green"));
        assert_eq!(pool.get_custom_prop(pa, pad), Some("4px"));
        assert_eq!(pool.get_custom_prop(pb, bg), Some("red"));
        assert_eq!(pool.get_custom_prop(pb, accent), Some("blue"));
        assert_eq!(pool.get_custom_prop(pb, pad), Some("4px"));
    }

    #[test]
    fn uncached_inline_styles_keep_the_decl_arena_bounded() {
        const COUNT: usize = 400;
        let mut dom = TestDom::new();
        let root = dom.root();
        let html = element(&mut dom, root, "html", &[]);
        let mut last = html;
        for i in 0..COUNT {
            let style = format!("--v{i}: {i}; color: rgb(255, 0, 0)");
            last = element(&mut dom, html, "div", &[("style", &style)]);
        }
        let media = DefaultMediaEnv::default();
        let index = index_of("");
        let limits = StyleLimits::default();
        let env = resolve_env(&media, &DefaultFontMetrics);
        let presence = scan_doc_presence(&dom);
        let mut resolver = Resolver::new_with_presence(&dom, &index, &limits, env, false, presence);
        let styles = resolver.resolve_whole_document(dom.node_count(), dom.root());
        assert_eq!(color_of(&styles, last), Rgba8([255, 0, 0, 255]));
        let atom = styles.pool.lookup_atom("--v399").expect("custom atom");
        let custom = computed(&styles, last).custom_props;
        assert_eq!(styles.pool.get_custom_prop(custom, atom), Some("399"));
        assert!(resolver.inline_cache.len() <= INLINE_CACHE_SLOTS);
        assert!(resolver.lazy_custom_names.len() <= INLINE_CACHE_SLOTS);
        assert!(resolver.decl_arena.len() <= INLINE_ARENA_CAP);
    }

    #[test]
    fn single_branch_lists_resolve_like_longer_lists() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let wrap = element(&mut dom, root, "div", &[("class", "wrap")]);
        let hit = element(&mut dom, wrap, "span", &[("class", "hit")]);
        let miss = element(&mut dom, wrap, "span", &[("class", "miss")]);
        let css = ":where(.wrap > .hit) { margin-top: 1px } \
                   span:is(.hit) { margin-right: 3px } \
                   span:not(.hit) { margin-bottom: 2px }";
        let styles = resolve(&dom, "", &[css]);
        let hit_box = computed(&styles, hit);
        assert_eq!(hit_box.margin[0], LengthPctAuto::Px(1.0));
        assert_eq!(hit_box.margin[1], LengthPctAuto::Px(3.0));
        assert_eq!(hit_box.margin[2], LengthPctAuto::Px(0.0));
        let miss_box = computed(&styles, miss);
        assert_eq!(miss_box.margin[0], LengthPctAuto::Px(0.0));
        assert_eq!(miss_box.margin[1], LengthPctAuto::Px(0.0));
        assert_eq!(miss_box.margin[2], LengthPctAuto::Px(2.0));
    }

    #[test]
    fn canonical_matched_sorts_and_dedups_rule_indexes() {
        let mixed_items = [(7u32, 0u16), (2, 1), (7, 0), (5, 2)];
        let mut mixed: SmallVec<[(u32, u16); 16]> = mixed_items.into_iter().collect();
        canonical_matched(&mut mixed);
        assert_eq!(mixed.as_slice(), &[(2u32, 1u16), (5, 2), (7, 0)][..]);
        let ascending_items = [(1u32, 0u16), (1, 0), (3, 2)];
        let mut ascending: SmallVec<[(u32, u16); 16]> = ascending_items.into_iter().collect();
        canonical_matched(&mut ascending);
        assert_eq!(ascending.as_slice(), &[(1u32, 0u16), (3, 2)][..]);
        let mut empty: SmallVec<[(u32, u16); 16]> = SmallVec::new();
        canonical_matched(&mut empty);
        assert!(empty.is_empty());
    }

    #[test]
    fn equal_specificity_rules_resolve_to_the_last_rule_across_buckets() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let el = element(&mut dom, root, "div", &[("id", "i"), ("class", "c b a")]);
        let css = "* { margin-top: 1px; } \
                   div { margin-top: 2px; } \
                   .a { margin-top: 3px; } \
                   #i { margin-top: 4px; } \
                   .b { margin-top: 5px; } \
                   .c { margin-top: 6px; } \
                   * { padding-top: 1px; } \
                   div { padding-top: 2px; } \
                   .a { padding-top: 3px; } \
                   .b { padding-top: 4px; } \
                   .c { padding-top: 5px; }";
        let styles = resolve(&dom, "", &[css]);
        let boxed = computed(&styles, el);
        assert_eq!(boxed.margin[0], LengthPctAuto::Px(4.0));
        let padding = boxed.padding;
        assert_eq!(padding[0], LengthPct::Px(5.0));
    }

    #[test]
    fn repeated_class_tokens_match_each_rule_once() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let plain = element(&mut dom, root, "div", &[("class", "a b")]);
        let repeated = element(&mut dom, root, "div", &[("class", "a b a b a b a b")]);
        let tokens = format!("a b {}", "a b ".repeat(64));
        let long = element(&mut dom, root, "div", &[("class", tokens.trim())]);
        let css = ".a { color: #ff0000; } \
                   .b { color: #00ff00; } \
                   :is(.a, .b) { margin-top: 7px; }";
        let styles = resolve(&dom, "", &[css]);
        for node in [plain, repeated, long] {
            assert_eq!(color_of(&styles, node), Rgba8::rgba(0, 255, 0, 255));
            assert_eq!(computed(&styles, node).margin[0], LengthPctAuto::Px(7.0));
        }
    }

    #[test]
    fn many_distinct_class_buckets_still_dedup_candidates() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let names: Vec<String> = (0..12).map(|i| format!("c{i}")).collect();
        let tokens = format!("{} c0 c1", names.join(" "));
        let el = element(&mut dom, root, "div", &[("class", tokens.as_str())]);
        let css = names
            .iter()
            .enumerate()
            .map(|(i, name)| format!(".{name} {{ margin-top: {i}px; }}"))
            .collect::<Vec<String>>()
            .join(" ");
        let styles = resolve(&dom, "", &[css.as_str()]);
        assert_eq!(computed(&styles, el).margin[0], LengthPctAuto::Px(11.0));
    }

    #[test]
    fn pseudo_element_keeps_source_order_with_repeated_class_tokens() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let el = element(&mut dom, root, "div", &[("class", "x btn x btn")]);
        let css = ".btn::before { content: \"a\"; color: #ff0000; } \
                   .x::before { content: \"b\"; color: #00ff00; }";
        let styles = resolve(&dom, "", &[css]);
        let before = styles
            .pseudo_style_for(el.as_usize(), PseudoElement::Before)
            .unwrap();
        let boxed = *styles.pool.get(before);
        let color = styles.pool.paint(boxed.paint).color;
        assert_eq!(color, Rgba8::rgba(0, 255, 0, 255));
        let rare = styles.pool.rare_layout(boxed.rare_layout);
        assert_eq!(styles.pool.atom_text(rare.content), "\"b\"");
    }

    #[test]
    fn ancestors_named_inside_lists_keep_look_alike_elements_apart() {
        let red = Rgba8::rgba(255, 0, 0, 255);
        for (selector, in_a, in_c) in [
            (":where(.a > .b)", true, false),
            (":is(.a .b)", true, false),
            (".b:not(.c > .b)", true, false),
            (":is(:where(.a) > .b)", true, false),
            (":where(.a, .c) > .b", true, true),
            (".b:not(.z .b)", true, true),
        ] {
            let mut dom = TestDom::new();
            let root = dom.root();
            let body = element(&mut dom, root, "body", &[]);
            let a = element(&mut dom, body, "div", &[("class", "a")]);
            let c = element(&mut dom, body, "div", &[("class", "c")]);
            let a_b = element(&mut dom, a, "span", &[("class", "b")]);
            let c_b = element(&mut dom, c, "span", &[("class", "b")]);
            let css = format!("{selector} {{ color: #ff0000 }}");
            let styles = resolve(&dom, "", &[css.as_str()]);
            assert_eq!(color_of(&styles, a_b) == red, in_a, "{selector} in .a");
            assert_eq!(color_of(&styles, c_b) == red, in_c, "{selector} in .c");
        }
    }

    #[test]
    fn winner_entries_keep_declaration_and_rollback_order() {
        assert!(std::mem::size_of::<WinnerEntry>() <= 32);
        let mut dom = TestDom::new();
        let root = dom.root();
        let tied = element(&mut dom, root, "p", &[]);
        let layered = element(&mut dom, root, "p", &[("class", "l")]);
        let plain = element(&mut dom, root, "p", &[("class", "r")]);
        let css = "p { color: rgb(1, 2, 3); color: rgb(4, 5, 6); } \
                   @layer base { .l { color: rgb(7, 8, 9); } } \
                   .l { color: revert-layer; } .r { color: revert-layer; }";
        let styles = resolve(&dom, "", &[css]);
        assert_eq!(color_of(&styles, tied), Rgba8::rgba(4, 5, 6, 255));
        assert_eq!(color_of(&styles, layered), Rgba8::rgba(7, 8, 9, 255));
        assert_eq!(color_of(&styles, plain), Rgba8::BLACK);
    }

    #[test]
    fn long_winner_lists_share_one_buffer_between_elements() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let big = element(&mut dom, root, "div", &[("class", "big")]);
        let small = element(&mut dom, root, "div", &[("class", "small")]);
        let mut css = String::from(".big { color: rgb(1, 2, 3);");
        for i in 0..600 {
            css.push_str(&format!(" margin-top: {i}px;"));
        }
        css.push_str(" } .small { color: rgb(4, 5, 6); margin-top: 7px; }");
        let styles = resolve(&dom, "", &[css.as_str()]);
        assert_eq!(color_of(&styles, big), Rgba8::rgba(1, 2, 3, 255));
        assert_eq!(computed(&styles, big).margin[0], LengthPctAuto::Px(599.0));
        assert_eq!(color_of(&styles, small), Rgba8::rgba(4, 5, 6, 255));
        assert_eq!(computed(&styles, small).margin[0], LengthPctAuto::Px(7.0));
    }

    #[test]
    fn hint_inline_and_pseudo_winners_resolve_through_sources() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let table = element(&mut dom, root, "table", &[]);
        let cell = element(
            &mut dom,
            table,
            "td",
            &[
                ("width", "50%"),
                ("style", "--pad: 3px; margin-top: 2px; margin-top: 5px"),
            ],
        );
        let css = "td { width: 80px; color: rgb(9, 8, 7); color: rgb(6, 5, 4); } \
                   td::before { content: \"a\"; color: rgb(1, 1, 1); color: rgb(2, 2, 2); }";
        let styles = resolve(&dom, "", &[css]);
        assert_eq!(computed(&styles, cell).width, LengthPctAuto::Px(80.0));
        assert_eq!(color_of(&styles, cell), Rgba8::rgba(6, 5, 4, 255));
        assert_eq!(computed(&styles, cell).margin[0], LengthPctAuto::Px(5.0));
        let pool = &styles.pool;
        let pad = pool.lookup_atom("--pad").expect("pad atom");
        let custom = computed(&styles, cell).custom_props;
        assert_eq!(pool.get_custom_prop(custom, pad), Some("3px"));
        let before = styles
            .pseudo_style_for(cell.as_usize(), PseudoElement::Before)
            .expect("before style");
        let boxed = *styles.pool.get(before);
        let before_color = styles.pool.paint(boxed.paint).color;
        assert_eq!(before_color, Rgba8::rgba(2, 2, 2, 255));
    }

    #[test]
    fn early_presence_and_ancestor_filters_match_selector_semantics() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let outer = element(&mut dom, root, "div", &[("class", "a")]);
        let inner = element(&mut dom, outer, "div", &[("class", "b")]);
        let lone = element(&mut dom, root, "div", &[("class", "b")]);
        let hover = element(&mut dom, outer, "span", &[("class", "h")]);
        let css = ".a .b { color: rgb(1, 2, 3); } \
                   .h:hover { color: rgb(4, 5, 6); } \
                   .b { display: flex; }";
        let styles = resolve(&dom, "", &[css]);
        assert_eq!(color_of(&styles, inner), Rgba8::rgba(1, 2, 3, 255));
        assert_eq!(color_of(&styles, lone), Rgba8::BLACK);
        assert_eq!(computed(&styles, inner).display, DisplayMode::Flex);
        assert_eq!(computed(&styles, lone).display, DisplayMode::Flex);
        assert_eq!(color_of(&styles, hover), Rgba8::BLACK);
        dom.set_state(hover, ElementState::HOVER);
        let hovered = resolve(&dom, "", &[css]);
        assert_eq!(color_of(&hovered, hover), Rgba8::rgba(4, 5, 6, 255));
        let media = DefaultMediaEnv::default();
        let fonts = DefaultFontMetrics;
        let config = SandConfig::default();
        let index = build_rule_index(&config.ua_stylesheet, &[css], &media, &config.limits);
        let via_index = resolve_document_with_index(&dom, &index, &media, &fonts, &config);
        for node in [inner, lone, hover] {
            assert_eq!(
                computed(&via_index, node).display,
                computed(&hovered, node).display
            );
            assert_eq!(color_of(&via_index, node), color_of(&hovered, node));
        }
    }

    #[test]
    fn sibling_index_and_count_skip_text_nodes() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let parent = element(&mut dom, root, "div", &[]);
        let lead = dom.create_text("lead");
        dom.append_child(parent, lead);
        let first = element(&mut dom, parent, "span", &[("class", "a")]);
        let second = element(&mut dom, parent, "span", &[("class", "b")]);
        let mid = dom.create_text("mid");
        dom.append_child(parent, mid);
        let third = element(&mut dom, parent, "span", &[("class", "c")]);
        let css = "span { width: calc(10px * sibling-index()); \
                   height: calc(10px * sibling-count()); } \
                   .a { z-index: 1; } .b { z-index: 2; } .c { z-index: 3; }";
        let styles = resolve(&dom, "", &[css]);
        for (node, px) in [(first, 10.0), (second, 20.0), (third, 30.0)] {
            assert_eq!(computed(&styles, node).width, LengthPctAuto::Px(px));
            assert_eq!(computed(&styles, node).height, LengthPctAuto::Px(30.0));
        }
    }

    #[test]
    fn identical_siblings_do_not_share_sibling_index_styles() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let parent = element(&mut dom, root, "div", &[]);
        let first = element(&mut dom, parent, "span", &[]);
        let second = element(&mut dom, parent, "span", &[]);
        let third = element(&mut dom, parent, "span", &[]);
        let css = "span { width: calc(10px * sibling-index()); \
                   height: calc(10px * sibling-count()); }";
        let styles = resolve(&dom, "", &[css]);
        for (node, px) in [(first, 10.0), (second, 20.0), (third, 30.0)] {
            assert_eq!(computed(&styles, node).width, LengthPctAuto::Px(px));
            assert_eq!(computed(&styles, node).height, LengthPctAuto::Px(30.0));
        }
    }

    #[test]
    fn inline_sibling_index_styles_do_not_share() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let parent = element(&mut dom, root, "div", &[]);
        let style = [("style", "width: calc(10px * sibling-index())")];
        let first = element(&mut dom, parent, "span", &style);
        let second = element(&mut dom, parent, "span", &style);
        let styles = resolve(&dom, "", &[]);
        assert_eq!(computed(&styles, first).width, LengthPctAuto::Px(10.0));
        assert_eq!(computed(&styles, second).width, LengthPctAuto::Px(20.0));
    }

    #[test]
    fn restyle_from_non_first_sibling_keeps_sibling_index() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let parent = element(&mut dom, root, "div", &[]);
        let lead = dom.create_text("lead");
        dom.append_child(parent, lead);
        element(&mut dom, parent, "span", &[]);
        let second = element(&mut dom, parent, "span", &[("class", "target")]);
        let tail = dom.create_text("tail");
        dom.append_child(parent, tail);
        element(&mut dom, parent, "span", &[]);
        let css = "span { width: calc(10px * sibling-index()); \
                   height: calc(10px * sibling-count()); } \
                   span:nth-child(2) { color: rgb(7, 7, 7); }";
        let media = DefaultMediaEnv::default();
        let fonts = DefaultFontMetrics;
        let config = SandConfig::default();
        let mut styles = resolve_document(&dom, &media, &fonts, &config, &[css]);
        restyle_subtree(&dom, second, &mut styles, &media, &fonts, &config, &[css]);
        let fresh = resolve_document(&dom, &media, &fonts, &config, &[css]);
        assert_eq!(computed(&styles, second).width, LengthPctAuto::Px(20.0));
        assert_eq!(computed(&styles, second).height, LengthPctAuto::Px(30.0));
        assert_eq!(
            computed(&styles, second).width,
            computed(&fresh, second).width
        );
        assert_eq!(
            computed(&styles, second).height,
            computed(&fresh, second).height
        );
    }

    #[test]
    fn atom_bucket_caches_hit_and_match_string_lookup() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let html = element(&mut dom, root, "html", &[]);
        let body = element(&mut dom, html, "body", &[]);
        let upper = element(&mut dom, body, "DIV", &[("class", "card hot")]);
        let lower = element(&mut dom, body, "div", &[("class", "card")]);
        let missing = element(&mut dom, body, "p", &[("class", "absent")]);
        let css = "div { color: rgb(1, 2, 3); } .card { width: 10px; } \
                   .hot { color: rgb(7, 8, 9); } p { color: rgb(10, 11, 12); }";
        let media = DefaultMediaEnv::default();
        let fonts = DefaultFontMetrics;
        let limits = StyleLimits::default();
        let presence = scan_doc_presence(&dom);
        let index = build_rule_index_with_presence("", &[css], &media, &limits, Some(&presence));
        let mut resolver = Resolver::new_with_presence(
            &dom,
            &index,
            &limits,
            resolve_env(&media, &fonts),
            false,
            presence,
        );
        let styles = resolver.resolve_whole_document(dom.node_count(), dom.root());
        assert_eq!(color_of(&styles, upper), Rgba8::rgba(7, 8, 9, 255));
        assert_eq!(color_of(&styles, lower), Rgba8::rgba(1, 2, 3, 255));
        assert_eq!(color_of(&styles, missing), Rgba8::rgba(10, 11, 12, 255));
        assert_eq!(computed(&styles, lower).width, LengthPctAuto::Px(10.0));
        let div_atom = dom.tag_atom(upper).expect("div tag atom");
        assert_eq!(Some(div_atom), dom.tag_atom(lower));
        let div_range = index.normal.tag_range_for(&index.atoms, "div");
        assert_ne!(div_range, (0, 0));
        let div_cached = resolver.tag_bucket_cache.get(div_atom.as_u32() as usize);
        assert_eq!(div_cached.copied(), Some(div_range));
        let class_atom = |node: NodeId, name: &str| {
            let mut found = None;
            dom.for_each_class_atom(node, &mut |atom, class| {
                if class == name {
                    found = Some(atom);
                }
            });
            found.expect("class atom")
        };
        let card_atom = class_atom(lower, "card");
        let card_range = index.normal.class_range_for(&index.atoms, "card");
        assert_ne!(card_range, (0, 0));
        let card_cached = resolver.class_bucket_cache.get(card_atom.as_u32() as usize);
        assert_eq!(card_cached.copied(), Some(card_range));
        let absent_atom = class_atom(missing, "absent");
        let absent_cached = resolver
            .class_bucket_cache
            .get(absent_atom.as_u32() as usize)
            .copied();
        assert_eq!(absent_cached, Some((0, 0)));
        let (mut tag_cache, mut class_cache) = (Vec::new(), Vec::new());
        for node in [upper, lower, missing] {
            let query = BucketQuery {
                dom: &dom,
                atoms: &index.atoms,
                buckets: &index.normal,
                node,
                filter: AncestorFilter::new(),
                is_root: false,
            };
            let (mut cached_out, mut uncached_out) = (Candidates::new(), Candidates::new());
            let (mut tag_buf, mut epoch, mut gen) = (String::new(), Vec::new(), 0);
            gather_bucket_candidates(
                &query,
                &mut cached_out,
                &mut tag_buf,
                &mut epoch,
                &mut gen,
                Some(&mut tag_cache),
                Some(&mut class_cache),
            );
            gather_bucket_candidates(
                &query,
                &mut uncached_out,
                &mut tag_buf,
                &mut epoch,
                &mut gen,
                None,
                None,
            );
            assert_eq!(cached_out, uncached_out);
        }
    }

    #[test]
    fn root_font_size_change_invalidates_post_cache() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let html = element(&mut dom, root, "html", &[]);
        let div = element(&mut dom, html, "div", &[]);
        let first = element(&mut dom, div, "span", &[]);
        let body = element(&mut dom, root, "body", &[]);
        let body_div = element(&mut dom, body, "div", &[]);
        let second = element(&mut dom, body_div, "span", &[]);
        let css = "html { font-size: 10px; } body { font-size: 40px; } \
                   div { font-size: 12px; line-height: 20px; color: rgb(1, 2, 3); } \
                   span { width: 2rem; } span:nth-child(2) { color: rgb(7, 7, 7); }";
        let styles = resolve(&dom, "", &[css]);
        assert_eq!(
            styles.style_for(div.as_usize()),
            styles.style_for(body_div.as_usize())
        );
        assert_eq!(computed(&styles, first).width, LengthPctAuto::Px(20.0));
        assert_eq!(computed(&styles, second).width, LengthPctAuto::Px(80.0));
    }
}
