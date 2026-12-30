// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Cascade resolution, origin/layer/scope ordering, and style sharing.

#![forbid(unsafe_code)]

pub mod apply;
pub mod at_rule_index;
pub mod changes;
pub mod chunked;
pub mod damage;
pub mod rule_index;
mod value_rewrite;

use std::cell::Cell;

use rustc_hash::{FxHashMap, FxHashSet};
use value_rewrite::Context;

use self::changes::Restyled;

use crate::hash::TextMap;
use crate::inline_vec::InlineVec;

use crate::ascii::{fnv_bytes, fnv_bytes_lower, FNV_OFFSET};
use crate::atom::{AtomId, AtomTable};
use crate::cascade::apply::parse::{CONTAINER_TYPE_ANCHORED, CONTAINER_TYPE_SCROLL_STATE};
use crate::cascade::apply::{
    apply_declarations_with_scratch, src_handle, ColdApplyState, CustomAtoms, ElementAttrs,
    ParentFacts, ResolveEnv, WinnerEntry, WinnerSources, SRC_EAGER, SRC_HINT, SRC_INLINE, SRC_LAZY,
};
pub use crate::cascade::rule_index::{
    build_rule_index, build_rule_index_with_owners, AuthorSheet, UrlResolver,
};
use crate::cascade::rule_index::{
    build_rule_index_with_presence, expand_raw_decl_into, pseudo_slot_for, with_ascii_lower,
    AttrTests, CascadeKey, CompiledValue, CustomNameSink, CustomNames, IndexedDecl, IndexedRule,
    Origin, RuleBuckets, RuleFilter, RuleIndex, RuleMeta, ScopeDef, ScopeRoot, TextSpan,
    ATOM_FLAG_ANCESTOR_CLASS, ATOM_FLAG_ANCESTOR_TAG, ATOM_FLAG_REFERENCED_ID,
    ATOM_FLAG_STRUCTURAL_ATTR,
};
use crate::computed::{
    ComputedBox, Content, DisplayMode, ExtId, FontFamilyId, StyleId, StylePool, FLAG_IN_RUBY,
    FLAG_PARENT_DEPENDENT_NON_INHERITED,
};
use crate::cssom::container::{
    eval_compiled_container_condition, CompiledContainerQuery, ContainerMetrics,
    ContainerRequirement,
};
use crate::dom::{DomView, ElementState, FontMetrics, FontRelativeMetrics, MediaEnv, NodeId};
use crate::hints::{collect_presentational_hints_into, is_presentational_hint_attr};
use crate::limits::{SandConfig, StyleLimits};
use crate::properties::{
    property_meta, CssWideKeyword, ExpandedDecl, PropertyId, CONTAINER_TYPE_INLINE_SIZE,
    CONTAINER_TYPE_NORMAL, CONTAINER_TYPE_SIZE,
};
use crate::selectors::matcher::{
    matches_selector_presence_checked, ops_refer_to_scope, subject_can_match,
};
use crate::selectors::directionality::{auto_direction_root, is_rtl, own_direction};
use crate::selectors::{matches_selector_list_with_cache, MatchCache};
use crate::selectors::{
    nested_selector_list, scan_doc_presence, AncestorFilter, Combinator, CompiledSelector,
    DocPresence, InvalidationScope, MatchContext, PseudoClass, PseudoElement, SelectorList,
    SelectorFeatureFlags as Flags, SelectorOp, Specificity,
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
    inline_cache: TextMap<String, Vec<IndexedDecl>>,
    tag_bucket_cache: Vec<(u32, u32)>,
    class_bucket_cache: Vec<(u32, u32)>,
    /// Rule indexes whose subject compound has `::part()`, the only document rules that
    /// reach into a shadow tree.
    part_rules: Vec<u32>,
    /// Bit per `PseudoElement` that some rule in `part_rules` targets.
    part_pseudo_bits: u32,
    class_buf_a: String,
    class_buf_b: String,
    candidates: Candidates,
    seen_epoch: Vec<u32>,
    expanded: Vec<IndexedDecl>,
    winners: Vec<WinnerEntry>,
    matched: Vec<(u32, u16)>,
    custom_atoms: CustomAtoms,
    scratch_shorthand: Vec<ExpandedDecl>,
    tag_buf: String,
    hints: Vec<(PropertyId, String)>,
    equiv_cache: Box<[Option<EquivEntry>]>,
    cold_apply: Box<ColdApplyState>,
    share_cache: Box<[Option<ShareEntry>]>,
    post: MatchTable,
    pseudo: MatchTable,
    scope_stacks: Vec<InlineVec<u32, 4>>,
    scope_undo: Vec<ScopeUndo>,
    scope_disabled: Vec<u32>,
    scope_candidates: Vec<u32>,
    container_stack: Vec<ContainerEntry>,
    container_names: TextMap<String, ContainerName>,
    container_name_undo: Vec<(String, Option<ContainerName>)>,
    node_path: Vec<NodeId>,
    ancestor_parent: Option<NodeId>,
    ancestor_chain: Vec<NodeId>,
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

fn reset_cache_slots<T: Copy>(slots: &mut Box<[T]>, len: usize, empty: T) {
    if slots.len() != len {
        *slots = vec![empty; len].into_boxed_slice();
    } else {
        slots.fill(empty);
    }
}

/// Byte capacity above which an index-change clears release a cached buffer.
const CACHE_BUFFER_RELEASE_BYTES: usize = 1024 * 1024;

fn clear_cached_vec<T>(buf: &mut Vec<T>, limit: usize) {
    if buf.capacity().saturating_mul(std::mem::size_of::<T>()) > limit {
        *buf = Vec::new();
    } else {
        buf.clear();
    }
}

fn clear_cached_string(buf: &mut String, limit: usize) {
    if buf.capacity() > limit {
        *buf = String::new();
    } else {
        buf.clear();
    }
}

fn clear_cached_map<K, V>(map: &mut TextMap<K, V>, limit: usize) {
    let bytes = map.capacity().saturating_mul(std::mem::size_of::<(K, V)>());
    if bytes > limit {
        *map = TextMap::default();
    } else {
        map.clear();
    }
}

impl RestyleCache {
    /// Resets per-pass scratch and drops persistent caches compiled for another index.
    fn prepare(&mut self, index: &RuleIndex, caps: &CacheCaps) {
        if self.index_id != index.id || index.id == 0 {
            let limit = CACHE_BUFFER_RELEASE_BYTES;
            clear_cached_vec(&mut self.lazy_decls, limit);
            clear_cached_vec(&mut self.lazy_ranges, limit);
            clear_cached_vec(&mut self.lazy_custom_names, limit);
            clear_cached_string(&mut self.decl_arena, limit);
            clear_cached_map(&mut self.inline_cache, limit);
            clear_cached_vec(&mut self.tag_bucket_cache, limit);
            clear_cached_vec(&mut self.class_bucket_cache, limit);
            self.index_sibling_values = index_uses_sibling_values(index);
            let (part_rules, part_pseudo_bits) = collect_part_rules(index);
            self.part_rules = part_rules;
            self.part_pseudo_bits = part_pseudo_bits;
        }
        self.index_id = index.id;
        self.class_buf_a.clear();
        self.class_buf_b.clear();
        self.candidates.clear();
        self.seen_epoch.clear();
        self.expanded.clear();
        self.winners.clear();
        self.winners.reserve(WINNERS_INITIAL_CAP);
        self.matched.clear();
        self.custom_atoms = CustomAtoms::default();
        self.scratch_shorthand.clear();
        self.tag_buf.clear();
        self.hints.clear();
        reset_cache_slots(&mut self.equiv_cache, caps.equiv, None);
        self.cold_apply.clear();
        reset_cache_slots(&mut self.share_cache, caps.share, None);
        self.post.prepare(caps.post);
        self.pseudo.prepare(caps.pseudo);
        self.scope_stacks
            .resize(index.scopes.len(), InlineVec::new());
        for stack in &mut self.scope_stacks {
            stack.clear();
        }
        self.scope_undo.clear();
        self.scope_disabled.clear();
        self.scope_candidates.clear();
        self.container_stack.clear();
        self.container_names.clear();
        self.container_name_undo.clear();
        self.node_path.clear();
        self.ancestor_parent = None;
        self.ancestor_chain.clear();
    }
}

/// A pseudo-element style resolved on request, and whether a rule set its highlight colours.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ProbedPseudo {
    pub style: StyleId,
    pub sets_background: bool,
    pub sets_color: bool,
}

#[derive(Clone, Debug, Default)]
struct RestyleReport {
    active: bool,
    first_old: FxHashMap<(u32, Option<PseudoElement>), StyleId>,
    visited: FxHashSet<NodeId>,
}

/// Resolved per-document styles indexed by flat node index.
#[derive(Clone, Debug, Default)]
pub struct DocumentStyles {
    pub pool: StylePool,
    pub node_styles: Vec<StyleId>,
    pub pseudo_styles: FxHashMap<(u32, PseudoElement), StyleId>,
    /// Styles of pseudo-elements resolved on request, valid for one pass.
    lazy_pseudos: FxHashMap<(u32, PseudoElement), Option<ProbedPseudo>>,
    /// Whether any resolution asked the font metrics provider for a metric.
    pub font_metrics_used: bool,
    pseudo_sweep_at: usize,
    restyle_cache: RestyleSlot,
    poisoned: bool,
    generation: u64,
    report: RestyleReport,
}

impl DocumentStyles {
    /// Full pool reset counter; every StyleId is valid for one generation only.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Whether metrics were used since the last call, clearing the flag.
    pub fn take_font_metrics_used(&mut self) -> bool {
        std::mem::take(&mut self.font_metrics_used)
    }

    /// Clears the stored styles of a node that left the document.
    pub fn release_node(&mut self, node_idx: usize) {
        if let Some(slot) = self.node_styles.get_mut(node_idx) {
            *slot = StyleId::INITIAL;
        }
        self.pseudo_styles
            .retain(|&(owner, _), _| owner as usize != node_idx);
        self.lazy_pseudos
            .retain(|&(owner, _), _| owner as usize != node_idx);
    }
    /// The initial style of a pseudo-element, inheriting inherited properties from `parent`.
    pub fn initial_pseudo_style(&mut self, parent: StyleId) -> StyleId {
        let mut box_style = self.pool.inherit_from(parent);
        let mut rare = *self.pool.rare_layout(box_style.rare_layout);
        rare.content = self.pool.intern_content(Content::None);
        box_style.rare_layout = self.pool.intern_rare_layout(rare);
        self.pool.intern_box(box_style)
    }

    /// True when a restyle was interrupted by a panic. The styles are then incomplete and must
    /// not be painted; the next restyle rebuilds the whole document.
    pub fn is_interrupted(&self) -> bool {
        self.poisoned
    }

    pub fn style_for(&self, node_idx: usize) -> StyleId {
        self.node_styles
            .get(node_idx)
            .copied()
            .unwrap_or(StyleId::INITIAL)
    }

    pub fn pseudo_style_for(&self, node_idx: usize, pseudo: PseudoElement) -> Option<StyleId> {
        self.pseudo_styles.get(&(node_idx as u32, pseudo)).copied()
    }

    fn write_style(&mut self, node: u32, pseudo: Option<PseudoElement>, new: Option<StyleId>) {
        if self.report.active {
            let old = self.current_style(node, pseudo);
            self.report.first_old.entry((node, pseudo)).or_insert(old);
        }
        let value = new.unwrap_or(StyleId::INITIAL);
        match pseudo {
            None => {
                if let Some(slot) = self.node_styles.get_mut(node as usize) {
                    *slot = value;
                }
            }
            Some(p) => match new {
                Some(style) => {
                    self.pseudo_styles.insert((node, p), style);
                }
                None => {
                    self.pseudo_styles.remove(&(node, p));
                }
            },
        }
    }
    fn current_style(&self, node: u32, pseudo: Option<PseudoElement>) -> StyleId {
        match pseudo {
            None => self
                .node_styles
                .get(node as usize)
                .copied()
                .unwrap_or(StyleId::INITIAL),
            Some(p) => self
                .pseudo_styles
                .get(&(node, p))
                .copied()
                .unwrap_or(StyleId::INITIAL),
        }
    }

    fn begin_report(&mut self) {
        self.report.active = true;
        self.report.first_old.clear();
        self.report.visited.clear();
    }

    fn finish_report(&mut self, restyled: &mut Vec<Restyled>) {
        self.report.active = false;
        self.report.visited.clear();
        restyled.clear();
        let mut touched = std::mem::take(&mut self.report.first_old);
        for ((node, pseudo), old) in touched.drain() {
            let new = self.current_style(node, pseudo);
            if old != new {
                restyled.push(Restyled {
                    node: NodeId(node),
                    pseudo,
                    old,
                    new,
                });
            }
        }
        self.report.first_old = touched;
    }

    fn note_visited(&mut self, node: NodeId) {
        if self.report.active {
            self.report.visited.insert(node);
        }
    }

    fn was_visited(&self, node: NodeId) -> bool {
        self.report.active && self.report.visited.contains(&node)
    }

    /// Resolves `node` against `parent` instead of its DOM parent, leaving the document's
    /// stored styles unchanged. The result is interned in the pool for this generation.
    pub fn style_with_parent<D: DomView>(
        &mut self,
        dom: &D,
        index: &RuleIndex,
        node: NodeId,
        parent: StyleId,
        env: ResolveEnv,
        limits: &StyleLimits,
    ) -> StyleId {
        let mut resolver = standalone_resolver(dom, index, env, limits);
        resolver.resolve_standalone(node, parent, self)
    }

    /// Resolves `pseudo` of `node` against `parent` instead of its DOM parent, `None` when
    /// no rule matches. The document's stored styles stay unchanged.
    #[allow(clippy::too_many_arguments)]
    pub fn pseudo_style_with_parent<D: DomView>(
        &mut self,
        dom: &D,
        index: &RuleIndex,
        node: NodeId,
        pseudo: PseudoElement,
        parent: StyleId,
        env: ResolveEnv,
        limits: &StyleLimits,
    ) -> Option<StyleId> {
        let mut resolver = standalone_resolver(dom, index, env, limits);
        resolver.resolve_standalone_pseudo(node, pseudo, parent, self)
    }

    /// Resolves `pseudo` of `node` on request, caching the result for this pass. `None` when no
    /// rule matches.
    #[allow(clippy::too_many_arguments)]
    pub fn probe_pseudo<D: DomView>(
        &mut self,
        dom: &D,
        index: &RuleIndex,
        node: NodeId,
        pseudo: PseudoElement,
        env: ResolveEnv,
        limits: &StyleLimits,
    ) -> Option<ProbedPseudo> {
        let slot = pseudo_slot_for(Some(pseudo))?;
        let bucket = index.pseudo_buckets.get(slot)?;
        if !index.has_pseudo_rules || bucket.is_empty() {
            return None;
        }
        let key = (node.as_usize() as u32, pseudo);
        if let Some(&cached) = self.lazy_pseudos.get(&key) {
            return cached;
        }
        let parent = self.pseudo_cascade_parent(dom, index, node, pseudo, env, limits);
        let mut resolver = standalone_resolver(dom, index, env, limits);
        let style = resolver.resolve_standalone_pseudo(node, pseudo, parent, self);
        let resolved = style.map(|style| {
            let sets = resolver.pseudo_sets;
            ProbedPseudo {
                style,
                sets_background: sets.background,
                sets_color: sets.color,
            }
        });
        self.lazy_pseudos.insert(key, resolved);
        resolved
    }

    /// Cascade parent of a pseudo-element resolved on request: a highlight inherits from the
    /// parent element's highlight style when a rule matched it, else from the element itself.
    fn pseudo_cascade_parent<D: DomView>(
        &mut self,
        dom: &D,
        index: &RuleIndex,
        node: NodeId,
        pseudo: PseudoElement,
        env: ResolveEnv,
        limits: &StyleLimits,
    ) -> StyleId {
        let own = self.style_for(node.as_usize());
        if pseudo != PseudoElement::Selection {
            return own;
        }
        let Some(parent) = dom.flat_parent(node) else {
            return own;
        };
        match self.probe_pseudo(dom, index, parent, pseudo, env, limits) {
            Some(probed) => probed.style,
            None => own,
        }
    }

    /// Drops the pseudo-element styles resolved on request; every pass recomputes them.
    fn clear_probed_pseudos(&mut self) {
        if !self.lazy_pseudos.is_empty() {
            self.lazy_pseudos.clear();
        }
    }

    /// Drop interning lookup tables once the document enters read-only layout/paint.
    pub fn release_intern_tables(&mut self) {
        self.pool.release_lookup_tables();
        self.restyle_cache.0 = None;
        self.pseudo_styles.shrink_to_fit();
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
        let features = index.feature_set();
        let mut scope = features.scope_for_class(class_name);
        scope.merge(features.scope_for_attr("class"));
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
        let features = index.feature_set();
        let mut scope = features.scope_for_id(id_name);
        scope.merge(features.scope_for_attr("id"));
        self.restyle_by_scope(dom, index, changed, env, limits, scope)
    }

    /// Restyles after an attribute mutation. `class` and `id` changes carry no old value
    /// to diff, so they restyle the document scope; `style` restyles the element, its
    /// descendants and the rules that read the attribute; any other attribute uses the
    /// rules, hints and inline attr() that read it.
    pub fn restyle_for_attr_change<D: DomView>(
        &mut self,
        dom: &D,
        index: &RuleIndex,
        changed: NodeId,
        attr_name: &str,
        env: ResolveEnv,
        limits: &StyleLimits,
    ) -> usize {
        let scope = Self::attr_change_scope(dom, index, changed, attr_name);
        self.restyle_by_scope(dom, index, changed, env, limits, scope)
    }

    /// Invalidation scope of an attribute change on `changed`.
    fn attr_change_scope<D: DomView>(
        dom: &D,
        index: &RuleIndex,
        changed: NodeId,
        attr_name: &str,
    ) -> InvalidationScope {
        let features = index.feature_set();
        let mut scope =
            if attr_name.eq_ignore_ascii_case("class") || attr_name.eq_ignore_ascii_case("id") {
                InvalidationScope {
                    document: true,
                    ..InvalidationScope::default()
                }
            } else if attr_name.eq_ignore_ascii_case("style") {
                let mut scope = features.scope_for_attr("style");
                scope.merge(InvalidationScope {
                    self_dirty: true,
                    descendants: true,
                    ..InvalidationScope::default()
                });
                scope
            } else {
                let mut scope = features.scope_for_attr(attr_name);
                if attr_name.eq_ignore_ascii_case("part") && scope != InvalidationScope::default() {
                    scope.merge(InvalidationScope {
                        self_dirty: true,
                        ..InvalidationScope::default()
                    });
                }
                if attr_name.eq_ignore_ascii_case("exportparts")
                    && features.scope_for_attr("part") != InvalidationScope::default()
                {
                    scope.merge(InvalidationScope {
                        descendants: true,
                        ..InvalidationScope::default()
                    });
                }
                let inline_reads = dom.inline_style(changed).is_some_and(|text| {
                    crate::values::attr::contains_call(text) && {
                        let mut names = Vec::new();
                        crate::values::attr::append_names(text, &mut names);
                        names
                            .iter()
                            .any(|name| name.eq_ignore_ascii_case(attr_name))
                    }
                });
                if is_presentational_hint_attr(attr_name) || inline_reads {
                    scope.merge(InvalidationScope {
                        self_dirty: true,
                        descendants: true,
                        ..InvalidationScope::default()
                    });
                }
                scope
            };
        // These decide the direction that an element or an ancestor reads from its text.
        if crate::ascii::eq_ci_any(attr_name, &["dir", "value", "type"])
            && auto_direction_root(dom, changed) != changed
        {
            scope.document = true;
        }
        scope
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
        self.clear_probed_pseudos();
        if self.poisoned {
            let visited = self.full_restyle_fresh(dom, index, limits, env);
            self.pseudo_sweep_at = self.pseudo_styles.len();
            return visited;
        }
        if !scope.self_dirty
            && !scope.descendants
            && scope.next_siblings == 0
            && !scope.siblings
            && !scope.parent_children
            && !scope.document
        {
            return 0;
        }
        self.poisoned = true;
        let cache = {
            let slot = &mut self.restyle_cache.0;
            let boxed = slot.get_or_insert_with(|| Box::new(RestyleCache::default()));
            let index_id = boxed.index_id;
            let mut cache = std::mem::take(&mut **boxed);
            cache.index_id = index_id;
            cache
        };
        let mut resolver = if scope.document {
            Resolver::new_with_presence_cached(
                dom,
                index,
                limits,
                env,
                dom.is_quirks_mode(),
                scan_doc_presence(dom),
                cache,
            )
        } else {
            Resolver::new_incremental_cached(
                dom,
                index,
                limits,
                env,
                dom.is_quirks_mode(),
                Some(cache),
            )
        };
        let count = if scope.document {
            resolver.restyle_from(dom.root(), self)
        } else if scope.parent_children {
            resolver.restyle_from(dom.parent(changed).unwrap_or(changed), self)
        } else {
            let known = resolver
                .saw_sibling_value
                .then(|| sibling_index_and_count(dom, changed));
            resolver.restyle_siblings_with(
                changed,
                self,
                known,
                scope.siblings,
                scope.next_siblings,
                !scope.descendants,
            )
        };
        let slot = &mut self.restyle_cache.0;
        let boxed = slot.get_or_insert_with(|| Box::new(RestyleCache::default()));
        **boxed = resolver.into_restyle_cache();
        self.poisoned = false;
        if self.pool.over_retained_limit() {
            let visited = self.full_restyle_fresh(dom, index, limits, env);
            self.pseudo_sweep_at = self.pseudo_styles.len();
            return visited;
        }
        sweep_pseudo_styles_if_needed(dom, self);
        count
    }

    fn full_restyle_fresh<D: DomView>(
        &mut self,
        dom: &D,
        index: &RuleIndex,
        limits: &StyleLimits,
        env: ResolveEnv,
    ) -> usize {
        self.poisoned = true;
        let generation = self.generation.wrapping_add(1);
        let mut fresh = DocumentStyles {
            node_styles: vec![StyleId::INITIAL; dom.node_count()],
            poisoned: true,
            ..DocumentStyles::default()
        };
        fresh.pool.copy_pass_limits_from(&self.pool);
        self.pool = StylePool::new();
        self.restyle_cache.0 = None;
        let mut resolver = Resolver::new_with_presence(
            dom,
            index,
            limits,
            env,
            dom.is_quirks_mode(),
            scan_doc_presence(dom),
        );
        let visited = resolver.restyle_from(dom.root(), &mut fresh);
        fresh.font_metrics_used |= self.font_metrics_used;
        fresh.pool.remember_retained_base();
        fresh.generation = generation;
        fresh.poisoned = false;
        *self = fresh;
        visited
    }
}

/// Builds the document index on the heap; its ~3 KB temp stays out of entry frames.
#[inline(never)]
fn boxed_rule_index<'a, M: MediaEnv, S: Copy + Into<AuthorSheet<'a>>>(
    ua_css: &str,
    author_sheets: &[S],
    media: &M,
    limits: &StyleLimits,
    presence: Option<&DocPresence>,
    quirks: bool,
    fallback: Option<UrlResolver<'_>>,
) -> Box<RuleIndex> {
    Box::new(build_rule_index_with_presence(
        ua_css,
        author_sheets,
        media,
        limits,
        presence,
        quirks,
        fallback,
    ))
}

/// Rule index filtered to the presence of the document it was scanned from. It
/// borrows `dom` so the filtered index cannot outlive that document or be reused
/// after the document changes, which would silently drop rules it needs. It keeps
/// its media and config too, so both steps use the same ones.
pub struct DocumentIndex<'d, D: DomView, M: MediaEnv> {
    dom: &'d D,
    media: &'d M,
    config: &'d SandConfig,
    index: Box<RuleIndex>,
    presence: DocPresence,
}

/// Counts and flags of a [`DocumentIndex`], for measurement only.
#[derive(Clone, Copy, Debug, Default)]
pub struct IndexStats {
    pub has_unscoped_structural: bool,
    pub has_scope_rules: bool,
    pub has_container_rules: bool,
    pub has_pseudo_rules: bool,
    pub rules: usize,
    pub universal_rules: usize,
    pub referenced_attrs: usize,
}

impl<'d, D: DomView, M: MediaEnv> DocumentIndex<'d, D, M> {
    #[inline(never)]
    pub fn build(dom: &'d D, media: &'d M, config: &'d SandConfig, author_sheets: &[&str]) -> Self {
        Self::build_with_owners(dom, media, config, author_sheets)
    }

    #[inline(never)]
    pub fn build_with_owners<'a, S: Copy + Into<AuthorSheet<'a>>>(
        dom: &'d D,
        media: &'d M,
        config: &'d SandConfig,
        author_sheets: &[S],
    ) -> Self {
        let presence = scan_doc_presence(dom);
        let fallback = |url: &str| dom.resolve_url(url);
        let fallback: UrlResolver<'_> = &fallback;
        let index = boxed_rule_index(
            &config.ua_stylesheet,
            author_sheets,
            media,
            &config.limits,
            Some(&presence),
            dom.is_quirks_mode(),
            Some(fallback),
        );
        Self {
            dom,
            media,
            config,
            index,
            presence,
        }
    }

    pub fn resolve<F: FontMetrics>(&self, fonts: &F) -> DocumentStyles {
        let mut resolver = Resolver::new_with_presence(
            self.dom,
            &self.index,
            &self.config.limits,
            resolve_env(self.media, fonts),
            self.dom.is_quirks_mode(),
            self.presence.clone(),
        );
        resolver.resolve_whole_document(self.dom.node_count(), self.dom.root())
    }

    pub fn stats(&self) -> IndexStats {
        IndexStats {
            has_unscoped_structural: self.index.has_unscoped_structural,
            has_scope_rules: self.index.has_scope_rules,
            has_container_rules: self.index.has_container_rules,
            has_pseudo_rules: self.index.has_pseudo_rules,
            rules: self.index.rules.len(),
            universal_rules: self.index.universal_rules().len(),
            referenced_attrs: self.index.referenced_attrs.len(),
        }
    }
}

pub fn resolve_document<D: DomView, M: MediaEnv, F: FontMetrics>(
    dom: &D,
    media: &M,
    fonts: &F,
    config: &SandConfig,
    author_sheets: &[&str],
) -> DocumentStyles {
    resolve_document_with_owners(dom, media, fonts, config, author_sheets)
}

pub fn resolve_document_with_owners<'a, D: DomView, M: MediaEnv, F: FontMetrics, S>(
    dom: &D,
    media: &M,
    fonts: &F,
    config: &SandConfig,
    author_sheets: &[S],
) -> DocumentStyles
where
    S: Copy + Into<AuthorSheet<'a>>,
{
    DocumentIndex::build_with_owners(dom, media, config, author_sheets).resolve(fonts)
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
        dom.is_quirks_mode(),
        scan_doc_presence(dom),
    );
    resolver.resolve_whole_document(dom.node_count(), dom.root())
}

pub enum DeclaredTree {
    NotDeclared,
    Inherited,
    Tree(Option<NodeId>),
}

fn declaration_sets_page_look(decl: &IndexedDecl, arena: &str) -> bool {
    decl.sets_page_look(arena)
        && !matches!(decl.compiled, CompiledValue::Wide(CssWideKeyword::Revert))
}

pub fn declaring_tree<D: DomView>(
    dom: &D,
    index: &RuleIndex,
    node: NodeId,
    pseudo: Option<PseudoElement>,
    property: PropertyId,
    env: ResolveEnv,
    limits: &StyleLimits,
) -> DeclaredTree {
    let mut r = standalone_resolver(dom, index, env, limits);
    let root = dom.root();
    let node_tree = tree_root(dom, node);
    let needs_context = !index.scopes.is_empty() || !index.container_queries.is_empty();
    let context = needs_context.then(|| {
        let mut styles = r.resolve_whole_document(dom.node_count(), root);
        let prepared = r.prepare_standalone(node, &mut styles);
        let parent_style = if pseudo.is_some() {
            let style = styles.style_for(node.as_usize());
            r.push_container(node, &styles.pool, style);
            style
        } else {
            prepared.parent_style
        };
        (styles, parent_style)
    });
    let mut candidates: Vec<(CascadeKey, Option<NodeId>, CompiledValue)> = Vec::new();
    let mut keep = |key: CascadeKey, tree: Option<NodeId>, value: CompiledValue| {
        candidates.push((key, tree, value));
    };
    for (idx, rule) in index.rules.iter().enumerate() {
        let p = rule.selector.pseudo_element;
        let part = matches!(p, Some(PseudoElement::Part | PseudoElement::Slotted));
        if p != pseudo && !(pseudo.is_none() && part) {
            continue;
        }
        let Some(meta) = index.rule_meta.get(idx) else {
            continue;
        };
        let author = meta.origin == Origin::Author;
        let slot = meta.sheet_slot() as usize;
        let rule_tree = if author {
            r.sheet_trees.get(slot).map_or(root, |&(t, _)| t)
        } else {
            root
        };
        if author && !r.shadow_rule_matches(node, node_tree, rule, rule_tree) {
            continue;
        }
        if meta.container_query_id().is_some() {
            let Some((styles, parent_style)) = context.as_ref() else {
                continue;
            };
            if !r.container_matches(meta, *parent_style, &styles.pool) {
                continue;
            }
        }
        let ctx = MatchContext {
            ancestor_filter: Some(AncestorFilter::saturated()),
            document_sheet: rule_tree == root,
            ..Default::default()
        };
        let hops = if meta.scope_id().is_some() {
            let Some(hops) = r.match_rule_selector(node, rule, meta, &ctx) else {
                continue;
            };
            hops
        } else {
            if !matches_selector_presence_checked(
                dom,
                node,
                &rule.selector,
                &ctx,
                &mut r.match_cache,
            ) {
                continue;
            }
            UNSCOPED_HOPS
        };
        r.ensure_rule_decls(idx);
        let before = r.cache.winners.len();
        r.push_rule_winners(index, idx, hops, &mut false);
        let tree = (author && rule_tree != root).then_some(rule_tree);
        let ws = &r.cache.winners[before..];
        if let Some(e) = ws.iter().rev().find(|e| e.property == property) {
            keep(e.key, tree, e.compiled);
        }
    }
    if pseudo.is_none() {
        r.cache.hints.clear();
        r.collect_hints(node);
        if r.cache.hints.iter().any(|(p, _)| *p == property) {
            let key = simple_key(Origin::PresentationalHint, false, 0);
            keep(key, None, CompiledValue::Auto);
        }
        if let Some(text) = dom.inline_style(node) {
            let quirks = r.quirks;
            let base = index.custom_names.len() as u32;
            let (names, arena) = (&mut r.cache.lazy_custom_names, &mut r.cache.decl_arena);
            let mut custom = CustomNameSink::new(names, base, arena);
            let ctx = Context {
                quirks,
                ..Context::default()
            };
            let decls = parse_inline_decls(text, limits, &mut custom, ctx);
            let tree = Some(node_tree).filter(|&tree| tree != root);
            for (i, decl) in decls.iter().enumerate() {
                if decl.property != property {
                    continue;
                }
                let key = simple_key(Origin::Inline, decl.important, i as u32);
                keep(key, tree, decl.compiled);
            }
        }
    }
    let mut saw_revert = false;
    let best = candidates
        .into_iter()
        .filter(|(_, _, value)| {
            let revert = matches!(
                value,
                CompiledValue::Wide(
                    CssWideKeyword::Revert
                        | CssWideKeyword::RevertLayer
                        | CssWideKeyword::RevertRule
                )
            );
            saw_revert |= revert;
            !revert
        })
        .max_by_key(|(key, _, _)| *key);
    match best {
        None if saw_revert => DeclaredTree::Inherited,
        None => DeclaredTree::NotDeclared,
        Some((_, _, CompiledValue::Wide(CssWideKeyword::Inherit | CssWideKeyword::Unset))) => {
            DeclaredTree::Inherited
        }
        Some((_, tree, _)) => DeclaredTree::Tree(tree),
    }
}

pub fn restyle_subtree<D: DomView, M: MediaEnv, F: FontMetrics>(
    dom: &D,
    root: NodeId,
    styles: &mut DocumentStyles,
    media: &M,
    fonts: &F,
    index: &RuleIndex,
    config: &SandConfig,
) {
    let env = resolve_env(media, fonts);
    styles.clear_probed_pseudos();
    if styles.poisoned {
        styles.full_restyle_fresh(dom, index, &config.limits, env);
        styles.pseudo_sweep_at = styles.pseudo_styles.len();
        return;
    }
    styles.poisoned = true;
    let root = if index.has_has_rules {
        dom.root()
    } else if index.has_dir_rules {
        widen_dir_root(dom, root)
    } else {
        auto_direction_root(dom, root)
    };
    let cache = {
        let slot = &mut styles.restyle_cache.0;
        let boxed = slot.get_or_insert_with(|| Box::new(RestyleCache::default()));
        let index_id = boxed.index_id;
        let mut cache = std::mem::take(&mut **boxed);
        cache.index_id = index_id;
        cache
    };
    let presence = (root == dom.root()).then(|| scan_doc_presence(dom));
    let mut resolver = Resolver::new_inner(
        dom,
        index,
        &config.limits,
        env,
        dom.is_quirks_mode(),
        presence,
        Some(cache),
    );
    resolver.restyle_from(root, styles);
    let slot = &mut styles.restyle_cache.0;
    let boxed = slot.get_or_insert_with(|| Box::new(RestyleCache::default()));
    **boxed = resolver.into_restyle_cache();
    styles.poisoned = false;
    if styles.pool.over_retained_limit() {
        styles.full_restyle_fresh(dom, index, &config.limits, env);
        styles.pseudo_sweep_at = styles.pseudo_styles.len();
        return;
    }
    sweep_pseudo_styles_if_needed(dom, styles);
}

/// A `:dir()` change can flip a sibling's direction, so restyle at least the parent.
fn widen_dir_root<D: DomView>(dom: &D, root: NodeId) -> NodeId {
    let widest = auto_direction_root(dom, root);
    if widest != root {
        return widest;
    }
    dom.parent_in_tree(root).unwrap_or(root)
}

pub(crate) fn line_height_or_fallback_ratio(boxed: &ComputedBox, zoom: f32, ratio: f32) -> f32 {
    boxed
        .line_height_px(zoom)
        .unwrap_or(boxed.used_font_size(zoom) * ratio)
}

/// Root font metrics stay unzoomed so `rem`/`rlh` apply each element's zoom.
pub(crate) fn unzoom_root(value: f32, zoom: f32) -> f32 {
    if zoom == 1.0 {
        value
    } else {
        value / zoom
    }
}

/// True when every inherited CSS property is identical between two styles.
pub fn inherited_eq(pool: &StylePool, a: StyleId, b: StyleId) -> bool {
    let left = pool.get(a);
    let right = pool.get(b);
    if left.display == DisplayMode::Contents || right.display == DisplayMode::Contents {
        return false;
    }
    if a == b {
        return true;
    }
    let flags = crate::computed::types::INHERITED_FLAGS | FLAG_IN_RUBY;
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
        && pool.effects(pool.paint(left.paint).effects).text_shadows
            == pool.effects(pool.paint(right.paint).effects).text_shadows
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

/// The environment that a document's elements start from.
pub fn resolve_env<'a, M: MediaEnv, F: FontMetrics>(media: &M, fonts: &'a F) -> ResolveEnv<'a> {
    let metrics = FontRelativeMetrics {
        ch: fonts.ch_ratio(),
        ex: fonts.ex_ratio(),
        ic: fonts.ic_ratio(),
        cap: fonts.cap_ratio(),
        line_height: 1.2,
    };
    ResolveEnv {
        is_root: false,
        is_mathml: false,
        viewport_width: media.viewport_width(),
        viewport_height: media.viewport_height(),
        container_width: media.viewport_width(),
        container_height: media.viewport_height(),
        sibling_index: 1,
        sibling_count: 1,
        element_id: 0,
        dark_mode: media.prefers_dark_color_scheme(),
        root_font_size: fonts.root_font_size(),
        ch_ratio: metrics.ch,
        ex_ratio: metrics.ex,
        ic_ratio: metrics.ic,
        cap_ratio: metrics.cap,
        fonts,
        font_relative: false,
        root_metrics: metrics,
        body_color: None,
    }
}

/// The `color` of the nearest `body` ancestor, for `-moz-inherit-from-body`.
fn body_color<D: DomView>(
    dom: &D,
    styles: &DocumentStyles,
    node: NodeId,
) -> Option<crate::computed::ColorRef> {
    let mut current = Some(node);
    while let Some(at) = current {
        if dom.tag_name(at) == Some("body") {
            let style = styles.style_for(at.as_usize());
            if style == StyleId::INITIAL {
                return None;
            }
            return Some(styles.pool.paint(styles.pool.get(style).paint).color);
        }
        current = dom.parent(at);
    }
    None
}

const NO_CONTAINER: u32 = u32::MAX;

/// Nearest stack indices of an active container name for each requirement bit mask.
#[derive(Clone, Copy)]
struct ContainerName {
    nearest: [u32; 16],
}

impl ContainerName {
    const EMPTY: Self = Self {
        nearest: [NO_CONTAINER; 16],
    };
}

#[derive(Clone, Copy)]
struct ContainerEntry {
    node: NodeId,
    nearest: [u32; 16],
    style: StyleId,
    name_undo: u32,
}

/// Query capability bits of a container type: inline size, size, scroll-state and anchored.
fn container_caps(kind: u8) -> u8 {
    let mut caps = 0;
    if kind & CONTAINER_TYPE_INLINE_SIZE != 0 {
        caps |= ContainerRequirement::INLINE_SIZE.bits();
    }
    if kind & CONTAINER_TYPE_SIZE != 0 {
        caps |= ContainerRequirement::SIZE.bits();
    }
    if kind & CONTAINER_TYPE_SCROLL_STATE != 0 {
        caps |= ContainerRequirement::SCROLL_STATE.bits();
    }
    if kind & CONTAINER_TYPE_ANCHORED != 0 {
        caps |= ContainerRequirement::ANCHORED.bits();
    }
    caps
}

const POS_SHADOW_BIT: u8 = 1 << 5; // Bit 5 of `pos_bits` marks a shadow-tree node.
const POS_RTL_BIT: u8 = 1 << 6; // Bit 6 is the `:dir()` answer, set only for sheets that ask.

/// The root node of the tree `node` sits in: the document root or a shadow root.
pub(crate) fn tree_root<D: DomView>(dom: &D, node: NodeId) -> NodeId {
    if !dom.is_element(node) && dom.parent(node).is_some_and(|p| dom.is_element(p)) {
        return node;
    }
    let mut current = node;
    loop {
        match dom.parent(current) {
            Some(parent) if dom.is_element(parent) => current = parent,
            Some(parent) => return parent,
            None => return current,
        }
    }
}

/// How many shadow boundaries separate the tree rooted at `tree` from the document.
pub(crate) fn tree_depth<D: DomView>(dom: &D, tree: NodeId) -> u8 {
    let mut depth = 0u8;
    let mut current = tree;
    while !dom.is_element(current) && dom.parent(current).is_some_and(|host| dom.is_element(host)) {
        depth = depth.saturating_add(1).min(254);
        let Some(host) = dom.parent(current) else {
            break;
        };
        current = tree_root(dom, host);
    }
    depth
}

/// Whether `ops` contains a `:host()` or `:host-context()` pseudo-class.
fn has_host_pseudo(ops: &[SelectorOp]) -> bool {
    ops.iter().any(|op| match op {
        SelectorOp::Pseudo(PseudoClass::Host(_) | PseudoClass::HostContext(_)) => true,
        _ => nested_selector_list(op)
            .is_some_and(|list| list.iter().any(|sel| has_host_pseudo(&sel.ops))),
    })
}

/// Whether `ops` contains a `::part()` op, so a rule reaches into a shadow tree.
fn has_part_op(ops: &[SelectorOp]) -> bool {
    ops.iter().any(|op| match op {
        SelectorOp::Part(_) => true,
        _ => nested_selector_list(op)
            .is_some_and(|list| list.iter().any(|sel| has_part_op(&sel.ops))),
    })
}

/// The host of the shadow tree `node` sits in directly.
fn direct_shadow_host<D: DomView>(dom: &D, node: NodeId) -> Option<NodeId> {
    if !dom.has_shadow_roots() {
        return None;
    }
    let mut current = node;
    let host = loop {
        match dom.parent(current) {
            Some(parent) if dom.is_element(parent) => current = parent,
            Some(parent) if parent != dom.root() => break dom.parent(parent)?,
            Some(_) => return None,
            None if current == dom.root() => return None,
            None => break dom.flat_parent(current)?,
        }
    };
    dom.is_element(host).then_some(host)
}

/// Whether `node` is exposed as a part to the rules of the tree rooted at `tree`.
fn part_visible_in_tree<D: DomView>(dom: &D, node: NodeId, tree: NodeId) -> bool {
    if !dom.has_shadow_roots() || dom.attr_value(node, "part").is_none() {
        return false;
    }
    let Some(mut host) = direct_shadow_host(dom, node) else {
        return false;
    };
    loop {
        if tree_root(dom, host) == tree {
            return true;
        }
        let Some(value) = dom.attr_value(host, "exportparts") else {
            return false;
        };
        if value.trim_ascii().is_empty() {
            return false;
        }
        let Some(next) = direct_shadow_host(dom, host) else {
            return false;
        };
        host = next;
    }
}

/// Key fields shared by the share and equivalence caches.
#[derive(Clone, Copy)]
struct ContextKey {
    parent_equiv: u32,
    parent_facts: ParentFacts,
    state: ElementState,
    lang_hash: u64,
    attr_hash: u64,
    pos_bits: u8,
    container_chain: u32,
}

#[derive(Clone, Copy)]
struct ShareKey {
    ctx: ContextKey,
    parent_style: StyleId,
    /// Tag, id and classes, with the presentation attributes of an SVG element.
    fingerprint: u64,
    inline_hash: u64,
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
    const INLINE_ATTR: u8 = 1 << 6;

    #[allow(clippy::too_many_arguments)]
    fn new(
        is_document_root: bool,
        equiv_shareable: bool,
        shareable: bool,
        has_hints: bool,
        has_children: bool,
        sibling_values: bool,
        inline_attr: bool,
    ) -> Self {
        let bits = u8::from(is_document_root)
            | (u8::from(equiv_shareable) << 1)
            | (u8::from(shareable) << 2)
            | (u8::from(has_hints) << 3)
            | (u8::from(has_children) << 4)
            | (u8::from(sibling_values) << 5)
            | (u8::from(inline_attr) << 6);
        Self(bits)
    }

    fn has(self, bit: u8) -> bool {
        self.0 & bit != 0
    }
}

/// Attribute lookup for one element's attr() substitution.
struct ElementAttrLookup<'a, D: DomView> {
    dom: &'a D,
    node: NodeId,
}

impl<D: DomView> ElementAttrs for ElementAttrLookup<'_, D> {
    fn get(&self, name: &str) -> Option<&str> {
        let value = self.dom.attr_value(self.node, name)?;
        if self.dom.namespace(self.node) == crate::dom::NamespaceId::Html {
            return Some(value);
        }
        // Attribute names are case-sensitive outside HTML; attr_value() ignores case.
        let mut exact = false;
        let listed = self
            .dom
            .for_each_attr_name(self.node, |attr| exact |= attr == name);
        (exact || !listed).then_some(value)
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
    /// The inline style calls attr(), so its declarations depend on attributes.
    inline_attr: bool,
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

/// Sentinel style id for an absent pseudo-element style in a share entry.
const NO_STYLE: StyleId = StyleId(u32::MAX);

#[derive(Clone, Copy)]
struct ShareEntry {
    key: ShareKey,
    node: NodeId,
    style: StyleId,
    equiv_id: u32,
    before: StyleId,
    after: StyleId,
    marker: StyleId,
}

/// Key fields of a match-cache entry, before its arena span is known.
#[derive(Clone, Copy)]
struct MatchKey<'a> {
    hash: u64,
    extra: u64,
    container_chain: u32,
    parent_style: StyleId,
    node: NodeId,
    flags: u16,
    matched: &'a [(u32, u16)],
}

/// Entry flag: a lookup also compares the two nodes' inline style text and SVG hints.
const MATCH_FLAG_COMPARE_NODE: u16 = 1 << 1;
/// Shift of the pseudo element slot in the entry flags.
const MATCH_FLAG_PSEUDO_SHIFT: u8 = 2;
/// Entry flag: the node lives inside a shadow tree.
const MATCH_FLAG_SHADOW: u16 = 1 << 4;
/// Entry flag: the slot is unused; keys never set it, so lookups reject it.
const MATCH_FLAG_EMPTY: u16 = 1 << 7;
/// Shift of the packed parent facts in the entry flags.
const MATCH_FLAG_PARENT_SHIFT: u8 = 8;

/// Entry flags for a match-cache key: parent facts, node comparison and pseudo slot.
fn match_flags(parent: ParentFacts, compare_node: bool, pseudo_slot: u8, shadow_depth: u8) -> u16 {
    let mut flags = u16::from(pseudo_slot) << MATCH_FLAG_PSEUDO_SHIFT;
    flags |= u16::from(parent.raw()) << MATCH_FLAG_PARENT_SHIFT;
    if compare_node {
        flags |= MATCH_FLAG_COMPARE_NODE;
    }
    if shadow_depth != 0 {
        flags |= MATCH_FLAG_SHADOW | (u16::from(shadow_depth.min(3)) << 5);
    }
    flags
}

#[derive(Clone, Copy)]
struct MatchEntry {
    extra: u64,
    container_chain: u32,
    hash: u64,
    parent_style: StyleId,
    node: NodeId,
    style: StyleId,
    match_start: u32,
    match_len: u16,
    flags: u16,
}

impl MatchEntry {
    const EMPTY: Self = Self {
        extra: 0,
        container_chain: 0,
        hash: 0,
        parent_style: StyleId::INITIAL,
        node: NodeId(0),
        style: StyleId::INITIAL,
        match_start: 0,
        match_len: 0,
        flags: MATCH_FLAG_EMPTY,
    };
}

/// Direct-mapped match cache with one arena of canonical matched lists.
#[derive(Default)]
struct MatchTable {
    entries: Box<[MatchEntry]>,
    arena: Vec<(u32, u16)>,
    mask: usize,
    dirty: bool,
}

impl MatchTable {
    /// Sizes the table for a pass, keeping the allocation when the size matches.
    fn prepare(&mut self, len: usize) {
        reset_cache_slots(&mut self.entries, len, MatchEntry::EMPTY);
        self.mask = len.saturating_sub(1);
        self.arena.clear();
        self.dirty = false;
    }

    /// Drops every entry after the root font size changed.
    #[cold]
    #[inline(never)]
    fn reset(&mut self) {
        if self.dirty {
            self.entries.fill(MatchEntry::EMPTY);
            self.dirty = false;
        }
    }

    /// Returns the cached style when the entry, its flags and its arena span all match.
    #[inline(never)]
    fn lookup<D: DomView>(&self, dom: &D, key: &MatchKey<'_>) -> Option<StyleId> {
        let slot = (key.hash as usize) & self.mask;
        let mut entry = self.entries.get(slot)?;
        if entry.hash != key.hash {
            entry = self.entries.get(slot ^ 1)?;
        }
        let start = entry.match_start as usize;
        let end = start + entry.match_len as usize;
        // An empty entry has a flag that no key has.
        if entry.hash != key.hash
            || entry.parent_style != key.parent_style
            || entry.flags != key.flags
            || entry.extra != key.extra
            || entry.container_chain != key.container_chain
            || self.arena.get(start..end) != Some(key.matched)
        {
            return None;
        }
        if key.flags & MATCH_FLAG_COMPARE_NODE != 0
            && (dom.inline_style(entry.node) != dom.inline_style(key.node)
                || dom.inline_style_base(entry.node) != dom.inline_style_base(key.node)
                || !same_hint_attrs(dom, entry.node, key.node))
        {
            return None;
        }
        Some(entry.style)
    }

    /// Stores the matched list and its style unless the arena or the slot is full.
    #[cold]
    #[inline(never)]
    fn store(&mut self, key: MatchKey<'_>, style: StyleId) {
        if self.arena.len() + key.matched.len() > ARENA_CAP {
            return;
        }
        let Ok(match_len) = u16::try_from(key.matched.len()) else {
            return;
        };
        let slot = (key.hash as usize) & self.mask;
        let target = if self
            .entries
            .get(slot)
            .is_some_and(|entry| entry.flags & MATCH_FLAG_EMPTY != 0)
        {
            slot
        } else {
            slot ^ 1
        };
        let Some(slot) = self.entries.get_mut(target) else {
            return;
        };
        let match_start = self.arena.len() as u32;
        self.arena.extend_from_slice(key.matched);
        *slot = MatchEntry {
            extra: key.extra,
            container_chain: key.container_chain,
            hash: key.hash,
            parent_style: key.parent_style,
            node: key.node,
            style,
            match_start,
            match_len,
            flags: key.flags,
        };
        self.dirty = true;
    }
}

#[derive(Clone, Copy)]
struct EquivEntry {
    hash: u32,
    ctx: ContextKey,
    style: StyleId,
    node: NodeId,
    equiv_id: u32,
}

#[cfg(target_arch = "wasm32")]
const _: () = {
    assert!(std::mem::size_of::<ShareEntry>() == 80);
    assert!(std::mem::size_of::<Option<ShareEntry>>() == 80);
    assert!(std::mem::size_of::<EquivEntry>() == 48);
    assert!(std::mem::size_of::<Option<EquivEntry>>() == 48);
    assert!(std::mem::size_of::<MatchEntry>() == 40);
};

struct Frame {
    parent_style: StyleId,
    parent_equiv: u32,
    parent_facts: ParentFacts,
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
    /// The frame's node lives inside a shadow tree.
    in_shadow_tree: bool,
    /// The frame is inside a SelfOnly prune branch.
    pruned: bool,
    /// Visit only element children whose old style depends on a parent value.
    flagged_only: bool,
}

impl Frame {
    /// Frame for a node with document-root defaults: initial parent style, depth one.
    fn new(node: NodeId) -> Self {
        Self::child_of(
            StyleId::INITIAL,
            1,
            ParentFacts::PLAIN,
            AncestorFilter::new(),
            Some(node),
            1,
            0,
            0,
            false,
            false,
            false,
            0,
            false,
        )
    }

    /// Frame for `next` under an ancestor context, with zeroed per-node scratch.
    #[allow(clippy::too_many_arguments)]
    fn child_of(
        parent_style: StyleId,
        parent_equiv: u32,
        parent_facts: ParentFacts,
        filter: AncestorFilter,
        next: Option<NodeId>,
        depth: u32,
        scope_undo_len: usize,
        container_undo_len: usize,
        anc_structural: bool,
        parent_structural: bool,
        table_has_cellpadding: bool,
        elem_count: u32,
        in_shadow_tree: bool,
    ) -> Self {
        Self {
            parent_style,
            parent_equiv,
            parent_facts,
            filter,
            sibling_bloom: AncestorFilter::new(),
            next,
            depth,
            scope_undo_len,
            container_undo_len,
            anc_structural,
            parent_structural,
            table_has_cellpadding,
            elem_index: 0,
            elem_count,
            in_shadow_tree,
            pruned: false,
            flagged_only: false,
        }
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn push_frame(
    stack: &mut Vec<Frame>,
    parent_style: StyleId,
    parent_equiv: u32,
    parent_facts: ParentFacts,
    filter: AncestorFilter,
    node: NodeId,
    depth: u32,
    scope_undo_len: usize,
    container_undo_len: usize,
    anc_structural: bool,
    table_has_cellpadding: bool,
    parent_structural: bool,
    elem_count: u32,
    in_shadow_tree: bool,
) {
    stack.push(Frame::child_of(
        parent_style,
        parent_equiv,
        parent_facts,
        filter,
        Some(node),
        depth,
        scope_undo_len,
        container_undo_len,
        anc_structural,
        parent_structural,
        table_has_cellpadding,
        elem_count,
        in_shadow_tree,
    ));
}

/// Element state with visited links matched and shared as plain links.
fn shareable_node_state<D: DomView>(dom: &D, node: NodeId) -> ElementState {
    let raw = dom.element_state(node);
    if raw.contains(ElementState::VISITED) {
        ElementState((raw.0 & !ElementState::VISITED.0) | ElementState::LINK.0)
    } else {
        raw
    }
}

/// Bloom of the element siblings that precede `node`.
fn preceding_sibling_bloom<D: DomView>(dom: &D, node: NodeId) -> AncestorFilter {
    let mut bloom = AncestorFilter::new();
    let mut prev = dom.prev_sibling(node);
    while let Some(sibling) = prev {
        prev = dom.prev_sibling(sibling);
        if !dom.is_element(sibling) {
            continue;
        }
        if let Some(tag) = dom.tag_name(sibling) {
            bloom.push_str(tag);
        }
        if let Some(id) = dom.id_str(sibling) {
            bloom.push_str(id);
        }
        dom.for_each_class(sibling, &mut |class| bloom.push_str(class));
    }
    bloom
}

/// Ancestor context of a restyle root: parent style, filter and structural flags.
struct RestyleRoot {
    parent_style: StyleId,
    parent_facts: ParentFacts,
    filter: AncestorFilter,
    depth: u32,
    anc_structural: bool,
    parent_structural: bool,
    table_has_cellpadding: bool,
    in_shadow_tree: bool,
}

/// A contents box passes its parent's facts down instead of starting new ones, and a plain
/// inline box in a ruby box still makes its children inline-level.
#[inline]
fn parent_facts_for_child(pool: &StylePool, style: StyleId, parent: ParentFacts) -> ParentFacts {
    let boxed = pool.get(style);
    if boxed.display == DisplayMode::Contents {
        return parent;
    }
    let facts = ParentFacts::from_style(boxed);
    let inline_flow = matches!(
        boxed.display,
        DisplayMode::Inline | DisplayMode::InlineListItem
    );
    if inline_flow && parent.is_ruby() {
        return facts.in_ruby();
    }
    facts
}

/// Tags whose `display: contents` computes to `none`; replaced and form controls.
fn contents_computes_none(tag: Option<&str>) -> bool {
    matches!(
        tag,
        Some(
            "meter"
                | "progress"
                | "img"
                | "input"
                | "textarea"
                | "select"
                | "canvas"
                | "video"
                | "audio"
                | "object"
                | "embed"
                | "br"
                | "wbr"
                | "iframe"
        )
    )
}

/// The outer svg element is replaced; nested svg elements are not.
fn is_outer_svg<D: DomView>(dom: &D, node: NodeId, tag: Option<&str>) -> bool {
    tag == Some("svg")
        && dom.namespace(node) == crate::dom::NamespaceId::Svg
        && dom
            .parent(node)
            .is_none_or(|parent| dom.namespace(parent) != crate::dom::NamespaceId::Svg)
}

/// `display: contents` computes to `none` on replaced and form elements.
#[inline]
fn contents_display<D: DomView>(
    dom: &D,
    node: NodeId,
    style: StyleId,
    pool: &mut StylePool,
) -> StyleId {
    if pool.get(style).display != DisplayMode::Contents {
        return style;
    }
    let tag = dom.tag_name(node);
    if !contents_computes_none(tag) && !is_outer_svg(dom, node, tag) {
        return style;
    }
    let mut boxed = *pool.get(style);
    boxed.display = DisplayMode::None;
    pool.intern_box_ref(&boxed)
}

fn container_info(pool: &StylePool, style: StyleId) -> Option<(u8, FontFamilyId)> {
    let rare = pool.rare_layout(pool.get(style).rare_layout);
    let kind = rare.container_type;
    let names = rare.container_name;
    let is_normal = kind == CONTAINER_TYPE_NORMAL;
    let has_name = names != FontFamilyId(0) && !pool.font_families(names).is_empty();
    (!is_normal || has_name).then_some((kind, names))
}

/// Ancestor container a query resolves against: outer `None` fails the query, `Some(None)`
/// is an unnamed style query that reads the direct parent.
#[inline(never)]
fn select_container(
    stack: &[ContainerEntry],
    names: &TextMap<String, ContainerName>,
    requirement: ContainerRequirement,
    query_name: Option<&str>,
) -> Option<Option<ContainerEntry>> {
    let bits = requirement.bits() as usize;
    if let Some(name) = query_name {
        let entry = names.get(name)?;
        let index = entry.nearest[bits];
        if index == NO_CONTAINER {
            return None;
        }
        return stack.get(index as usize).copied().map(Some);
    }
    if requirement == ContainerRequirement::STYLE_ONLY {
        return Some(None);
    }
    let last = stack.last()?;
    let index = last.nearest[bits];
    if index == NO_CONTAINER {
        return None;
    }
    stack.get(index as usize).copied().map(Some)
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

/// Builds a resolver with a private cache for one standalone style resolution.
fn standalone_resolver<'a, 'e: 'a, D: DomView>(
    dom: &'a D,
    index: &'a RuleIndex,
    env: ResolveEnv<'e>,
    limits: &'a StyleLimits,
) -> Resolver<'a, D> {
    Resolver::new_incremental_cached(dom, index, limits, env, dom.is_quirks_mode(), None)
}

struct Resolver<'a, D: DomView> {
    dom: &'a D,
    index: &'a RuleIndex,
    limits: &'a StyleLimits,
    env: ResolveEnv<'a>,
    has_font_relative: bool,
    /// The document element's style once it is known, for units of the root font.
    root_style: Option<StyleId>,
    metrics_used: Cell<bool>,
    quirks: bool,
    /// Persistent lazy-declaration caches and per-pass scratch, handed back on finish.
    cache: RestyleCache,
    seen_gen: u32,
    attr_memo: AttrMemo<'a>,
    share_mask: usize,
    match_cache: MatchCache,
    is_restyle: bool,
    /// Root font size when the current restyle pass started.
    root_font_size_start: f32,
    /// A container box in this pass changed, so all descendants restyle.
    container_changed: bool,
    next_equiv: u32,
    doc_state_mask: ElementState,
    doc_bloom: Option<AncestorFilter>,
    /// Innermost container's node id plus one, or zero. It fixes the whole chain exactly.
    container_chain_id: u32,
    current_depth: u32,
    has_scopes: bool,
    has_lazy_rules: bool,
    track_ancestor_filter: bool,
    /// Tree root and shadow depth of each sheet, empty without shadow sheets.
    sheet_trees: Vec<(NodeId, u8)>,
    /// A declaration seen in this pass calls sibling-index() or sibling-count().
    saw_sibling_value: bool,
    /// A rule with attr() matched the current element or its pseudo-elements, so its style
    /// depends on attributes the share key does not hold and must not be shared.
    saw_attr: bool,
    /// Which highlight colours the last pseudo-element cascade set.
    pseudo_sets: PseudoSets,
}

/// Whether a pseudo-element's rules set `color` and `background-color`.
#[derive(Clone, Copy, Default)]
struct PseudoSets {
    color: bool,
    background: bool,
}

impl<'a, D: DomView> Resolver<'a, D> {
    fn new_with_presence<'e: 'a>(
        dom: &'a D,
        index: &'a RuleIndex,
        limits: &'a StyleLimits,
        env: ResolveEnv<'e>,
        quirks: bool,
        presence: DocPresence,
    ) -> Self {
        Self::new_inner(dom, index, limits, env, quirks, Some(presence), None)
    }

    fn new_with_presence_cached<'e: 'a>(
        dom: &'a D,
        index: &'a RuleIndex,
        limits: &'a StyleLimits,
        env: ResolveEnv<'e>,
        quirks: bool,
        presence: DocPresence,
        cache: RestyleCache,
    ) -> Self {
        Self::new_inner(dom, index, limits, env, quirks, Some(presence), Some(cache))
    }

    fn new_incremental_cached<'e: 'a>(
        dom: &'a D,
        index: &'a RuleIndex,
        limits: &'a StyleLimits,
        env: ResolveEnv<'e>,
        quirks: bool,
        cache: Option<RestyleCache>,
    ) -> Self {
        Self::new_inner(dom, index, limits, env, quirks, None, cache)
    }

    fn new_inner<'e: 'a>(
        dom: &'a D,
        index: &'a RuleIndex,
        limits: &'a StyleLimits,
        env: ResolveEnv<'e>,
        quirks: bool,
        presence: Option<DocPresence>,
        cache: Option<RestyleCache>,
    ) -> Self {
        let has_font_relative = contains_font_relative_unit(&index.decl_arena)
            || contains_font_relative_unit(&index.lazy_decl_arena);
        let mut env = env;
        env.font_relative = has_font_relative;
        env.root_metrics = FontRelativeMetrics {
            ch: env.ch_ratio,
            ex: env.ex_ratio,
            ic: env.ic_ratio,
            cap: env.cap_ratio,
            line_height: 1.2,
        };
        let (doc_state_mask, doc_bloom, cache_node_hint) = match presence {
            Some(p) => (p.state_mask, p.bloom, dom.node_count()),
            None => (ElementState(!ElementState::VISITED.0), None, 16),
        };
        let caps = cache_caps(
            cache_node_hint,
            index.author_rule_count as usize,
            index.has_pseudo_rules,
        );
        let mut cache = cache.unwrap_or_default();
        cache.prepare(index, &caps);
        let saw_sibling_value = cache.index_sibling_values;
        let has_author_rules = index.has_owned_sheets() || index.has_author_rules();
        let sheet_trees = if dom.has_shadow_roots() && has_author_rules {
            index.sheet_tree_roots(dom)
        } else {
            Vec::new()
        };
        Self {
            dom,
            index,
            limits,
            env,
            has_font_relative,
            root_style: None,
            metrics_used: Cell::new(false),
            quirks,
            cache,
            seen_gen: 0,
            attr_memo: AttrMemo::default(),
            share_mask: caps.share - 1,
            match_cache: MatchCache::default(),
            is_restyle: false,
            root_font_size_start: 0.0,
            container_changed: false,
            next_equiv: 2,
            doc_state_mask,
            doc_bloom,
            container_chain_id: 0,
            current_depth: 0,
            has_scopes: !index.scopes.is_empty(),
            has_lazy_rules: index.has_lazy_rules,
            track_ancestor_filter: index.track_ancestor_filter,
            sheet_trees,
            saw_sibling_value,
            saw_attr: false,
            pseudo_sets: PseudoSets::default(),
        }
    }

    /// Shadow depth of `node`'s tree for the match cache flags.
    fn node_shadow_depth(&self, node: NodeId, in_shadow_tree: bool) -> u8 {
        if self.sheet_trees.is_empty() {
            u8::from(in_shadow_tree)
        } else {
            tree_depth(self.dom, tree_root(self.dom, node))
        }
    }

    /// Whether `node` can match the `:root` and `:host` rules, which share a bucket.
    fn reads_root_rules(&self, node: NodeId) -> bool {
        let dom = self.dom;
        dom.parent(node)
            .is_none_or(|parent| !dom.is_element(parent))
            || (!self.sheet_trees.is_empty() && dom.shadow_host(node).is_some())
    }

    /// Whether an author rule of `rule_tree` may match `node` in `node_tree`.
    fn shadow_rule_matches(
        &self,
        node: NodeId,
        node_tree: NodeId,
        rule: &IndexedRule,
        rule_tree: NodeId,
    ) -> bool {
        let dom = self.dom;
        let doc_root = dom.root();
        let slotted =
            rule.selector.pseudo_element == Some(PseudoElement::Slotted) || rule.selector.slotted;
        if slotted {
            return rule_tree != doc_root
                && dom
                    .assigned_slot(node)
                    .is_some_and(|slot| tree_root(dom, slot) == rule_tree);
        }
        let has_part = has_part_op(&rule.selector.ops);
        if rule_tree == doc_root {
            return node_tree == doc_root || has_part;
        }
        if node_tree == rule_tree {
            return true;
        }
        if has_host_pseudo(&rule.selector.ops) {
            return dom.parent(rule_tree) == Some(node);
        }
        has_part && part_visible_in_tree(dom, node, rule_tree)
    }

    fn into_restyle_cache(self) -> RestyleCache {
        self.cache
    }

    fn env_with_container(
        &self,
        node: NodeId,
        known_siblings: Option<(u32, u32)>,
    ) -> ResolveEnv<'a> {
        let mut env = self.env;
        env.element_id = node.0;
        env.is_mathml = self.dom.namespace(node) == crate::dom::NamespaceId::MathMl;
        if let Some((index, count)) = known_siblings {
            env.sibling_index = index;
            env.sibling_count = count;
        } else if self.saw_sibling_value {
            let (index, count) = sibling_index_and_count(self.dom, node);
            env.sibling_index = index;
            env.sibling_count = count;
        }
        // Width units need an inline-size container, height units one that also contains height.
        let stack = &self.cache.container_stack;
        let last = stack.last();
        let inline_bits = ContainerRequirement::INLINE_SIZE.bits() as usize;
        let size_bits = ContainerRequirement::SIZE.bits() as usize;
        let inline = last.and_then(|entry| stack.get(entry.nearest[inline_bits] as usize));
        let size = last.and_then(|entry| stack.get(entry.nearest[size_bits] as usize));
        env.container_width = inline
            .and_then(|entry| self.dom.container_size(entry.node))
            .map_or(env.viewport_width, |(width, _)| width);
        env.container_height = size
            .and_then(|entry| self.dom.container_size(entry.node))
            .map_or(env.viewport_height, |(_, height)| height);
        env
    }

    fn push_container(&mut self, node: NodeId, pool: &StylePool, style: StyleId) {
        let Some((kind, names)) = container_info(pool, style) else {
            return;
        };
        self.container_chain_id = node.0.saturating_add(1);
        let stack = &mut self.cache.container_stack;
        let index = stack.len() as u32;
        let caps = container_caps(kind);
        let mut nearest = stack
            .last()
            .map_or([NO_CONTAINER; 16], |entry| entry.nearest);
        for (mask, slot) in nearest.iter_mut().enumerate() {
            let bit = mask as u8;
            if caps & bit == bit {
                *slot = index;
            }
        }
        let name_undo = self.cache.container_name_undo.len() as u32;
        for name in pool.font_families(names) {
            let old = self.cache.container_names.get(name).copied();
            let mut next = old.unwrap_or(ContainerName::EMPTY);
            for (mask, slot) in next.nearest.iter_mut().enumerate() {
                let bit = mask as u8;
                if caps & bit == bit {
                    *slot = index;
                }
            }
            self.cache.container_names.insert(name.clone(), next);
            self.cache.container_name_undo.push((name.clone(), old));
        }
        stack.push(ContainerEntry {
            node,
            nearest,
            style,
            name_undo,
        });
    }

    fn pop_containers_to(&mut self, target: usize) {
        if self.cache.container_stack.len() <= target {
            return;
        }
        while self.cache.container_stack.len() > target {
            let Some(entry) = self.cache.container_stack.pop() else {
                break;
            };
            while self.cache.container_name_undo.len() > entry.name_undo as usize {
                let Some((name, old)) = self.cache.container_name_undo.pop() else {
                    break;
                };
                if let Some(value) = old {
                    self.cache.container_names.insert(name, value);
                } else {
                    self.cache.container_names.remove(&name);
                }
            }
        }
        let innermost = self.cache.container_stack.last();
        self.container_chain_id = innermost.map_or(0, |entry| entry.node.0.saturating_add(1));
    }

    /// Pushes one matched rule's declarations, keyed by origin, layer, specificity and hops.
    #[inline]
    fn push_rule_winners(
        &mut self,
        index: &RuleIndex,
        rule_idx: usize,
        hops: u16,
        page_look: &mut bool,
    ) {
        let Some(meta) = index.rule_meta.get(rule_idx) else {
            return;
        };
        let lazy_range = match self.cache.lazy_ranges.get(rule_idx) {
            Some(&range) if range.0 != u32::MAX => Some(range),
            _ => None,
        };
        let (decls, base) = match lazy_range {
            Some((start, len)) => {
                let end = (start as usize).saturating_add(len as usize);
                let decls = self
                    .cache
                    .lazy_decls
                    .get(start as usize..end)
                    .unwrap_or(&[]);
                (decls, src_handle(SRC_LAZY, start))
            }
            None => {
                let start = meta.decl_start as usize;
                let end = start.saturating_add(meta.decl_len as usize);
                let decls = index.decls.get(start..end).unwrap_or(&[]);
                (decls, src_handle(SRC_EAGER, meta.decl_start))
            }
        };
        if matches!(meta.origin, Origin::Author | Origin::Inline) {
            let arena: &str = if lazy_range.is_some() {
                &self.cache.decl_arena
            } else {
                &index.decl_arena
            };
            *page_look |= decls
                .iter()
                .any(|decl| declaration_sets_page_look(decl, arena));
        }
        let specificity = meta.specificity;
        let layer_rank = index.layer_rank(meta.layer);
        let sheet_rank = index.sheet_rank(meta.sheet_slot());
        let context_depth = self
            .sheet_trees
            .get(meta.sheet_slot() as usize)
            .map_or(0, |&(_, depth)| depth);
        let normal = CascadeKey::new(
            meta.origin,
            false,
            layer_rank,
            hops,
            specificity,
            meta.source_order,
        )
        .with_sheet_rank(sheet_rank)
        .with_tree_context(context_depth);
        let important = CascadeKey::new(
            meta.origin,
            true,
            layer_rank,
            hops,
            specificity,
            meta.source_order,
        )
        .with_sheet_rank(sheet_rank)
        .with_tree_context(context_depth);
        self.cache.winners.reserve(decls.len());
        let mut src = base;
        for decl in decls {
            self.cache.winners.push(WinnerEntry {
                key: if decl.important { important } else { normal },
                compiled: decl.compiled,
                src,
                property: decl.property,
                border_image_reset: decl.border_image_reset,
            });
            src = src.wrapping_add(1);
        }
    }

    fn ensure_rule_decls(&mut self, rule_idx: usize) {
        if self
            .cache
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
        let new_start = self.cache.lazy_decls.len() as u32;
        let index = self.index;
        let base = index.custom_names.len() as u32;
        let mut custom = CustomNameSink::new(
            &mut self.cache.lazy_custom_names,
            base,
            &mut self.cache.decl_arena,
        );
        custom.may_call = index
            .rule_meta
            .get(rule_idx)
            .is_none_or(|meta| meta.may_call());
        index.compile_lazy_decls(
            raw,
            self.limits,
            &mut self.cache.scratch_shorthand,
            &mut self.cache.lazy_decls,
            &mut custom,
        );
        let len = (self.cache.lazy_decls.len() as u32).saturating_sub(new_start);
        if self.cache.lazy_ranges.len() <= rule_idx {
            // One slot per rule is the final size, so the table is allocated once.
            let ranges = &mut self.cache.lazy_ranges;
            ranges.reserve_exact(index.rules.len().saturating_sub(ranges.len()));
            ranges.resize(rule_idx + 1, (u32::MAX, 0));
        }
        if let Some(range) = self.cache.lazy_ranges.get_mut(rule_idx) {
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
        self.walk_subtree(Frame::new(root), &mut styles);
        styles.font_metrics_used |= self.metrics_used.get();
        styles.pool.remember_retained_base();
        styles.pseudo_sweep_at = styles.pseudo_styles.len();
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
            let dom = self.dom;
            if frame.flagged_only && dom.is_element(node) {
                let old = styles.node_styles.get(node.as_usize()).copied();
                let flagged = old.is_some_and(|id| {
                    styles.pool.get(id).flags & FLAG_PARENT_DEPENDENT_NON_INHERITED != 0
                });
                if !flagged {
                    frame.elem_index = frame.elem_index.saturating_add(1);
                    frame.next = dom.next_sibling(node);
                    continue;
                }
            }
            if has_scopes {
                self.pop_scopes_to(frame.scope_undo_len);
                frame.scope_undo_len = self.cache.scope_undo.len();
            }
            self.pop_containers_to(frame.container_undo_len);
            frame.container_undo_len = self.cache.container_stack.len();
            let is_element = self.dom.is_element(node);
            let in_shadow_tree = frame.in_shadow_tree;
            if is_element {
                frame.elem_index = frame.elem_index.saturating_add(1);
            }
            let (depth, filter, sibling_bloom) = (frame.depth, frame.filter, frame.sibling_bloom);
            let known_siblings =
                (frame.elem_count > 0).then_some((frame.elem_index, frame.elem_count));
            let pushed =
                has_scopes && is_element && self.enter_scopes(node, depth, filter, in_shadow_tree);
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
        let mut chain = std::mem::take(&mut self.cache.ancestor_chain);
        if self.cache.ancestor_parent != parent_node {
            chain.clear();
            let mut current = parent_node;
            while let Some(node) = current {
                chain.push(node);
                current = dom.parent(node);
            }
            self.cache.ancestor_parent = parent_node;
        }
        // A shadow root has no style of its own: its children inherit from the host.
        let parent_style = chain
            .iter()
            .find(|&&node| dom.is_element(node))
            .map_or(StyleId::INITIAL, |node| styles.style_for(node.as_usize()));
        if let Some(&node) = chain.iter().rev().find(|&&node| dom.is_element(node)) {
            let id = styles.style_for(node.as_usize());
            self.root_style = Some(id);
            let boxed = styles.pool.get(id);
            let zoom = styles.pool.effective_zoom(id);
            let ratio = if self.has_font_relative {
                let fonts = self.env.fonts;
                self.metrics_used.set(true);
                let metrics = apply::box_metrics(fonts, &styles.pool, boxed);
                self.env.root_metrics = metrics;
                metrics.line_height
            } else {
                1.2
            };
            let font_size = boxed.font_size;
            let line_height = line_height_or_fallback_ratio(boxed, zoom, ratio);
            self.env.root_font_size = unzoom_root(font_size, zoom);
            styles.pool.root_line_height = unzoom_root(line_height, zoom);
        } else {
            styles.pool.root_line_height = crate::computed::INITIAL_ROOT_LINE_HEIGHT;
        }
        let parent_facts = chain
            .iter()
            .rev()
            .filter(|&&node| dom.is_element(node))
            .fold(ParentFacts::PLAIN, |facts, &node| {
                parent_facts_for_child(&styles.pool, styles.style_for(node.as_usize()), facts)
            });
        self.cache.container_stack.clear();
        self.container_chain_id = 0;
        let mut filter = AncestorFilter::new();
        let mut lower = String::new();
        let mut table_has_cellpadding = false;
        let mut chain_structural = false;
        let mut parent_structural = false;
        let mut chain_in_shadow = false;
        for (index, &node) in chain.iter().rev().enumerate() {
            let depth = index as u32 + 1;
            let is_element = dom.is_element(node);
            let is_shadow_root = !is_element && dom.parent(node).is_some_and(|p| dom.is_element(p));
            chain_in_shadow |= is_shadow_root;
            if is_element {
                let style = styles.style_for(node.as_usize());
                self.push_container(node, &styles.pool, style);
                if self.has_scopes {
                    if chain_in_shadow {
                        self.set_path_node(node, depth);
                    }
                    self.enter_scopes(node, depth, filter, chain_in_shadow);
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
            } else if is_shadow_root {
                filter = AncestorFilter::new();
                chain_structural = false;
                table_has_cellpadding = false;
                if self.has_scopes {
                    self.clear_scopes();
                }
            }
        }
        let anc_structural = chain_structural
            || (!self.index.structural_ancestor_masks.is_empty()
                && self.ancestor_triggers_structural(filter));
        let depth = chain.len() as u32 + 1;
        self.cache.ancestor_chain = chain;
        RestyleRoot {
            parent_style,
            parent_facts,
            filter,
            depth,
            anc_structural,
            parent_structural,
            table_has_cellpadding,
            in_shadow_tree: chain_in_shadow,
        }
    }

    fn restyle_from_with(
        &mut self,
        root: NodeId,
        styles: &mut DocumentStyles,
        known_siblings: Option<(u32, u32)>,
        prune_descendants: bool,
    ) -> usize {
        let scope_base = self.cache.scope_undo.len();
        let container_base = self.cache.container_stack.len();
        let prepared = self.prepare_restyle_root(root, styles);
        // One element gains nothing from sharing, so its preceding siblings are not scanned.
        let sibling_bloom = if self.index.has_sibling_cond {
            AncestorFilter::saturated()
        } else {
            AncestorFilter::new()
        };
        let (visited, _) = self.restyle_prepared(
            &prepared,
            root,
            styles,
            known_siblings,
            prune_descendants,
            sibling_bloom,
        );
        self.pop_scopes_to(scope_base);
        self.pop_containers_to(container_base);
        visited
    }

    /// Restyles `changed` and the following element siblings its scope reaches.
    #[allow(clippy::too_many_arguments)]
    fn restyle_siblings_with(
        &mut self,
        changed: NodeId,
        styles: &mut DocumentStyles,
        known_siblings: Option<(u32, u32)>,
        restyle_following: bool,
        restyle_next: u16,
        prune_descendants: bool,
    ) -> usize {
        let scope_base = self.cache.scope_undo.len();
        let container_base = self.cache.container_stack.len();
        let prepared = self.prepare_restyle_root(changed, styles);
        let track_bloom = self.index.has_sibling_cond;
        let mut sib_bloom = match (track_bloom, restyle_following) {
            (true, true) => preceding_sibling_bloom(self.dom, changed),
            (true, false) => AncestorFilter::saturated(),
            (false, _) => AncestorFilter::new(),
        };
        let (mut count, bloom) = self.restyle_prepared(
            &prepared,
            changed,
            styles,
            known_siblings,
            prune_descendants,
            sib_bloom,
        );
        if track_bloom {
            sib_bloom = sib_bloom.union(bloom);
        }
        let mut known = known_siblings;
        let mut left = restyle_next;
        if restyle_following || left > 0 {
            let dom = self.dom;
            let mut next = dom.next_sibling(changed);
            while let Some(sibling) = next {
                next = dom.next_sibling(sibling);
                if !dom.is_element(sibling) {
                    continue;
                }
                let pair = match known {
                    Some((index, total)) => {
                        let pair = (index.saturating_add(1), total);
                        known = Some(pair);
                        Some(pair)
                    }
                    None if self.saw_sibling_value => {
                        let pair = sibling_index_and_count(dom, sibling);
                        known = Some(pair);
                        Some(pair)
                    }
                    None => None,
                };
                let (visited, bloom) =
                    self.restyle_prepared(&prepared, sibling, styles, pair, false, sib_bloom);
                count += visited;
                if track_bloom {
                    sib_bloom = sib_bloom.union(bloom);
                }
                if !restyle_following {
                    left -= 1;
                    if left == 0 {
                        break;
                    }
                }
            }
        }
        self.pop_scopes_to(scope_base);
        self.pop_containers_to(container_base);
        count
    }

    fn restyle_prepared(
        &mut self,
        prepared: &RestyleRoot,
        root: NodeId,
        styles: &mut DocumentStyles,
        known_siblings: Option<(u32, u32)>,
        prune_descendants: bool,
        sib_bloom: AncestorFilter,
    ) -> (usize, AncestorFilter) {
        self.is_restyle = true;
        let dom = self.dom;
        let all_old = styles.node_styles.len() >= dom.node_count();
        styles
            .node_styles
            .resize(dom.node_count(), StyleId::INITIAL);
        self.root_font_size_start = self.env.root_font_size;
        self.container_changed = false;
        let scope_base = self.cache.scope_undo.len();
        let container_base = self.cache.container_stack.len();
        let root_pushed = self.has_scopes
            && self.enter_scopes(
                root,
                prepared.depth,
                prepared.filter,
                prepared.in_shadow_tree,
            );
        let mut root_frame = Frame::child_of(
            prepared.parent_style,
            1,
            prepared.parent_facts,
            prepared.filter,
            None,
            prepared.depth,
            scope_base,
            container_base,
            prepared.anc_structural,
            prepared.parent_structural,
            prepared.table_has_cellpadding,
            0,
            prepared.in_shadow_tree,
        );
        root_frame.pruned = prune_descendants && all_old;
        let mut stack = vec![root_frame];
        let bloom = self.visit_node(
            root,
            &mut stack,
            styles,
            root_pushed,
            sib_bloom,
            known_siblings,
        );
        let visited = 1 + self.walk_stack(&mut stack, styles);
        styles.font_metrics_used |= self.metrics_used.get();
        (visited, bloom)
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
        let frame_pruned = frame.pruned;
        let (
            parent_style,
            parent_equiv,
            parent_facts,
            filter,
            depth,
            anc_structural,
            table_has_cellpadding,
            in_shadow_tree,
        ) = (
            frame.parent_style,
            frame.parent_equiv,
            frame.parent_facts,
            frame.filter,
            frame.depth,
            frame.anc_structural,
            frame.table_has_cellpadding,
            frame.in_shadow_tree,
        );
        let parent_style = match self.dom.assigned_slot(node) {
            Some(slot) => styles.style_for(slot.as_usize()),
            None => parent_style,
        };
        if !self.dom.is_element(node) {
            return self.visit_non_element(node, stack, styles);
        }
        if self.has_scopes {
            self.current_depth = depth;
            if in_shadow_tree {
                self.set_path_node(node, depth);
            }
        }
        let old_style = styles
            .node_styles
            .get(node.as_usize())
            .copied()
            .unwrap_or(StyleId::INITIAL);
        let node_state = shareable_node_state(self.dom, node);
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
        let mut pos_bits =
            self.position_bits(node, known_siblings) | (u8::from(in_shadow_tree) * POS_SHADOW_BIT);
        if self.index.has_dir_rules && is_rtl(self.dom, node, &mut self.match_cache) {
            pos_bits |= POS_RTL_BIT;
        }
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
        let shadow_isolated = !self.sheet_trees.is_empty()
            && (in_shadow_tree
                || self.dom.assigned_slot(node).is_some()
                || self.dom.shadow_host(node).is_some());
        let base_shareable = !self.has_font_relative
            && !shadow_isolated
            && !scoped
            && !sibling_values
            && !attr_scan.inline_attr
            && !self.index.has_unscoped_nth_or_sib
            && !anc_structural
            && !parent_structural
            && !self.sib_structural(sib_bloom)
            && attr_scan.attr_key.is_some()
            && !has_referenced_id
            && !class_scan.structural;
        let hint_hash = if base_shareable && attr_scan.has_hints {
            hint_hash(self.dom, node)
        } else {
            0
        };
        let shareable = base_shareable && (!attr_scan.has_hints || hint_hash != 0);
        let equiv_shareable = !self.has_font_relative
            && (base_shareable
                || (!shadow_isolated
                    && !scoped
                    && !self.index.has_non_rightmost_structural
                    && attr_scan.attr_key.is_some()
                    && !has_referenced_id
                    && !class_scan.triggers_anc_structural
                    && !class_scan.triggers_parent_structural));
        let key = ShareKey {
            ctx: ContextKey {
                parent_equiv,
                parent_facts,
                state: node_state,
                lang_hash,
                attr_hash: attr_scan.attr_key.unwrap_or_default(),
                pos_bits,
                container_chain: self.container_chain_id,
            },
            parent_style,
            fingerprint: class_scan.fingerprint ^ hint_hash,
            inline_hash: attr_scan.inline_hash,
        };
        let hit = if shareable {
            let slot = share_slot(&key) & self.share_mask;
            self.lookup_share(slot, &key, node, hint_hash != 0, styles)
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
                attr_scan.inline_attr,
            );
            let packed = self.resolve_node_miss(node, styles, &key, filter, flags, known_siblings);
            (StyleId(packed as u32), (packed >> 32) as u32)
        };
        styles.write_style(node.as_usize() as u32, None, Some(style));
        styles.note_visited(node);
        self.push_container(node, &styles.pool, style);
        let container_safe = container_info(&styles.pool, old_style).is_none()
            && container_info(&styles.pool, style).is_none();
        if !container_safe {
            self.container_changed = true;
        }
        let descent = if frame_pruned {
            let root_font_changed =
                self.env.root_font_size.to_bits() != self.root_font_size_start.to_bits();
            let contents = styles.pool.get(style).display == DisplayMode::Contents;
            let force_all = root_font_changed || self.container_changed;
            if force_all || (old_style != style && contents) {
                Some((true, false))
            } else if old_style == style {
                contents.then_some((true, false))
            } else if inherited_eq(&styles.pool, old_style, style) && container_safe {
                Some((true, true))
            } else {
                Some((true, false))
            }
        } else {
            Some((false, false))
        };
        if let (Some(child), Some((child_pruned, child_flagged))) = (first_child, descent) {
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
            if let Some(child_frame) = stack.last_mut() {
                child_frame.pruned = child_pruned;
                child_frame.flagged_only = child_flagged;
            }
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
        let (parent_style, parent_equiv, parent_facts, filter, depth) = (
            frame.parent_style,
            frame.parent_equiv,
            frame.parent_facts,
            frame.filter,
            frame.depth,
        );
        let (anc_structural, table_has_cellpadding, parent_in_shadow) = (
            frame.anc_structural,
            frame.table_has_cellpadding,
            frame.in_shadow_tree,
        );
        let (frame_pruned, frame_flagged) = (frame.pruned, frame.flagged_only);
        styles.write_style(node.as_usize() as u32, None, Some(StyleId::INITIAL));
        drop_all_pseudo_styles(styles, node, self.is_restyle);
        if let Some(child) = self.dom.first_child(node) {
            let enters_shadow = self
                .dom
                .parent(node)
                .is_some_and(|p| self.dom.is_element(p));
            let in_shadow_tree = parent_in_shadow || enters_shadow;
            if enters_shadow && self.has_scopes {
                self.clear_scopes();
            }
            let undo_len = self.cache.scope_undo.len();
            let (filter, anc_structural, table_has_cellpadding) = if enters_shadow {
                (AncestorFilter::new(), false, false)
            } else {
                (filter, anc_structural, table_has_cellpadding)
            };
            push_frame(
                stack,
                parent_style,
                parent_equiv,
                parent_facts,
                filter,
                child,
                depth + 1,
                undo_len,
                self.cache.container_stack.len(),
                anc_structural,
                table_has_cellpadding,
                false,
                count_element_siblings(self.dom, child),
                in_shadow_tree,
            );
            if let Some(child_frame) = stack.last_mut() {
                child_frame.pruned = frame_pruned;
                child_frame.flagged_only = frame_flagged;
            }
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
        let (parent_facts, filter, depth, in_shadow_tree) = (
            frame.parent_facts,
            frame.filter,
            frame.depth,
            frame.in_shadow_tree,
        );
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
        let undo_len = self.cache.scope_undo.len();
        let child_facts = parent_facts_for_child(&styles.pool, style, parent_facts);
        push_frame(
            stack,
            style,
            child_equiv,
            child_facts,
            child_filter,
            child,
            depth + 1,
            undo_len,
            self.cache.container_stack.len(),
            child_anc_structural,
            child_table_has_cellpadding,
            class_scan.triggers_parent_structural,
            count_element_siblings(self.dom, child),
            in_shadow_tree,
        );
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
        node == self.dom.root() || self.dom.parent(node) == Some(self.dom.root())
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
        self.saw_attr = false;
        self.cache.hints.clear();
        if flags.has(MissFlags::HAS_HINTS) {
            self.collect_hints(node);
        }
        self.env.is_root = flags.has(MissFlags::IS_DOCUMENT_ROOT);
        self.env.body_color = if self.quirks && self.dom.tag_name(node) == Some("table") {
            body_color(self.dom, styles, node)
        } else {
            None
        };
        let style = self.resolve_uncached(
            node,
            key.parent_style,
            key.ctx.state,
            filter,
            key.inline_hash,
            key.ctx.parent_facts,
            known_siblings,
            flags.has(MissFlags::SIBLING_VALUES),
            flags.has(MissFlags::INLINE_ATTR),
            key.ctx.pos_bits & POS_SHADOW_BIT != 0,
            &mut styles.pool,
        );
        self.env.is_root = false;
        if flags.has(MissFlags::IS_DOCUMENT_ROOT) {
            self.reset_root_caches(styles, style);
        }
        let child_facts = parent_facts_for_child(&styles.pool, style, key.ctx.parent_facts);
        if self.index.has_pseudo_rules {
            let before = self.cache.container_stack.len();
            self.push_container(node, &styles.pool, style);
            self.resolve_pseudo_styles(
                node,
                filter,
                style,
                styles,
                key.ctx.state,
                child_facts,
                known_siblings,
                key.ctx.pos_bits & POS_SHADOW_BIT != 0,
            );
            self.pop_containers_to(before);
        } else {
            drop_all_pseudo_styles(styles, node, self.is_restyle);
        }
        let my_equiv = if !flags.has(MissFlags::HAS_CHILDREN) {
            0
        } else if flags.has(MissFlags::EQUIV_SHAREABLE) {
            self.equiv_for(node, key, style)
        } else {
            self.alloc_equiv()
        };
        // A cq unit in a pseudo-element of this container reads the container's own size.
        let skip_share = container_info(&styles.pool, style)
            .is_some_and(|(kind, _)| kind != CONTAINER_TYPE_NORMAL);
        if flags.has(MissFlags::SHAREABLE) && !skip_share && !self.saw_attr {
            self.store_miss_share(node, key, styles, style, my_equiv);
        }
        u64::from(style.0) | (u64::from(my_equiv) << 32)
    }

    #[cold]
    #[inline(never)]
    fn collect_hints(&mut self, node: NodeId) {
        collect_presentational_hints_into(self.dom, node, &mut self.cache.hints);
    }

    /// Reads the root font once an inline style or hint is the first to use a font unit.
    #[cold]
    #[inline(never)]
    fn fill_root_metrics(&mut self, pool: &mut StylePool) {
        let Some(root) = self.root_style else {
            return;
        };
        let fonts = self.env.fonts;
        self.metrics_used.set(true);
        let boxed = pool.get(root);
        let metrics = apply::box_metrics(fonts, pool, boxed);
        let zoom = pool.effective_zoom(root);
        let line_height = line_height_or_fallback_ratio(boxed, zoom, metrics.line_height);
        self.env.root_metrics = metrics;
        pool.root_line_height = unzoom_root(line_height, zoom);
    }

    #[cold]
    #[inline(never)]
    fn reset_root_caches(&mut self, styles: &DocumentStyles, style: StyleId) {
        self.root_style = Some(style);
        let boxed = styles.pool.get(style);
        let font_size = boxed.font_size;
        let zoom = styles.pool.effective_zoom(style);
        self.env.root_font_size = unzoom_root(font_size, zoom);
        if self.has_font_relative {
            let fonts = self.env.fonts;
            self.metrics_used.set(true);
            self.env.root_metrics = apply::box_metrics(fonts, &styles.pool, boxed);
        }
        self.cache.post.reset();
        self.cache.pseudo.reset();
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
            (NO_STYLE, NO_STYLE, NO_STYLE)
        } else {
            let idx = node.as_usize();
            (
                styles
                    .pseudo_style_for(idx, PseudoElement::Before)
                    .unwrap_or(NO_STYLE),
                styles
                    .pseudo_style_for(idx, PseudoElement::After)
                    .unwrap_or(NO_STYLE),
                styles
                    .pseudo_style_for(idx, PseudoElement::Marker)
                    .unwrap_or(NO_STYLE),
            )
        };
        let entry = ShareEntry {
            key: *key,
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
            index.has_any_atom_flag(ATOM_FLAG_REFERENCED_ID)
                && index.is_referenced_id(id, self.quirks)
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

    /// Positional pseudo-class bits; `siblings` is the frame's element index and count.
    fn position_bits(&self, node: NodeId, siblings: Option<(u32, u32)>) -> u8 {
        let mut bits = 0u8;
        if self.index.has_universal_pos_pseudo {
            let (first, last) = match siblings {
                Some((index, count)) => (index == 1, index == count),
                None => (
                    !has_element_sibling(self.dom, node, false),
                    !has_element_sibling(self.dom, node, true),
                ),
            };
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
        has_hints: bool,
        styles: &mut DocumentStyles,
    ) -> u64 {
        for candidate in [slot, slot ^ 1] {
            let Some(entry) = self
                .cache
                .share_cache
                .get(candidate)
                .and_then(|e| e.as_ref())
            else {
                continue;
            };
            if entry.key.inline_hash != key.inline_hash {
                continue;
            }
            if key.inline_hash != 0
                && (self.dom.inline_style(entry.node) != self.dom.inline_style(node)
                    || self.dom.inline_style_base(entry.node) != self.dom.inline_style_base(node))
            {
                continue;
            }
            let same = entry.key.parent_style == key.parent_style
                && entry.key.fingerprint == key.fingerprint
                && self.same_context(&entry.key.ctx, &key.ctx, entry.node, node)
                && self.dom.tag_name(entry.node) == self.dom.tag_name(node)
                && same_classes_filtered(
                    self.dom,
                    entry.node,
                    node,
                    &mut self.cache.class_buf_a,
                    &mut self.cache.class_buf_b,
                    None,
                )
                && self.same_hashed_attrs(key.ctx.attr_hash, entry.node, node)
                && (!has_hints || same_hint_attrs(self.dom, entry.node, node));
            if same {
                let has_pseudos = entry.before != NO_STYLE
                    || entry.after != NO_STYLE
                    || entry.marker != NO_STYLE
                    || !styles.pseudo_styles.is_empty();
                if has_pseudos {
                    apply_shared_pseudos(styles, node, entry, self.is_restyle);
                }
                return u64::from(entry.style.0) | (u64::from(entry.equiv_id) << 32);
            }
        }
        u64::MAX
    }

    /// Compares the shared key fields; lang is only compared when lang rules exist.
    fn same_context(
        &self,
        cached: &ContextKey,
        key: &ContextKey,
        cached_node: NodeId,
        node: NodeId,
    ) -> bool {
        cached.parent_equiv == key.parent_equiv
            && cached.parent_facts == key.parent_facts
            && cached.state == key.state
            && cached.attr_hash == key.attr_hash
            && cached.pos_bits == key.pos_bits
            && cached.container_chain == key.container_chain
            && (!self.index.has_lang_rules
                || (cached.lang_hash == key.lang_hash
                    && (key.lang_hash == 0
                        || self.dom.lang_value(cached_node) == self.dom.lang_value(node))))
    }

    fn store_share(&mut self, slot: usize, entry: ShareEntry) {
        let target = [slot, slot ^ 1]
            .into_iter()
            .find(|&candidate| matches!(self.cache.share_cache.get(candidate), Some(None)))
            .unwrap_or(slot);
        if let Some(slot_ref) = self.cache.share_cache.get_mut(target) {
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
        let slot = (hash as usize) & (self.cache.equiv_cache.len() - 1);
        let cached = self.cache.equiv_cache.get(slot).copied().flatten();
        let hit = match cached {
            Some(entry)
                if entry.hash == hash
                    && entry.style == style
                    && self.same_context(&entry.ctx, &key.ctx, entry.node, node)
                    && self.same_hashed_attrs(key.ctx.attr_hash, entry.node, node)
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
        if let Some(slot_ref) = self.cache.equiv_cache.get_mut(slot) {
            *slot_ref = Some(EquivEntry {
                hash,
                ctx: key.ctx,
                style,
                node,
                equiv_id,
            });
        }
        equiv_id
    }

    fn equiv_hash(&self, node: NodeId, key: &ShareKey, style: StyleId) -> u32 {
        let mut hash = u64::from(key.ctx.parent_equiv).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        hash ^= u64::from(style.0).rotate_left(32);
        hash ^= u64::from(key.ctx.parent_facts.raw()) << 56;
        hash = (hash ^ u64::from(key.ctx.state.0)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        hash ^= key.ctx.attr_hash.rotate_left(23)
            ^ key.ctx.lang_hash.rotate_left(29)
            ^ u64::from(key.ctx.container_chain).rotate_left(37);
        hash ^= u64::from(key.ctx.pos_bits) << 56;
        if self.index.has_any_atom_flag(ATOM_FLAG_ANCESTOR_TAG) {
            let tag = self.dom.tag_name(node).unwrap_or_default();
            hash = fnv_bytes(hash, tag.as_bytes());
        }
        self.dom.for_each_class(node, &mut |class| {
            if is_ancestor_class(self.index, class) {
                hash = fnv_bytes(hash, class.as_bytes());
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
        let tag_same = !self.index.has_any_atom_flag(ATOM_FLAG_ANCESTOR_TAG)
            || self.dom.tag_name(a) == self.dom.tag_name(b);
        let index = self.index;
        tag_same
            && same_classes_filtered(
                self.dom,
                a,
                b,
                &mut self.cache.class_buf_a,
                &mut self.cache.class_buf_b,
                Some(index),
            )
    }

    fn set_path_node(&mut self, node: NodeId, depth: u32) {
        let index = depth as usize;
        if self.cache.node_path.len() <= index {
            self.cache.node_path.resize(index + 1, node);
        }
        if let Some(slot) = self.cache.node_path.get_mut(index) {
            *slot = node;
        }
    }

    fn pop_scopes_to(&mut self, target: usize) {
        let RestyleCache {
            scope_stacks,
            scope_undo,
            scope_disabled,
            ..
        } = &mut self.cache;
        for undo in scope_undo.drain(target.min(scope_undo.len())..).rev() {
            let Some(stack) = scope_stacks.get_mut(undo.sid as usize) else {
                continue;
            };
            if undo.pushed {
                stack.pop();
            }
            if undo.disabled > 0 {
                let kept = scope_disabled.len().saturating_sub(undo.disabled as usize);
                stack.extend(scope_disabled.drain(kept..));
                if !stack.is_sorted() {
                    shell_sort(stack);
                }
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn clear_scopes(&mut self) {
        let RestyleCache {
            scope_stacks,
            scope_undo,
            scope_disabled,
            ..
        } = &mut self.cache;
        for (sid, stack) in scope_stacks.iter_mut().enumerate() {
            if stack.is_empty() {
                continue;
            }
            let count = stack.len() as u32;
            scope_disabled.extend(stack.iter().copied());
            stack.clear();
            scope_undo.push(ScopeUndo {
                sid: sid as u32,
                disabled: count,
                pushed: false,
            });
        }
    }

    /// Takes the roots that `node` limits off the scope's stack and returns how many.
    fn disable_limited_roots(
        &mut self,
        sid: usize,
        node: NodeId,
        scope: &ScopeDef,
        filter: AncestorFilter,
    ) -> u32 {
        let Some(limit) = scope.limit.as_ref() else {
            return 0;
        };
        let has_roots = self
            .cache
            .scope_stacks
            .get(sid)
            .is_some_and(|s| !s.is_empty());
        if !has_roots || !self.scope_bloom_may_match(scope.limit_bloom_mask) {
            return 0;
        }
        let uses_scope = selectors_use_scope(&limit.selectors);
        let index = self.index;
        let dom = self.dom;
        let quirks = self.quirks;
        let limits_all = !uses_scope
            && scope.limit_matcher.as_ref().is_some_and(|matcher| {
                index.matches_scope_matcher(dom, node, matcher, quirks, &mut self.match_cache)
            });
        if !uses_scope && !limits_all {
            return 0;
        }
        let before = self
            .cache
            .scope_stacks
            .get(sid)
            .map_or(0, |stack| stack.len());
        let Some(slot) = self.cache.scope_stacks.get_mut(sid) else {
            return 0;
        };
        let mut stack = std::mem::take(slot);
        let mut disabled = std::mem::take(&mut self.cache.scope_disabled);
        stack.retain(|root| {
            let limited = limits_all || self.scope_limit_matches_at(node, scope, filter, *root);
            if limited {
                disabled.push(*root);
            }
            !limited
        });
        let count = before - stack.len();
        self.cache.scope_disabled = disabled;
        if let Some(slot) = self.cache.scope_stacks.get_mut(sid) {
            *slot = stack;
        }
        count as u32
    }

    #[inline(never)]
    fn enter_scopes(
        &mut self,
        node: NodeId,
        depth: u32,
        filter: AncestorFilter,
        in_shadow_tree: bool,
    ) -> bool {
        if in_shadow_tree || self.cache.scope_stacks.is_empty() {
            return false;
        }
        self.set_path_node(node, depth);
        let index = self.index;
        let dom = self.dom;
        let quirks = self.quirks;
        let mut candidates = std::mem::take(&mut self.cache.scope_candidates);
        candidates.clear();
        if quirks {
            // Class and id buckets are case-sensitive; matching handles quirks mode.
            candidates.extend(0..index.scopes.len() as u32);
        } else {
            extend_scope_buckets(&mut candidates, dom, node, index);
        }
        // An outer scope has a lower id and must be entered before the scopes inside it.
        candidates.sort_unstable();
        candidates.dedup();
        let mut pushed = false;
        for &sid in &candidates {
            let Some(scope) = index.scopes.get(sid as usize) else {
                continue;
            };
            if self
                .cache
                .scope_stacks
                .get(sid as usize)
                .is_some_and(|stack| stack.last() == Some(&depth))
            {
                continue;
            }
            if scope.parent.is_some_and(|parent| {
                self.cache
                    .scope_stacks
                    .get(parent as usize)
                    .is_none_or(|stack| stack.is_empty())
            }) {
                continue;
            }
            let rooted = match &scope.root {
                ScopeRoot::Node(owner) => node == *owner,
                ScopeRoot::Selectors(_) => {
                    let bloom_ok = self.scope_bloom_may_match(scope.root_bloom_mask);
                    bloom_ok
                        && index.matches_scope_matcher(
                            dom,
                            node,
                            &scope.root_matcher,
                            quirks,
                            &mut self.match_cache,
                        )
                }
            };
            let rooted = rooted
                && !(scope.limit.is_some()
                    && self.scope_limit_matches_at(node, scope, filter, depth));
            let disabled = self.disable_limited_roots(sid as usize, node, scope, filter);
            if rooted {
                if let Some(stack) = self.cache.scope_stacks.get_mut(sid as usize) {
                    stack.push(depth);
                }
            }
            if disabled > 0 || rooted {
                // A disabled root changes matches below as much as a new one, so both end sharing.
                pushed = true;
                self.cache.scope_undo.push(ScopeUndo {
                    sid,
                    disabled,
                    pushed: rooted,
                });
            }
        }
        self.cache.scope_candidates = candidates;
        pushed
    }

    #[cold]
    #[inline(never)]
    fn scope_limit_matches_at(
        &mut self,
        node: NodeId,
        scope: &ScopeDef,
        filter: AncestorFilter,
        root_depth: u32,
    ) -> bool {
        let Some(root) = self.cache.node_path.get(root_depth as usize).copied() else {
            return false;
        };
        let Some(limit) = scope.limit.as_ref() else {
            return false;
        };
        let dom = self.dom;
        matches_scope_list(dom, node, limit, filter, Some(root), &mut self.match_cache)
    }

    fn scope_bloom_may_match(&self, mask: [u64; 2]) -> bool {
        self.doc_bloom.is_none_or(|bloom| bloom.matches_mask(mask))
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
        parent_facts: ParentFacts,
        known_siblings: Option<(u32, u32)>,
        sibling_values: bool,
        inline_attr: bool,
        in_shadow_tree: bool,
        pool: &mut StylePool,
    ) -> StyleId {
        let dom = self.dom;
        let index = self.index;
        self.cache.candidates.clear();
        let query = BucketQuery {
            dom,
            atoms: &index.atoms,
            buckets: &index.normal,
            node,
            filter,
            is_root: self.reads_root_rules(node),
        };
        gather_bucket_candidates(
            &query,
            &mut self.cache.candidates,
            &mut self.cache.tag_buf,
            &mut self.cache.seen_epoch,
            &mut self.seen_gen,
            Some(&mut self.cache.tag_bucket_cache),
            Some(&mut self.cache.class_bucket_cache),
        );
        self.match_rules::<false>(
            node,
            node_state,
            filter,
            parent_style,
            pool,
            false,
            in_shadow_tree,
        );
        let reads_attr = self.matched_reads_attr();
        self.saw_attr |= reads_attr;
        let container_chain = self.container_chain_id;
        let has_hints = !self.cache.hints.is_empty();
        let hint_hash = if has_hints { hint_hash(dom, node) } else { 0 };
        // The inline style and the hints are not in the matched list.
        let own_hash = inline_hash ^ hint_hash;
        let post_cacheable = !sibling_values
            && !inline_attr
            && (!has_hints || hint_hash != 0)
            && self.cache.matched.len() <= 64
            && !reads_attr;
        let post_hash = post_match_hash(
            parent_style,
            parent_facts,
            own_hash,
            container_chain,
            &self.cache.matched,
        );
        let flags = match_flags(
            parent_facts,
            inline_hash != 0 || hint_hash != 0,
            0,
            self.node_shadow_depth(node, in_shadow_tree),
        );
        if post_cacheable {
            let key = MatchKey {
                hash: post_hash,
                extra: own_hash,
                container_chain,
                parent_style,
                node,
                flags,
                matched: &self.cache.matched,
            };
            if let Some(style) = self.cache.post.lookup(dom, &key) {
                return contents_display(dom, node, style, pool);
            }
        }
        // An element resolves even with no matching rule; `apply_matched::<false>` is always Some.
        let resolved = self
            .apply_matched::<false>(
                node,
                parent_style,
                parent_facts,
                pool,
                known_siblings,
                inline_attr,
            )
            .unwrap_or(StyleId::INITIAL);
        if post_cacheable {
            self.cache.post.store(
                MatchKey {
                    hash: post_hash,
                    extra: own_hash,
                    container_chain,
                    parent_style,
                    node,
                    flags,
                    matched: &self.cache.matched,
                },
                resolved,
            );
        }
        contents_display(dom, node, resolved, pool)
    }

    /// Enters the ancestors and scopes of `node` as a restyle that starts at it does.
    fn prepare_standalone(&mut self, node: NodeId, styles: &mut DocumentStyles) -> RestyleRoot {
        let prepared = self.prepare_restyle_root(node, styles);
        if self.has_scopes {
            self.enter_scopes(
                node,
                prepared.depth,
                prepared.filter,
                prepared.in_shadow_tree,
            );
            self.current_depth = prepared.depth;
            if prepared.in_shadow_tree {
                self.set_path_node(node, prepared.depth);
            }
        }
        prepared
    }

    /// Resolves `node` against `parent_style`, leaving the stored styles alone.
    fn resolve_standalone(
        &mut self,
        node: NodeId,
        parent_style: StyleId,
        styles: &mut DocumentStyles,
    ) -> StyleId {
        let dom = self.dom;
        let prepared = self.prepare_standalone(node, styles);
        let (inline_hash, has_sibling, inline_attr) = inline_style_scan(dom, node);
        self.saw_sibling_value |= has_sibling;
        self.cache.hints.clear();
        self.collect_hints(node);
        self.env.is_root = self.is_document_root(node);
        let style = self.resolve_uncached(
            node,
            parent_style,
            shareable_node_state(dom, node),
            prepared.filter,
            inline_hash,
            parent_facts_for_child(&styles.pool, parent_style, prepared.parent_facts),
            None,
            self.saw_sibling_value,
            inline_attr,
            prepared.in_shadow_tree,
            &mut styles.pool,
        );
        styles.font_metrics_used |= self.metrics_used.get();
        style
    }

    /// Resolves `pseudo` of `node` against `parent_style`, leaving the stored styles alone.
    fn resolve_standalone_pseudo(
        &mut self,
        node: NodeId,
        pseudo: PseudoElement,
        parent_style: StyleId,
        styles: &mut DocumentStyles,
    ) -> Option<StyleId> {
        let prepared = self.prepare_standalone(node, styles);
        self.push_container(node, &styles.pool, styles.style_for(node.as_usize()));
        let parent_facts =
            parent_facts_for_child(&styles.pool, parent_style, prepared.parent_facts);
        let style = self.compute_pseudo_style(
            node,
            pseudo,
            prepared.filter,
            parent_style,
            &mut styles.pool,
            shareable_node_state(self.dom, node),
            false,
            parent_facts,
            None,
            prepared.in_shadow_tree,
        );
        styles.font_metrics_used |= self.metrics_used.get();
        style
    }

    /// Filters the gathered candidates into `self.cache.matched` and canonicalises them.
    /// `PSEUDO` always checks presence, clears the list when `require_content` finds no content
    /// rule, and uses the container check for every rule; the trivial fast path is element-only.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn match_rules<const PSEUDO: bool>(
        &mut self,
        node: NodeId,
        node_state: ElementState,
        filter: AncestorFilter,
        parent_style: StyleId,
        pool: &mut StylePool,
        require_content: bool,
        in_shadow_tree: bool,
    ) {
        let index = self.index;
        let dom = self.dom;
        let rules = &index.rules;
        let rule_meta = index.rule_meta.as_slice();
        let rule_filters = index.rule_filters.as_slice();
        let doc_filtered = index.doc_presence_filtered;
        let doc_state_mask = self.doc_state_mask;
        let doc_bloom = self.doc_bloom;
        let quirks = self.quirks;
        let has_shadow = !self.sheet_trees.is_empty();
        let doc_root = dom.root();
        let node_tree = if has_shadow {
            tree_root(dom, node)
        } else {
            doc_root
        };
        // Part rules carry their host's ancestor keys, so skip the prefilter in a shadow tree.
        let filter = if in_shadow_tree {
            AncestorFilter::saturated()
        } else {
            filter
        };
        let mut ctx = MatchContext {
            scope_root: None,
            ancestor_filter: Some(filter),
            doc_state_mask: Some(doc_state_mask),
            doc_bloom,
            document_sheet: true,
        };
        self.cache.matched.clear();
        let mut candidates = core::mem::take(&mut self.cache.candidates);
        if !PSEUDO
            && in_shadow_tree
            && self.cache.part_pseudo_bits & (1u32 << (PseudoElement::Part as u32)) != 0
        {
            for &idx in &self.cache.part_rules {
                if rules
                    .get(idx as usize)
                    .is_some_and(|rule| rule.selector.pseudo_element == Some(PseudoElement::Part))
                {
                    candidates.push(idx);
                }
            }
        }
        for &idx in candidates.iter() {
            let rule_idx = idx as usize;
            let Some(rule_filter) = rule_filters.get(rule_idx) else {
                continue;
            };
            let Some(meta) = rule_meta.get(rule_idx) else {
                continue;
            };
            if (node_state.0 & rule_filter.requires_state.0) != rule_filter.requires_state.0 {
                continue;
            }
            let mut rule_tree = node_tree;
            let mut loaded = None;
            ctx.document_sheet = true;
            if has_shadow && meta.origin == Origin::Author {
                let Some(rule) = rules.get(rule_idx) else {
                    continue;
                };
                rule_tree = self
                    .sheet_trees
                    .get(meta.sheet_slot() as usize)
                    .map_or(doc_root, |&(tree, _)| tree);
                if !self.shadow_rule_matches(node, node_tree, rule, rule_tree) {
                    continue;
                }
                ctx.document_sheet = rule_tree == doc_root;
                loaded = Some(rule);
            }
            if rule_filter.flags & RuleFilter::ANCESTOR != 0
                && !(in_shadow_tree || (has_shadow && rule_tree != node_tree))
                && !filter.matches_mask(rule_filter.ancestor_mask(&index.ancestor_masks))
            {
                continue;
            }
            let flags = if PSEUDO { 0 } else { rule_filter.flags };
            // Trivial rules of a filtered index never load the rule.
            if PSEUDO || !doc_filtered {
                let Some(rule) = loaded.or_else(|| rules.get(rule_idx)) else {
                    continue;
                };
                if !rule_passes_presence_with(rule, doc_state_mask, doc_bloom) {
                    continue;
                }
                loaded = Some(rule);
            }
            if !PSEUDO && flags & RuleFilter::TRIVIAL != 0 && !quirks {
                self.cache.matched.push((idx, UNSCOPED_HOPS));
                continue;
            }
            if PSEUDO {
                if meta.container_query_id().is_some()
                    && !self.container_matches(meta, parent_style, pool)
                {
                    continue;
                }
            } else if flags & RuleFilter::CONTAINER != 0
                && !self.container_matches(meta, parent_style, pool)
            {
                continue;
            }
            let Some(rule) = loaded.or_else(|| rules.get(rule_idx)) else {
                continue;
            };
            let hops = if PSEUDO || flags & RuleFilter::SCOPED != 0 {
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
            self.cache.matched.push((idx, hops));
        }
        self.cache.candidates = candidates;
        canonical_matched(&mut self.cache.matched);
        if PSEUDO
            && require_content
            && !self.cache.matched.iter().any(|&(idx, _)| {
                rule_meta
                    .get(idx as usize)
                    .is_some_and(|meta| meta.has_content_decl())
            })
        {
            self.cache.matched.clear();
        }
    }

    /// True when a matched rule reads an attribute in its declarations.
    fn matched_reads_attr(&self) -> bool {
        let index = self.index;
        index.has_attr_decls
            && self.cache.matched.iter().any(|&(idx, _)| {
                index
                    .rule_meta
                    .get(idx as usize)
                    .is_some_and(|meta| meta.reads_attr())
            })
    }

    /// Builds a style from `self.cache.matched` and the parent context. With `PSEUDO`, an
    /// empty winner list resolves to `None`.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn apply_matched<const PSEUDO: bool>(
        &mut self,
        node: NodeId,
        parent_style: StyleId,
        parent_facts: ParentFacts,
        pool: &mut StylePool,
        known_siblings: Option<(u32, u32)>,
        inline_attr: bool,
    ) -> Option<StyleId> {
        let index = self.index;
        let dom = self.dom;
        let match_count = self.cache.matched.len();
        if self.has_lazy_rules {
            let mut pos = 0;
            while pos < match_count {
                let Some(&(idx, _)) = self.cache.matched.get(pos) else {
                    break;
                };
                pos += 1;
                self.ensure_rule_decls(idx as usize);
            }
        }
        let (mut env, limits) = (self.env_with_container(node, known_siblings), self.limits);
        if !env.font_relative {
            let inline = dom.inline_style(node);
            let has = inline.is_some_and(contains_font_relative_unit)
                || self
                    .cache
                    .hints
                    .iter()
                    .any(|(_, value)| contains_font_relative_unit(value));
            env.font_relative = has;
            if has && !self.has_font_relative {
                self.has_font_relative = true;
                self.fill_root_metrics(pool);
                env.root_metrics = self.env.root_metrics;
            }
        }
        let has_attr = self.matched_reads_attr() || inline_attr;
        self.cache.winners.clear();
        let mut page_look = false;
        let mut gated: Vec<(u32, u16)> = Vec::new();
        let parent_base = PSEUDO || appearance_is_base(dom, pool, parent_style, dom.parent(node));
        let mut pos = 0;
        while pos < match_count {
            let Some(&(idx, hops)) = self.cache.matched.get(pos) else {
                break;
            };
            pos += 1;
            let is_gated = !parent_base
                && index
                    .rule_meta
                    .get(idx as usize)
                    .is_some_and(|meta| meta.is_appearance_base());
            if is_gated {
                gated.push((idx, hops));
            } else {
                self.push_rule_winners(index, idx as usize, hops, &mut page_look);
            }
        }
        let gated_start = self.cache.winners.len();
        for (idx, hops) in gated {
            self.push_rule_winners(index, idx as usize, hops, &mut page_look);
        }
        let gated_end = self.cache.winners.len();
        if PSEUDO && self.cache.winners.is_empty() {
            return None;
        }
        if !PSEUDO {
            for (order, (property, _)) in self.cache.hints.iter().enumerate() {
                let key = simple_key(Origin::PresentationalHint, false, order as u32);
                self.cache.winners.push(WinnerEntry {
                    key,
                    compiled: CompiledValue::Raw,
                    src: src_handle(SRC_HINT, order as u32),
                    property: *property,
                    border_image_reset: false,
                });
            }
        }
        let saved_names = self.cache.lazy_custom_names.len();
        let saved_arena = self.cache.decl_arena.len();
        let mut inline_overflow = false;
        let inline: &[IndexedDecl] = if PSEUDO {
            &[]
        } else {
            match dom.inline_style(node) {
                Some(style_text) => {
                    let resolve = |url: &str| dom.resolve_inline_url(node, url);
                    let resolve: UrlResolver<'_> = &resolve;
                    let ctx = Context {
                        quirks: self.quirks,
                        resolve_url: Some(resolve),
                    };
                    let (decls, overflow) = inline_decls(
                        style_text,
                        dom.inline_style_base(node),
                        limits,
                        &mut self.cache.inline_cache,
                        &mut self.cache.expanded,
                        &mut self.cache.lazy_custom_names,
                        &mut self.cache.decl_arena,
                        index.custom_names.len() as u32,
                        ctx,
                    );
                    inline_overflow = overflow;
                    decls
                }
                None => &[],
            }
        };
        if !PSEUDO {
            for (order, decl) in inline.iter().enumerate() {
                let key = simple_key(Origin::Inline, decl.important, order as u32);
                let src = src_handle(SRC_INLINE, order as u32);
                push_winner(&mut self.cache.winners, key, src, decl);
            }
            let arena: &str = &self.cache.decl_arena;
            page_look |= inline
                .iter()
                .any(|decl| declaration_sets_page_look(decl, arena));
        }
        let hints: &[(PropertyId, String)] = if PSEUDO { &[] } else { &self.cache.hints };
        let inline_arena: &str = if PSEUDO { "" } else { &self.cache.decl_arena };
        let attr_lookup = ElementAttrLookup { dom, node };
        let sources = WinnerSources {
            eager: &index.decls,
            lazy: &self.cache.lazy_decls,
            hints,
            inline,
            eager_arena: &index.decl_arena,
            lazy_arena: &self.cache.decl_arena,
            inline_arena,
            attrs: &attr_lookup,
            has_attr,
        };
        if PSEUDO {
            let winners = &self.cache.winners;
            let color = winners
                .iter()
                .any(|entry| entry.property == PropertyId::Color);
            let background = winners
                .iter()
                .any(|entry| entry.property == PropertyId::BackgroundColor);
            self.pseudo_sets = PseudoSets { color, background };
        }
        // `@appearance-base` rules apply only once the element's own appearance is known.
        let mut tail = (gated_end > gated_start).then(|| {
            self.cache
                .winners
                .drain(gated_start..gated_end)
                .collect::<Vec<_>>()
        });
        let mut resolved;
        loop {
            resolved = apply_declarations_with_scratch(
                parent_style,
                parent_facts,
                &mut self.cache.winners,
                &sources,
                env,
                limits,
                &index.properties,
                pool,
                &mut self.cache.cold_apply,
                CustomNames {
                    eager: &index.custom_names,
                    lazy: &self.cache.lazy_custom_names,
                    eager_arena: &index.decl_arena,
                    lazy_arena: &self.cache.decl_arena,
                },
                &mut self.cache.custom_atoms,
                &self.metrics_used,
                page_look,
            );
            match tail.take() {
                Some(entries) if appearance_is_base(dom, pool, resolved, Some(node)) => {
                    self.cache.winners.extend(entries);
                }
                _ => break,
            }
        }
        if inline_overflow {
            self.rollback_inline_arena(saved_names, saved_arena);
        }
        if self.cache.winners.capacity() > WINNERS_CAP {
            self.cache.winners = Vec::with_capacity(WINNERS_INITIAL_CAP);
        }
        if !PSEUDO && self.cache.expanded.capacity() > 256 {
            self.cache.expanded = Vec::new();
        }
        Some(resolved)
    }

    /// Drops the arena text and name spans of an uncached inline style; cold.
    #[cold]
    #[inline(never)]
    fn rollback_inline_arena(&mut self, names_len: usize, arena_len: usize) {
        self.cache.lazy_custom_names.truncate(names_len);
        self.cache.decl_arena.truncate(arena_len);
        if self.cache.decl_arena.capacity() > INLINE_ARENA_CAP {
            self.cache.decl_arena.shrink_to(INLINE_ARENA_CAP);
        }
        self.cache.custom_atoms = CustomAtoms::default();
    }

    /// A scope root stays live only while each enclosing scope holds a root at or above it.
    fn scope_parents_active(&self, sid: u32, root_depth: u32) -> bool {
        let mut child = root_depth;
        let mut parent = self
            .index
            .scopes
            .get(sid as usize)
            .and_then(|scope| scope.parent);
        while let Some(pid) = parent {
            let Some(root) = self
                .cache
                .scope_stacks
                .get(pid as usize)
                .and_then(|stack| stack.last().copied())
            else {
                return false;
            };
            if root > child {
                return false;
            }
            child = root;
            parent = self
                .index
                .scopes
                .get(pid as usize)
                .and_then(|scope| scope.parent);
        }
        true
    }

    /// `rule_passes_presence_with` already checked this rule against the same document masks.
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
                .cache
                .scope_stacks
                .get(sid as usize)
                .map_or(&[][..], |stack| stack.as_slice());
            let nested = self
                .index
                .scopes
                .get(sid as usize)
                .is_some_and(|scope| scope.parent.is_some());
            let stack = if nested {
                let live = stack
                    .iter()
                    .position(|&entry| self.scope_parents_active(sid, entry))
                    .unwrap_or(stack.len());
                stack.get(live..).unwrap_or(&[])
            } else {
                stack
            };
            let mut scoped = ctx.clone();
            if !meta.uses_scope() {
                let entry = *stack.last()?;
                let root = self.cache.node_path.get(entry as usize).copied()?;
                let hops = self
                    .current_depth
                    .saturating_sub(entry)
                    .min(u32::from(u16::MAX - 1)) as u16;
                scoped.scope_root = Some(root);
                return matches_selector_presence_checked(
                    self.dom,
                    node,
                    &rule.selector,
                    &scoped,
                    &mut self.match_cache,
                )
                .then_some(hops);
            }
            if stack.len() > 1
                && !subject_can_match(self.dom, node, &rule.selector, ctx, &mut self.match_cache)
            {
                return None;
            }
            let ops = &rule.selector.ops;
            let scope_descendant = stack.len() > 1
                && matches!(ops.last(), Some(SelectorOp::Pseudo(PseudoClass::Scope)))
                && matches!(
                    ops.get(ops.len().wrapping_sub(2)),
                    Some(SelectorOp::Combinator(Combinator::Descendant))
                )
                && !ops_refer_to_scope(&ops[..ops.len().saturating_sub(2)]);
            if scope_descendant {
                let root = self.cache.node_path.get(stack[0] as usize).copied()?;
                scoped.scope_root = Some(root);
                if !matches_selector_presence_checked(
                    self.dom,
                    node,
                    &rule.selector,
                    &scoped,
                    &mut self.match_cache,
                ) {
                    return None;
                }
            }
            for &entry in stack.iter().rev() {
                let Some(root) = self.cache.node_path.get(entry as usize).copied() else {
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
    fn container_matches(
        &mut self,
        meta: &RuleMeta,
        parent_style: StyleId,
        pool: &StylePool,
    ) -> bool {
        let Some(mut id) = meta.container_query_id() else {
            return true;
        };
        loop {
            let index = self.index;
            let Some(query) = index.container_queries.get(id as usize) else {
                return false;
            };
            let selected = select_container(
                &self.cache.container_stack,
                &self.cache.container_names,
                query.type_requirement(),
                query.name.as_deref(),
            );
            let Some(entry) = selected else {
                return false;
            };
            let metrics = entry.map_or_else(ContainerMetrics::default, |entry| {
                let size = self.dom.container_size(entry.node);
                ContainerMetrics {
                    name: None,
                    width: size.map(|(width, _)| width),
                    height: size.map(|(_, height)| height),
                    inline_size: size.map(|(width, _)| width),
                    block_size: size.map(|(_, height)| height),
                }
            });
            let style = entry.map_or(parent_style, |entry| entry.style);
            if !eval_container_condition(query, &metrics, pool, style) {
                return false;
            }
            match query.parent {
                Some(parent) => id = parent,
                None => return true,
            }
        }
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    #[allow(clippy::too_many_arguments)]
    fn resolve_pseudo_styles(
        &mut self,
        node: NodeId,
        filter: AncestorFilter,
        parent_style: StyleId,
        styles: &mut DocumentStyles,
        node_state: ElementState,
        parent_facts: ParentFacts,
        known_siblings: Option<(u32, u32)>,
        in_shadow_tree: bool,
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
            if slot != 2 && !self.index.pseudo_has_content[slot] {
                drop_pseudo_style(styles, node, pseudo, self.is_restyle);
                continue;
            }
            self.resolve_pseudo_style(
                node,
                pseudo,
                filter,
                parent_style,
                styles,
                node_state,
                require_content,
                parent_facts,
                known_siblings,
                in_shadow_tree,
            );
        }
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
        node_state: ElementState,
        require_content: bool,
        parent_facts: ParentFacts,
        known_siblings: Option<(u32, u32)>,
        in_shadow_tree: bool,
    ) {
        let resolved = self.compute_pseudo_style(
            node,
            pseudo,
            filter,
            parent_style,
            &mut styles.pool,
            node_state,
            require_content,
            parent_facts,
            known_siblings,
            in_shadow_tree,
        );
        match resolved {
            Some(style) => {
                styles.write_style(node.as_usize() as u32, Some(pseudo), Some(style));
            }
            None => drop_pseudo_style(styles, node, pseudo, self.is_restyle),
        }
    }

    /// Resolves one pseudo-element against `parent_style`; `None` when no rule matches.
    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn compute_pseudo_style(
        &mut self,
        node: NodeId,
        pseudo: PseudoElement,
        filter: AncestorFilter,
        parent_style: StyleId,
        pool: &mut StylePool,
        node_state: ElementState,
        require_content: bool,
        parent_facts: ParentFacts,
        known_siblings: Option<(u32, u32)>,
        in_shadow_tree: bool,
    ) -> Option<StyleId> {
        let slot = pseudo_slot_for(Some(pseudo))?;
        let index = self.index;
        let buckets = index.pseudo_buckets.get(slot)?;
        let part_pseudo =
            in_shadow_tree && self.cache.part_pseudo_bits & (1u32 << (pseudo as u32)) != 0;
        if buckets.is_empty() && !part_pseudo {
            return None;
        }
        self.cache.candidates.clear();
        let query = BucketQuery {
            dom: self.dom,
            atoms: &index.atoms,
            buckets,
            node,
            filter,
            is_root: self.reads_root_rules(node),
        };
        gather_bucket_candidates(
            &query,
            &mut self.cache.candidates,
            &mut self.cache.tag_buf,
            &mut self.cache.seen_epoch,
            &mut self.seen_gen,
            None,
            None,
        );
        if part_pseudo {
            for &idx in &self.cache.part_rules {
                if index
                    .rules
                    .get(idx as usize)
                    .is_some_and(|rule| rule.selector.pseudo_element == Some(pseudo))
                {
                    self.cache.candidates.push(idx);
                }
            }
        }
        // Most nodes have candidates but none that can generate a box, so rule that out before
        // matching any selector.
        let (doc_states, doc_bloom) = (self.doc_state_mask, self.doc_bloom);
        let viable = self.cache.candidates.iter().any(|&idx| {
            let has_content = index
                .rule_meta
                .get(idx as usize)
                .is_some_and(|meta| meta.has_content_decl());
            (!require_content || has_content)
                && index.rule_filters.get(idx as usize).is_some_and(|filter| {
                    (node_state.0 & filter.requires_state.0) == filter.requires_state.0
                })
                && index
                    .rules
                    .get(idx as usize)
                    .is_some_and(|rule| rule_passes_presence_with(rule, doc_states, doc_bloom))
        });
        if !viable {
            return None;
        }
        self.match_rules::<true>(
            node,
            node_state,
            filter,
            parent_style,
            pool,
            require_content,
            in_shadow_tree,
        );
        if self.cache.matched.is_empty() {
            return None;
        }
        let pseudo_slot = pseudo as u8;
        let container_chain = self.container_chain_id;
        let seed = u64::from(parent_style.0).rotate_left(32)
            ^ u64::from(pseudo_slot)
            ^ u64::from(container_chain).rotate_left(19)
            ^ (u64::from(parent_facts.raw()) << 40);
        let pseudo_hash = matched_hash(seed, &self.cache.matched);
        let flags = match_flags(
            parent_facts,
            false,
            pseudo_slot,
            self.node_shadow_depth(node, in_shadow_tree),
        );
        let reads_attr = self.matched_reads_attr();
        self.saw_attr |= reads_attr;
        let cacheable = !self.saw_sibling_value && !reads_attr;
        if cacheable {
            let key = MatchKey {
                hash: pseudo_hash,
                extra: u64::from(pseudo_slot),
                container_chain,
                parent_style,
                node,
                flags,
                matched: &self.cache.matched,
            };
            if let Some(style) = self.cache.pseudo.lookup(self.dom, &key) {
                return Some(style);
            }
        }
        let pseudo_id = self.apply_matched::<true>(
            node,
            parent_style,
            parent_facts,
            pool,
            known_siblings,
            false,
        )?;
        if require_content {
            // `content: none` and `normal` make no box, as if no rule had matched.
            let rare = pool.rare_layout(pool.get(pseudo_id).rare_layout);
            if matches!(pool.content(rare.content), Content::None | Content::Normal) {
                return None;
            }
        }
        if cacheable {
            self.cache.pseudo.store(
                MatchKey {
                    hash: pseudo_hash,
                    extra: u64::from(pseudo_slot),
                    container_chain,
                    parent_style,
                    node,
                    flags,
                    matched: &self.cache.matched,
                },
                pseudo_id,
            );
        }
        Some(pseudo_id)
    }
}

type Candidates = Vec<u32>;

/// Scoped rules count hops down from their root; unscoped rules have infinite distance.
const UNSCOPED_HOPS: u16 = u16::MAX;

/// Restores a scope stack when the walk leaves the element that changed it.
#[derive(Clone, Copy)]
struct ScopeUndo {
    sid: u32,
    disabled: u32,
    pushed: bool,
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

/// Whether a style has `appearance: base` or `base-select`, enabling `@appearance-base` rules.
fn appearance_is_base<D: DomView>(
    dom: &D,
    pool: &StylePool,
    style: StyleId,
    node: Option<NodeId>,
) -> bool {
    let ext = pool.get(style).ext;
    match pool.ext_value(ext, PropertyId::Appearance) {
        Some(crate::properties::ext::ExtValue::Keyword("base")) => true,
        Some(crate::properties::ext::ExtValue::Keyword("base-select")) => {
            node.is_none_or(|node| !is_listbox_select(dom, node))
        }
        _ => false,
    }
}

/// A select that shows its options in a box, which keeps its own look under base appearance.
fn is_listbox_select<D: DomView>(dom: &D, node: NodeId) -> bool {
    if dom.tag_name(node) != Some("select") {
        return false;
    }
    if dom.attr_value(node, "multiple").is_some() {
        return true;
    }
    dom.attr_value(node, "size")
        .and_then(|size| size.trim().parse::<u32>().ok())
        .is_some_and(|size| size > 1)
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
    parent_facts: ParentFacts,
    inline_hash: u64,
    container_chain: u32,
    matched: &[(u32, u16)],
) -> u64 {
    let seed = u64::from(parent_style.0).rotate_left(32)
        ^ inline_hash
        ^ u64::from(container_chain).rotate_left(21)
        ^ (u64::from(parent_facts.raw()) << 40);
    matched_hash(seed, matched)
}

fn share_slot(key: &ShareKey) -> usize {
    let mut hash = u64::from(key.ctx.parent_equiv).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    hash ^= u64::from(key.parent_style.0).rotate_left(32);
    hash ^= u64::from(key.ctx.parent_facts.raw()) << 56;
    hash = hash.rotate_left(27) ^ u64::from(key.ctx.state.0);
    hash = hash.wrapping_mul(0xBF58_476D_1CE4_E5B9) ^ key.fingerprint;
    hash ^= key.inline_hash.rotate_left(17)
        ^ key.ctx.lang_hash.rotate_left(11)
        ^ key.ctx.attr_hash.rotate_left(41);
    hash = hash.wrapping_mul(0x94D0_49BB_1331_11EB);
    hash ^=
        (u64::from(key.ctx.pos_bits) << 56) ^ u64::from(key.ctx.container_chain).rotate_left(13);
    (hash ^ (hash >> 32)) as usize
}

fn inline_style_scan<D: DomView>(dom: &D, node: NodeId) -> (u64, bool, bool) {
    let Some(text) = dom.inline_style(node) else {
        return (0, false, false);
    };
    let attr = crate::values::attr::contains_call(text);
    (
        hash_optional_text(Some(text)),
        contains_sibling_func(text),
        attr,
    )
}

/// High bit set in every byte lane of `word` that may equal `byte`.
#[inline(always)]
fn has_byte(word: u64, byte: u8) -> u64 {
    let x = word ^ (0x0101_0101_0101_0101u64.wrapping_mul(byte as u64));
    x.wrapping_sub(0x0101_0101_0101_0101) & !x & 0x8080_8080_8080_8080
}

/// Whether `bytes` holds `a` or `b`, testing 8 bytes at a time.
pub(crate) fn has_either_byte(bytes: &[u8], a: u8, b: u8) -> bool {
    let mut chunks = bytes.chunks_exact(8);
    let in_chunks = chunks.any(|chunk| {
        <[u8; 8]>::try_from(chunk).is_ok_and(|word| {
            let word = u64::from_ne_bytes(word);
            has_byte(word, a) | has_byte(word, b) != 0
        })
    });
    in_chunks
        || chunks
            .remainder()
            .iter()
            .any(|&byte| byte == a || byte == b)
}

/// Index of the first `byte` at or after `from`, skipping 8 bytes at a time.
pub(crate) fn find_byte(bytes: &[u8], byte: u8, from: usize) -> Option<usize> {
    let mut i = from;
    for chunk in bytes.get(from..).unwrap_or(&[]).chunks_exact(8) {
        let Ok(word) = <[u8; 8]>::try_from(chunk) else {
            break;
        };
        if has_byte(u64::from_ne_bytes(word), byte) == 0 {
            i += 8;
            continue;
        }
        for (offset, &b) in chunk.iter().enumerate() {
            if b == byte {
                return Some(i + offset);
            }
        }
        i += 8;
    }
    for (offset, &b) in bytes.get(i..).unwrap_or(&[]).iter().enumerate() {
        if b == byte {
            return Some(i + offset);
        }
    }
    None
}

/// Functions whose use in a declaration block changes how styles are cached.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct DeclFuncs {
    /// sibling-index() or sibling-count().
    sibling: bool,
    attr: bool,
    /// var(), env() or attr() call needing call grammar validation.
    subst: bool,
    /// random().
    random: bool,
}

/// Whether a declaration text calls sibling-index() or sibling-count().
fn contains_sibling_func(text: &str) -> bool {
    let funcs = scan_decl_funcs(text);
    funcs.sibling || funcs.random
}

/// Finds the functions of `DeclFuncs` in one pass over the `(` bytes of `text`.
fn scan_decl_funcs(text: &str) -> DeclFuncs {
    const INDEX: &[u8] = b"sibling-index(";
    const COUNT: &[u8] = b"sibling-count(";
    const ATTR: &[u8] = b"attr(";
    const VAR: &[u8] = b"var(";
    const ENV: &[u8] = b"env(";
    const RANDOM: &[u8] = b"random(";
    let bytes = text.as_bytes();
    let mut found = DeclFuncs::default();
    let mut from = ATTR.len() - 1;
    let mut has_call = false;
    while let Some(paren) = find_byte(bytes, b'(', from) {
        from = paren + 1;
        has_call = true;
        match bytes[paren - 1] | 0x20 {
            b'r' => {
                let attr = bytes[paren + 1 - ATTR.len()..=paren].eq_ignore_ascii_case(ATTR);
                let var = bytes[paren + 1 - VAR.len()..=paren].eq_ignore_ascii_case(VAR);
                found.attr |= attr;
                found.subst |= attr || var;
            }
            b'v' => {
                found.subst |= bytes[paren + 1 - ENV.len()..=paren].eq_ignore_ascii_case(ENV);
            }
            b'm' if paren + 1 >= RANDOM.len() => {
                let window = &bytes[paren + 1 - RANDOM.len()..=paren];
                found.random |= window.eq_ignore_ascii_case(RANDOM);
            }
            b'x' | b't' if paren + 1 >= INDEX.len() => {
                let window = &bytes[paren + 1 - INDEX.len()..=paren];
                found.sibling |=
                    window.eq_ignore_ascii_case(INDEX) || window.eq_ignore_ascii_case(COUNT);
            }
            _ => {}
        }
    }
    if has_call && has_either_byte(bytes, b'\\', 0) {
        find_escaped_funcs(bytes, &mut found);
    }
    found
}

/// Backslashes are common in icon font strings, so only escaped function names count.
#[cold]
#[inline(never)]
fn find_escaped_funcs(bytes: &[u8], found: &mut DeclFuncs) {
    let mut from = 0;
    while let Some(paren) = find_byte(bytes, b'(', from) {
        from = paren + 1;
        let Some(raw) = crate::values::var::escaped_name_at(bytes, paren) else {
            continue;
        };
        let name = crate::syntax::tokenizer::unescape_css(raw);
        found.attr |= name.eq_ignore_ascii_case("attr");
        found.subst |=
            found.attr || name.eq_ignore_ascii_case("var") || name.eq_ignore_ascii_case("env");
        found.random |= name.eq_ignore_ascii_case("random");
        found.sibling |= name.eq_ignore_ascii_case("sibling-index")
            || name.eq_ignore_ascii_case("sibling-count");
    }
}

/// Whether declaration text uses a font-relative unit such as `ch`, `lh` or `rch`.
pub(crate) fn contains_font_relative_unit(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if !bytes[i].is_ascii_alphabetic() {
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
            i += 1;
        }
        if start == 0 || !matches!(bytes[start - 1], b'0'..=b'9' | b'.') {
            continue;
        }
        let unit = &bytes[start..i];
        if [
            &b"ch"[..],
            &b"ex"[..],
            &b"cap"[..],
            &b"ic"[..],
            &b"lh"[..],
            &b"rch"[..],
            &b"rex"[..],
            &b"rcap"[..],
            &b"ric"[..],
            &b"rlh"[..],
        ]
        .iter()
        .any(|candidate| unit.eq_ignore_ascii_case(candidate))
        {
            return true;
        }
    }
    false
}

/// Whether any rule declaration in the index may call sibling-index() or sibling-count().
fn index_uses_sibling_values(index: &RuleIndex) -> bool {
    index.has_sibling_func
}

fn hash_optional_text(value: Option<&str>) -> u64 {
    let Some(value) = value else {
        return 0;
    };
    // Keep present-value hashes nonzero so absent values never collide.
    fnv_bytes(FNV_OFFSET, value.as_bytes()).max(1)
}

fn parse_inline_decls(
    style_text: &str,
    limits: &StyleLimits,
    custom: &mut CustomNameSink<'_>,
    ctx: Context<'_>,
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
            ctx,
        );
    }
    decls
}

/// Unique inline style texts kept in the per-pass parse cache.
const INLINE_CACHE_SLOTS: usize = 128;
/// Byte cap on inline style text kept in the shared declaration arena.
const INLINE_ARENA_CAP: usize = 64 * 1024;

/// Parses and caches an inline style; the flag marks a parse that must be rolled back.
#[allow(clippy::too_many_arguments)]
fn inline_decls<'c>(
    style_text: &str,
    base: Option<&str>,
    limits: &StyleLimits,
    cache: &'c mut TextMap<String, Vec<IndexedDecl>>,
    overflow: &'c mut Vec<IndexedDecl>,
    names: &mut Vec<TextSpan>,
    arena: &mut String,
    custom_base: u32,
    ctx: Context<'_>,
) -> (&'c [IndexedDecl], bool) {
    let key_owned;
    let key: &str = match base {
        Some(base) => {
            key_owned = format!("{base}\0{style_text}");
            &key_owned
        }
        None => style_text,
    };
    if !cache.contains_key(key) {
        let mut custom = CustomNameSink::new(names, custom_base, arena);
        let decls = parse_inline_decls(style_text, limits, &mut custom, ctx);
        let entry_bytes = decls
            .len()
            .saturating_mul(std::mem::size_of::<IndexedDecl>())
            .saturating_add(key.len());
        let cached_bytes: usize = cache
            .iter()
            .map(|(key, decls)| {
                decls
                    .len()
                    .saturating_mul(std::mem::size_of::<IndexedDecl>())
                    .saturating_add(key.len())
            })
            .sum();
        let full = cache.len() >= INLINE_CACHE_SLOTS
            || style_text.len() > INLINE_ARENA_CAP
            || arena.len() > INLINE_ARENA_CAP
            || cached_bytes.saturating_add(entry_bytes) > INLINE_ARENA_CAP;
        if full {
            *overflow = decls;
            return (overflow.as_slice(), true);
        }
        cache.insert(key.to_owned(), decls);
    }
    (cache.get(key).map_or(&[], Vec::as_slice), false)
}

#[inline(never)]
fn apply_shared_pseudos(
    styles: &mut DocumentStyles,
    node: NodeId,
    entry: &ShareEntry,
    is_restyle: bool,
) {
    if entry.before == NO_STYLE
        && entry.after == NO_STYLE
        && entry.marker == NO_STYLE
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
        if style == NO_STYLE {
            drop_pseudo_style(styles, node, pseudo, is_restyle);
        } else {
            styles.write_style(node.as_usize() as u32, Some(pseudo), Some(style));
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
        styles.write_style(node.as_usize() as u32, Some(pseudo), None);
    }
}

const PSEUDO_SWEEP_FLOOR: usize = 16;

/// Drops pseudo styles of nodes no longer reachable from the document root.
fn sweep_pseudo_styles_if_needed<D: DomView>(dom: &D, styles: &mut DocumentStyles) {
    let floor = PSEUDO_SWEEP_FLOOR.max(dom.node_count() / 8);
    let threshold = styles.pseudo_sweep_at.saturating_mul(2).max(floor);
    let spare = styles.pseudo_styles.len().saturating_mul(4).max(32);
    if styles.pseudo_styles.len() <= threshold && styles.pseudo_styles.capacity() <= spare {
        return;
    }
    let mut live = vec![false; dom.node_count()];
    let mut stack = vec![dom.root()];
    while let Some(node) = stack.pop() {
        if let Some(slot) = live.get_mut(node.as_usize()) {
            *slot = true;
        }
        if let Some(sibling) = dom.next_sibling(node) {
            stack.push(sibling);
        }
        if let Some(child) = dom.first_child(node) {
            stack.push(child);
        }
    }
    let dead: Vec<(u32, PseudoElement)> = styles
        .pseudo_styles
        .keys()
        .copied()
        .filter(|&(idx, _)| !live.get(idx as usize).copied().unwrap_or(false))
        .collect();
    for (idx, pseudo) in dead {
        styles.write_style(idx, Some(pseudo), None);
    }
    if styles.pseudo_styles.capacity() > styles.pseudo_styles.len().saturating_mul(4).max(32) {
        styles.pseudo_styles.shrink_to_fit();
    }
    styles.pseudo_sweep_at = styles.pseudo_styles.len();
}

fn drop_all_pseudo_styles(styles: &mut DocumentStyles, node: NodeId, is_restyle: bool) {
    if !is_restyle || styles.pseudo_styles.is_empty() {
        return;
    }
    let idx = node.as_usize() as u32;
    for pseudo in [
        PseudoElement::Before,
        PseudoElement::After,
        PseudoElement::Marker,
    ] {
        styles.write_style(idx, Some(pseudo), None);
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
        border_image_reset: decl.border_image_reset,
    });
}

fn rule_passes_presence_with(
    rule: &IndexedRule,
    doc_state_mask: ElementState,
    doc_bloom: Option<AncestorFilter>,
) -> bool {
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
/// Highest DOM atom id given a dense bucket-cache slot; others look up directly.
const BUCKET_CACHE_MAX_ATOMS: usize = 4096;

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
    if index >= BUCKET_CACHE_MAX_ATOMS {
        return bucket_slice(buckets, lookup_bucket(buckets, atoms, name, kind));
    }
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
    let mut seen = SeenBuckets::new(seen_epoch, *seen_gen, &buckets.bucket_rules);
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
    bucket_len: usize,
}

impl<'a> SeenBuckets<'a> {
    fn new(epoch: &'a mut Vec<u32>, gen: u32, bucket_rules: &[u32]) -> Self {
        Self {
            ptrs: [0; SEEN_BUCKET_LIMIT],
            len: 0,
            overflow: false,
            epoch,
            gen,
            base: bucket_rules.as_ptr() as usize,
            bucket_len: bucket_rules.len(),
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
            // One slot per bucket entry is the final size, so the table is allocated once.
            let missing = self.bucket_len.saturating_sub(self.epoch.len());
            self.epoch.reserve_exact(missing);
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
                extend_bucket(out, bucket);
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
            extend_bucket(out, bucket);
            return;
        }
        self.overflow = true;
        let ptrs = self.ptrs;
        for known in ptrs {
            self.mark(known);
        }
        self.mark(key);
        extend_bucket(out, bucket);
    }
}

/// Compact in-place shellsort avoiding std pdqsort monomorphization bloat in wasm.
#[inline(never)]
fn shell_sort<T: Ord + Copy>(slice: &mut [T]) {
    let len = slice.len();
    let mut gap = len;
    while gap > 1 {
        // Gaps follow the length: a fixed table goes quadratic past its largest gap.
        gap = (gap * 5 / 11).max(1);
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

/// Rule indexes whose subject compound has `::part()`, the only document rules that reach
/// into a shadow tree.
fn collect_part_rules(index: &RuleIndex) -> (Vec<u32>, u32) {
    let mut out = Vec::new();
    let mut pseudo_bits = 0u32;
    for (idx, rule) in index.rules.iter().enumerate() {
        let subject = rule
            .selector
            .ops
            .iter()
            .take_while(|op| !matches!(op, SelectorOp::Combinator(_)));
        if subject
            .into_iter()
            .any(|op| matches!(op, SelectorOp::Part(_)))
        {
            out.push(idx as u32);
            if let Some(pseudo) = rule.selector.pseudo_element {
                pseudo_bits |= 1u32 << (pseudo as u32);
            }
        }
    }
    (out, pseudo_bits)
}

/// Canonical matched order: ascending rule index with duplicates removed, so the post-match
/// cache key and the winner order do not depend on the bucket visit order.
fn canonical_matched(matched: &mut Vec<(u32, u16)>) {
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

fn extend_scope_buckets<D: DomView>(
    out: &mut Candidates,
    dom: &D,
    node: NodeId,
    index: &RuleIndex,
) {
    let buckets = &index.scope_buckets;
    let atoms = &index.atoms;
    if let Some(tag) = dom.tag_name(node) {
        with_ascii_lower(tag, |lower| {
            extend_bucket(out, buckets.rules_for_tag(atoms, lower));
        });
    }
    if let Some(id) = dom.id_str(node) {
        extend_bucket(out, buckets.rules_for_id(atoms, id));
    }
    dom.for_each_class(node, &mut |class| {
        extend_bucket(out, buckets.rules_for_class(atoms, class));
    });
    extend_bucket(out, buckets.universal_rules());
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
    cache: &mut MatchCache,
) -> bool {
    let plain = list
        .selectors
        .iter()
        .all(|selector| !selector.flags.contains(Flags::HAS_ATTRS));
    let ctx = MatchContext {
        scope_root,
        ancestor_filter: plain.then_some(filter),
        document_sheet: true,
        ..MatchContext::default()
    };
    matches_selector_list_with_cache(dom, node, list, &ctx, cache)
}

fn selectors_use_scope(selectors: &[CompiledSelector]) -> bool {
    selectors
        .iter()
        .any(|selector| selector.flags.contains(Flags::REFERS_TO_SCOPE))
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
        .is_some_and(|atom| index.has_atom_flag(atom, ATOM_FLAG_ANCESTOR_CLASS))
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
        let hash = fnv_bytes(FNV_OFFSET, value.as_bytes());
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

/// Hash of the hint inputs of an element: its hint attributes and the table padding of a cell.
/// Zero when the element has none, so the hint-free caches stay untouched.
#[cold]
#[inline(never)]
fn hint_hash<D: DomView>(dom: &D, node: NodeId) -> u64 {
    let mut hash = 0;
    dom.for_each_attr_name(node, |name| {
        if is_presentational_hint_attr(name) {
            let value = dom.attr_value(node, name).unwrap_or("").as_bytes();
            // Path data is long; its ends and length tell most paths apart.
            let head = value.first_chunk::<16>().map_or(value, |head| head);
            let tail = value.last_chunk::<16>().map_or(&[][..], |tail| tail);
            let mut pair = fnv_str_lower(name) ^ value.len() as u64;
            fold_bytes(&mut pair, head);
            fold_bytes(&mut pair, tail);
            mix_attr_hash(&mut hash, pair);
        }
    });
    let tag = dom.tag_name(node);
    let cell = dom.namespace(node) == crate::dom::NamespaceId::Html && tag.is_some_and(is_cell_tag);
    let padding = cell
        .then(|| crate::hints::table_cellpadding(dom, node))
        .flatten();
    if let Some(raw) = padding {
        let pair = fnv_bytes(FNV_OFFSET, raw.as_bytes()).wrapping_mul(0x9E37_79B9_7F4A_7C15)
            ^ 0x7061_6464_696E_6701;
        mix_attr_hash(&mut hash, pair);
    }
    if let Some(tag) = tag {
        mix_attr_hash(&mut hash, fnv_str_lower(tag));
    }
    if own_direction(dom, node) == Some(true) {
        mix_attr_hash(&mut hash, 0x6469_722d_7274_6c01);
    }
    hash
}

/// Whether two elements get the same hints by `hint_hash`, whatever the attribute order.
#[cold]
#[inline(never)]
fn same_hint_attrs<D: DomView>(dom: &D, a: NodeId, b: NodeId) -> bool {
    let namespace = dom.namespace(a);
    let tag = dom.tag_name(a);
    if namespace != dom.namespace(b) || tag != dom.tag_name(b) {
        return false;
    }
    let subset = |from: NodeId, of: NodeId| {
        let mut same = true;
        dom.for_each_attr_name(from, |name| {
            same = same
                && (!is_presentational_hint_attr(name)
                    || dom.attr_value(from, name) == dom.attr_value(of, name));
        }) && same
    };
    // Equal `dir=auto` attributes still differ when the texts do.
    if !subset(a, b) || !subset(b, a) || own_direction(dom, a) != own_direction(dom, b) {
        return false;
    }
    if namespace == crate::dom::NamespaceId::Html && tag.is_some_and(is_cell_tag) {
        return crate::hints::table_cellpadding(dom, a) == crate::hints::table_cellpadding(dom, b);
    }
    true
}

/// A `bdi` reads its direction from its text without any attribute.
fn is_bdi_tag(tag: &str) -> bool {
    tag.eq_ignore_ascii_case("bdi")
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
    let fast = index.attr_tests.is_empty() && !index.has_any_atom_flag(ATOM_FLAG_STRUCTURAL_ATTR);
    if fast {
        let cell_hint = table_has_cellpadding && dom.tag_name(node).is_some_and(is_cell_tag);
        let has_hints = cell_hint
            || dom.has_any_attr_matching(node, is_presentational_hint_attr)
            || dom.tag_name(node).is_some_and(is_bdi_tag);
        let has_cellpadding = is_table && dom.attr_value(node, "cellpadding").is_some();
        let (inline_hash, has_sibling, inline_attr) = inline_style_scan(dom, node);
        return NodeAttrScan {
            inline_hash,
            attr_key: Some(0),
            has_hints,
            has_cellpadding,
            has_sibling,
            inline_attr,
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
    let tag = dom.tag_name(node);
    let is_cell = tag.is_some_and(is_cell_tag);
    let mut has_hints = (is_cell && table_has_cellpadding) || tag.is_some_and(is_bdi_tag);
    let mut has_cellpadding = false;
    let mut key = 0u64;
    let mut rejected = false;
    let supported = dom.for_each_attr_name(node, |name| {
        has_hints |= is_presentational_hint_attr(name);
        has_cellpadding |= name.eq_ignore_ascii_case("cellpadding");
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
        let (inline_hash, has_sibling, inline_attr) = inline_style_scan(dom, node);
        return NodeAttrScan {
            inline_hash,
            attr_key,
            has_hints: true,
            has_cellpadding: dom.attr_value(node, "cellpadding").is_some(),
            has_sibling,
            inline_attr,
        };
    }
    let (inline_hash, has_sibling, inline_attr) = inline_style_scan(dom, node);
    let attr_key = (!rejected).then_some(key);
    NodeAttrScan {
        inline_hash,
        attr_key,
        has_hints,
        has_cellpadding,
        has_sibling,
        inline_attr,
    }
}

/// Adds one element of a set. The low bit keeps the hash of a set that is not empty nonzero.
fn mix_attr_hash(acc: &mut u64, elem: u64) {
    *acc = (*acc ^ elem.rotate_left((elem & 63) as u32)) | 1;
}

/// FNV-1a offset basis, kept under its local name for `rule_index`.
const FNV_START: u64 = FNV_OFFSET;

/// Continues `hash` with `bytes`; the loop lives in `ascii::fnv_bytes`.
#[inline]
fn fold_bytes(hash: &mut u64, bytes: &[u8]) {
    *hash = fnv_bytes(*hash, bytes);
}

fn attr_test_hash(idx: u32) -> u64 {
    fnv_bytes(FNV_OFFSET, &idx.to_le_bytes())
}

fn fnv_str_lower(name: &str) -> u64 {
    fnv_bytes_lower(FNV_OFFSET, name.as_bytes())
}

fn fnv_pair(name: &str, value: &str) -> u64 {
    let hash = fnv_str_lower(name);
    let hash = fnv_bytes(hash, b"\xff");
    fnv_bytes(hash, value.as_bytes())
}

#[cfg(test)]
mod restyle_tests;

#[cfg(test)]
mod attr_url_tests;

#[cfg(test)]
mod nesting_tests;

#[cfg(test)]
mod tests;
