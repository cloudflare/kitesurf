// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Cascade resolution, origin/layer/scope ordering, and style sharing.

#![forbid(unsafe_code)]

pub mod apply;
pub mod rule_index;

use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use crate::cascade::apply::{apply_declarations_with_registry, ResolveEnv, WinnerDecl};
use crate::cascade::rule_index::{
    build_rule_index, expand_raw_decl, with_ascii_lower, CascadeKey, CompiledValue, IndexedDecl,
    IndexedRule, Origin, RuleIndex,
};
use crate::computed::{DisplayMode, StyleId, StylePool};
use crate::cssom::container::{eval_compiled_container_query, ContainerMetrics};
use crate::dom::{DomView, ElementState, FontMetrics, MediaEnv, NodeId};
use crate::hints::collect_presentational_hints_into;
use crate::limits::{SandConfig, StyleLimits};
use crate::properties::PropertyId;
use crate::selectors::{
    matches_selector, matches_selector_list, AncestorFilter, InvalidationScope, MatchContext,
    PseudoElement, Specificity,
};
use crate::syntax::parse_declaration_list;

/// Resolved per-document styles indexed by flat node index.
#[derive(Clone, Debug, Default)]
pub struct DocumentStyles {
    pub pool: StylePool,
    pub node_styles: Vec<StyleId>,
    pub pseudo_styles: FxHashMap<(u32, PseudoElement), StyleId>,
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
        let scope = index.feature_set.scope_for_class(class_name);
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
        let scope = index.feature_set.scope_for_id(id_name);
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
        let scope = index.feature_set.scope_for_attr(attr_name);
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
        let no_match = !scope.self_dirty && !scope.descendants && !scope.siblings;
        if no_match && !index.feature_set.has_has {
            return 0;
        }
        let mut resolver = Resolver::new(dom, index, limits, env, dom.is_quirks_mode());
        if index.feature_set.has_has {
            let root = dom.parent(changed).unwrap_or_else(|| dom.root());
            return resolver.restyle_from(root, self);
        }
        let mut count = resolver.restyle_from(changed, self);
        if scope.siblings {
            let mut next = dom.next_sibling(changed);
            while let Some(sibling) = next {
                next = dom.next_sibling(sibling);
                if dom.is_element(sibling) {
                    count += resolver.restyle_from(sibling, self);
                }
            }
        }
        count
    }
}

pub fn resolve_document<D: DomView, M: MediaEnv, F: FontMetrics>(
    dom: &D,
    media: &M,
    fonts: &F,
    config: &SandConfig,
    author_sheets: &[&str],
) -> DocumentStyles {
    let index = build_rule_index(&config.ua_stylesheet, author_sheets, media, &config.limits);
    let mut resolver = Resolver::new(
        dom,
        &index,
        &config.limits,
        resolve_env(media, fonts),
        config.quirks_mode,
    );
    let mut styles = DocumentStyles {
        node_styles: vec![StyleId::INITIAL; dom.node_count()],
        ..DocumentStyles::default()
    };
    let start = Frame::new(StyleId::INITIAL, 1, AncestorFilter::new(), dom.root());
    resolver.walk_subtree(start, &mut styles);
    styles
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
    let index = build_rule_index(&config.ua_stylesheet, author_sheets, media, &config.limits);
    let mut resolver = Resolver::new(
        dom,
        &index,
        &config.limits,
        resolve_env(media, fonts),
        config.quirks_mode,
    );
    resolver.restyle_from(root, styles);
}

fn resolve_env<M: MediaEnv, F: FontMetrics>(media: &M, fonts: &F) -> ResolveEnv {
    ResolveEnv {
        viewport_width: media.viewport_width(),
        viewport_height: media.viewport_height(),
        dark_mode: media.prefers_dark_color_scheme(),
        root_font_size: fonts.root_font_size(),
        ch_ratio: fonts.ch_ratio(),
        ex_ratio: fonts.ex_ratio(),
        ic_ratio: fonts.ic_ratio(),
        cap_ratio: fonts.cap_ratio(),
    }
}

#[derive(Clone, Copy)]
struct ShareKey {
    parent_equiv: u32,
    parent_style: StyleId,
    state: ElementState,
    fingerprint: u64,
}

#[derive(Clone, Copy)]
struct ShareEntry {
    parent_equiv: u32,
    parent_style: StyleId,
    state: ElementState,
    fingerprint: u64,
    node: NodeId,
    style: StyleId,
    equiv_id: u32,
    before: Option<StyleId>,
    after: Option<StyleId>,
    marker: Option<StyleId>,
}

struct Frame {
    parent_style: StyleId,
    parent_equiv: u32,
    filter: AncestorFilter,
    next: Option<NodeId>,
}

impl Frame {
    fn new(parent_style: StyleId, parent_equiv: u32, filter: AncestorFilter, node: NodeId) -> Self {
        Self {
            parent_style,
            parent_equiv,
            filter,
            next: Some(node),
        }
    }
}

struct Resolver<'a, D: DomView> {
    dom: &'a D,
    index: &'a RuleIndex,
    limits: &'a StyleLimits,
    env: ResolveEnv,
    quirks: bool,
    classes: Vec<String>,
    candidates: Candidates,
    expanded: Vec<IndexedDecl>,
    tag_buf: String,
    hints: Vec<(PropertyId, String)>,
    share_cache: [Option<ShareEntry>; 64],
    next_equiv: u32,
}

impl<'a, D: DomView> Resolver<'a, D> {
    fn new(
        dom: &'a D,
        index: &'a RuleIndex,
        limits: &'a StyleLimits,
        env: ResolveEnv,
        quirks: bool,
    ) -> Self {
        Self {
            dom,
            index,
            limits,
            env,
            quirks,
            classes: Vec::new(),
            candidates: Candidates::new(),
            expanded: Vec::new(),
            tag_buf: String::new(),
            hints: Vec::new(),
            share_cache: std::array::from_fn(|_| None),
            next_equiv: 2,
        }
    }

    fn walk_stack(&mut self, stack: &mut Vec<Frame>, styles: &mut DocumentStyles) -> usize {
        let mut visited = 0usize;
        while let Some(frame) = stack.last_mut() {
            let Some(node) = frame.next else {
                stack.pop();
                continue;
            };
            frame.next = self.dom.next_sibling(node);
            self.visit_node(node, stack, styles);
            visited += 1;
        }
        visited
    }

    fn walk_subtree(&mut self, start: Frame, styles: &mut DocumentStyles) -> usize {
        let mut stack = vec![start];
        self.walk_stack(&mut stack, styles)
    }

    fn restyle_from(&mut self, root: NodeId, styles: &mut DocumentStyles) -> usize {
        let dom = self.dom;
        styles
            .node_styles
            .resize(dom.node_count(), StyleId::INITIAL);
        let parent_style = dom
            .parent(root)
            .map_or(StyleId::INITIAL, |p| styles.style_for(p.as_usize()));
        let mut filter = AncestorFilter::new();
        let mut lower = String::new();
        let mut current = dom.parent(root);
        while let Some(node) = current {
            if dom.is_element(node) {
                push_ancestor_keys(dom, node, &mut filter, &mut lower);
            }
            current = dom.parent(node);
        }
        let mut stack = vec![Frame {
            parent_style,
            parent_equiv: 1,
            filter,
            next: None,
        }];
        self.visit_node(root, &mut stack, styles);
        1 + self.walk_stack(&mut stack, styles)
    }

    fn visit_node(&mut self, node: NodeId, stack: &mut Vec<Frame>, styles: &mut DocumentStyles) {
        let Some(frame) = stack.last() else {
            return;
        };
        let (parent_style, parent_equiv, filter) =
            (frame.parent_style, frame.parent_equiv, frame.filter);
        if !self.dom.is_element(node) {
            styles.node_styles[node.as_usize()] = StyleId::INITIAL;
            if let Some(child) = self.dom.first_child(node) {
                stack.push(Frame::new(parent_style, parent_equiv, filter, child));
            }
            return;
        }
        let node_state = self.dom.element_state(node);
        let fingerprint = self.dom.element_fingerprint(node);
        self.hints.clear();
        collect_presentational_hints_into(self.dom, node, &mut self.hints);
        let is_document_root = parent_style == StyleId::INITIAL
            && !self
                .dom
                .parent(node)
                .is_some_and(|p| self.dom.is_element(p));
        let shareable = self.is_shareable(node, is_document_root);
        let key = ShareKey {
            parent_equiv,
            parent_style,
            state: node_state,
            fingerprint,
        };
        let slot = share_slot(key);
        let hit = if shareable {
            self.lookup_share(slot, key, node)
        } else {
            None
        };
        let (style, child_equiv) = match hit {
            Some(entry) => {
                apply_shared_pseudos(styles, node, &entry);
                (entry.style, entry.equiv_id)
            }
            None => {
                let style =
                    self.resolve_uncached(node, parent_style, node_state, filter, &mut styles.pool);
                if is_document_root {
                    self.env.root_font_size = styles.pool.get(style).font_size;
                }
                self.resolve_pseudo_styles(node, filter, style, styles);
                let my_equiv = self.alloc_equiv();
                if shareable {
                    let entry = ShareEntry {
                        parent_equiv,
                        parent_style,
                        state: node_state,
                        fingerprint,
                        node,
                        style,
                        equiv_id: my_equiv,
                        before: styles.pseudo_style_for(node.as_usize(), PseudoElement::Before),
                        after: styles.pseudo_style_for(node.as_usize(), PseudoElement::After),
                        marker: styles.pseudo_style_for(node.as_usize(), PseudoElement::Marker),
                    };
                    self.store_share(slot, entry);
                }
                (style, my_equiv)
            }
        };
        styles.node_styles[node.as_usize()] = style;
        if let Some(child) = self.dom.first_child(node) {
            let mut child_filter = filter;
            let dom = self.dom;
            push_ancestor_keys(dom, node, &mut child_filter, &mut self.tag_buf);
            stack.push(Frame::new(style, child_equiv, child_filter, child));
        }
    }

    fn is_shareable(&self, node: NodeId, is_document_root: bool) -> bool {
        if is_document_root
            || !self.hints.is_empty()
            || self.index.has_scope_rules
            || self.index.has_unscoped_structural
            || self.dom.inline_style(node).is_some()
            || self.dom.id_str(node).is_some()
        {
            return false;
        }
        if self
            .dom
            .has_any_attr_matching(node, |a| self.index.is_referenced_attr(a))
        {
            return false;
        }
        !self.tag_is_structural(node)
    }

    fn tag_is_structural(&self, node: NodeId) -> bool {
        if self.index.structural_tags.is_empty() {
            return false;
        }
        let Some(tag) = self.dom.tag_name(node) else {
            return false;
        };
        with_ascii_lower(tag, |lower| {
            self.index
                .atoms
                .get(lower)
                .is_some_and(|atom| self.index.structural_tags.contains(&atom))
        })
    }

    fn lookup_share(&mut self, slot: usize, key: ShareKey, node: NodeId) -> Option<ShareEntry> {
        let entry = self.share_cache.get(slot).copied().flatten()?;
        let same = entry.parent_equiv == key.parent_equiv
            && entry.parent_style == key.parent_style
            && entry.state == key.state
            && entry.fingerprint == key.fingerprint
            && self.dom.tag_name(entry.node) == self.dom.tag_name(node)
            && same_classes(self.dom, entry.node, node, &mut self.classes);
        same.then_some(entry)
    }

    fn store_share(&mut self, slot: usize, entry: ShareEntry) {
        if let Some(slot_ref) = self.share_cache.get_mut(slot) {
            *slot_ref = Some(entry);
        }
    }

    fn alloc_equiv(&mut self) -> u32 {
        let id = self.next_equiv;
        self.next_equiv = self.next_equiv.wrapping_add(1).max(2);
        id
    }

    fn resolve_uncached(
        &mut self,
        node: NodeId,
        parent_style: StyleId,
        node_state: ElementState,
        filter: AncestorFilter,
        pool: &mut StylePool,
    ) -> StyleId {
        let dom = self.dom;
        let index = self.index;
        let candidates = &mut self.candidates;
        candidates.clear();
        gather_candidates(dom, index, node, candidates, &mut self.tag_buf);
        let mut winners: Winners<'_> = SmallVec::new();
        for &idx in &self.candidates {
            let Some(rule) = index.rules.get(idx as usize) else {
                continue;
            };
            if rule.requires_state.0 != 0
                && (node_state.0 & rule.requires_state.0) != rule.requires_state.0
            {
                continue;
            }
            if !self.container_matches(rule, parent_style, pool) {
                continue;
            }
            let hops = if rule.is_trivial_single && !self.quirks {
                0
            } else {
                match self.match_rule(node, rule, filter) {
                    Some(hops) => hops,
                    None => continue,
                }
            };
            let start = rule.decl_start as usize;
            let end = start.saturating_add(rule.decl_len as usize);
            for decl in index.decls.get(start..end).unwrap_or(&[]) {
                push_winner(&mut winners, rule_key(rule, decl, hops), decl);
            }
        }
        for (order, (property, value)) in self.hints.iter().enumerate() {
            let key = simple_key(Origin::PresentationalHint, false, order as u32);
            winners.push(WinnerDecl {
                key,
                property: *property,
                custom_name: None,
                value: value.as_str(),
                pending_shorthand: None,
                compiled: CompiledValue::Raw,
            });
        }
        if let Some(style_text) = dom.inline_style(node) {
            self.expanded.clear();
            let raw = parse_declaration_list(style_text, self.limits);
            for decl in &raw {
                let name = decl.name_span.slice(style_text);
                let value = decl.value_span.slice(style_text);
                expand_raw_decl(name, value, decl.important, self.limits, &mut self.expanded);
            }
            for (order, decl) in self.expanded.iter().enumerate() {
                let key = simple_key(Origin::Inline, decl.important, order as u32);
                push_winner(&mut winners, key, decl);
            }
        }
        let resolved = apply_declarations_with_registry(
            parent_style,
            &mut winners,
            self.env,
            self.limits,
            &index.properties,
            pool,
        );
        drop(winners);
        if self.expanded.capacity() > 256 {
            self.expanded = Vec::new();
        }
        resolved
    }

    fn match_rule(&self, node: NodeId, rule: &IndexedRule, filter: AncestorFilter) -> Option<u16> {
        if rule.selector.pseudo_element.is_some() {
            return None;
        }
        self.match_rule_selector(node, rule, filter)
    }

    fn match_rule_for_pseudo(
        &self,
        node: NodeId,
        rule: &IndexedRule,
        filter: AncestorFilter,
        pseudo: PseudoElement,
    ) -> Option<u16> {
        if rule.selector.pseudo_element != Some(pseudo) {
            return None;
        }
        self.match_rule_selector(node, rule, filter)
    }

    fn match_rule_selector(
        &self,
        node: NodeId,
        rule: &IndexedRule,
        filter: AncestorFilter,
    ) -> Option<u16> {
        let scope_ctx = MatchContext::default();
        let mut scope_root = None;
        let mut hops = 0u16;
        if let Some(root_list) = rule.scope_root.as_ref() {
            let mut current = Some(node);
            loop {
                let candidate = current?;
                let limited = rule.scope_limit.as_ref().is_some_and(|list| {
                    matches_selector_list(self.dom, candidate, list, &scope_ctx).is_some()
                });
                if limited {
                    return None;
                }
                if matches_selector_list(self.dom, candidate, root_list, &scope_ctx).is_some() {
                    scope_root = Some(candidate);
                    break;
                }
                hops = hops.saturating_add(1);
                current = if self.dom.has_shadow_roots() {
                    self.dom.flat_parent(candidate)
                } else {
                    self.dom.parent(candidate)
                };
            }
        }
        let ctx = MatchContext {
            scope_root,
            ancestor_filter: rule.selector.features.attrs.is_empty().then_some(filter),
            ..MatchContext::default()
        };
        matches_selector(self.dom, node, &rule.selector, &ctx).then_some(hops)
    }

    fn container_matches(
        &self,
        rule: &IndexedRule,
        parent_style: StyleId,
        pool: &StylePool,
    ) -> bool {
        let Some(query) = rule.container_query.as_ref() else {
            return true;
        };
        let (width, height) = (self.env.viewport_width, self.env.viewport_height);
        let metrics = ContainerMetrics {
            name: None,
            width: Some(width),
            height: Some(height),
            inline_size: Some(width),
            block_size: Some(height),
        };
        fn no_lookup(_: &str) -> Option<&'static str> {
            None
        }
        if !query.has_style_queries() {
            return eval_compiled_container_query(query, &[metrics], &no_lookup, self.limits);
        }
        let custom = pool.get(parent_style).custom_props;
        let lookup = |name: &str| {
            pool.lookup_atom(name.trim())
                .and_then(|atom| pool.get_custom_prop(custom, atom))
        };
        eval_compiled_container_query(query, &[metrics], &lookup, self.limits)
    }

    fn pseudo_of(&self, idx: u32) -> Option<PseudoElement> {
        let pseudo = self
            .index
            .rules
            .get(idx as usize)?
            .selector
            .pseudo_element?;
        matches!(
            pseudo,
            PseudoElement::Before | PseudoElement::After | PseudoElement::Marker
        )
        .then_some(pseudo)
    }

    fn resolve_pseudo_styles(
        &mut self,
        node: NodeId,
        filter: AncestorFilter,
        parent_style: StyleId,
        styles: &mut DocumentStyles,
    ) {
        if !self.index.has_pseudo_rules {
            return;
        }
        let list_item = styles.pool.get(parent_style).display == DisplayMode::ListItem;
        let mut present = [false; 3];
        for &idx in &self.candidates {
            let Some(pseudo) = self.pseudo_of(idx) else {
                continue;
            };
            let Some(rule) = self.index.rules.get(idx as usize) else {
                continue;
            };
            let slot = match pseudo {
                PseudoElement::Before => 0,
                PseudoElement::After => 1,
                _ => 2,
            };
            if rule.has_content_decl || (slot == 2 && list_item) {
                present[slot] = true;
            }
        }
        let pseudos = [
            PseudoElement::Before,
            PseudoElement::After,
            PseudoElement::Marker,
        ];
        if !present.iter().any(|&flag| flag) && styles.pseudo_styles.is_empty() {
            return;
        }
        for (slot, pseudo) in pseudos.into_iter().enumerate() {
            if present[slot] {
                self.resolve_pseudo_style(node, pseudo, filter, parent_style, styles);
            } else {
                styles
                    .pseudo_styles
                    .remove(&(node.as_usize() as u32, pseudo));
            }
        }
    }

    fn resolve_pseudo_style(
        &mut self,
        node: NodeId,
        pseudo: PseudoElement,
        filter: AncestorFilter,
        parent_style: StyleId,
        styles: &mut DocumentStyles,
    ) {
        let mut winners: Winners<'_> = SmallVec::new();
        for &idx in &self.candidates {
            let Some(rule) = self.index.rules.get(idx as usize) else {
                continue;
            };
            if !self.container_matches(rule, parent_style, &styles.pool) {
                continue;
            }
            let Some(hops) = self.match_rule_for_pseudo(node, rule, filter, pseudo) else {
                continue;
            };
            let start = rule.decl_start as usize;
            let end = start.saturating_add(rule.decl_len as usize);
            for decl in self.index.decls.get(start..end).unwrap_or(&[]) {
                push_winner(&mut winners, rule_key(rule, decl, hops), decl);
            }
        }
        if winners.is_empty() {
            styles
                .pseudo_styles
                .remove(&(node.as_usize() as u32, pseudo));
            return;
        }
        let (env, limits, properties) = (self.env, self.limits, &self.index.properties);
        let pseudo_id = apply_declarations_with_registry(
            parent_style,
            &mut winners,
            env,
            limits,
            properties,
            &mut styles.pool,
        );
        styles
            .pseudo_styles
            .insert((node.as_usize() as u32, pseudo), pseudo_id);
    }
}

type Candidates = SmallVec<[u32; 32]>;
type Winners<'a> = SmallVec<[WinnerDecl<'a>; 16]>;

fn share_slot(key: ShareKey) -> usize {
    let mut hash = u64::from(key.parent_equiv).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    hash ^= u64::from(key.parent_style.0).rotate_left(32);
    hash = hash.rotate_left(27) ^ u64::from(key.state.0);
    hash = hash.wrapping_mul(0xBF58_476D_1CE4_E5B9) ^ key.fingerprint;
    ((hash ^ (hash >> 32)) as usize) & 63
}

fn apply_shared_pseudos(styles: &mut DocumentStyles, node: NodeId, entry: &ShareEntry) {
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
            None => {
                styles.pseudo_styles.remove(&key);
            }
        }
    }
}

fn rule_key(rule: &IndexedRule, decl: &IndexedDecl, hops: u16) -> CascadeKey {
    CascadeKey::new(
        rule.origin,
        decl.important,
        rule.layer_rank,
        hops,
        rule.selector.specificity,
        rule.source_order,
    )
}

fn simple_key(origin: Origin, important: bool, order: u32) -> CascadeKey {
    CascadeKey::new(origin, important, 0, 0, Specificity::ZERO, order)
}

fn push_winner<'w>(out: &mut Winners<'w>, key: CascadeKey, decl: &'w IndexedDecl) {
    let custom = decl.custom_name.as_deref();
    let value = decl.value.as_str();
    out.push(WinnerDecl {
        key,
        property: decl.property,
        custom_name: custom,
        value,
        pending_shorthand: decl.pending_shorthand,
        compiled: decl.compiled,
    });
}

fn gather_candidates<D: DomView>(
    dom: &D,
    index: &RuleIndex,
    node: NodeId,
    out: &mut Candidates,
    tag_buf: &mut String,
) {
    if let Some(tag) = dom.tag_name(node) {
        let lower = if tag.bytes().any(|b| b.is_ascii_uppercase()) {
            tag_buf.clear();
            tag_buf.push_str(tag);
            tag_buf.make_ascii_lowercase();
            tag_buf.as_str()
        } else {
            tag
        };
        out.extend_from_slice(index.rules_for_tag(lower));
    }
    if let Some(id) = dom.id_str(node) {
        out.extend_from_slice(index.rules_for_id(id));
    }
    dom.for_each_class(node, &mut |class| {
        out.extend_from_slice(index.rules_for_class(class));
    });
    out.extend_from_slice(&index.by_attr);
    out.extend_from_slice(index.universal_rules());
    out.sort_unstable();
    out.dedup();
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

fn fill_classes<D: DomView>(dom: &D, node: NodeId, scratch: &mut Vec<String>) -> usize {
    let mut count = 0usize;
    dom.for_each_class(node, &mut |class| {
        match scratch.get_mut(count) {
            Some(slot) => {
                slot.clear();
                slot.push_str(class);
            }
            None => scratch.push(class.to_owned()),
        }
        count += 1;
    });
    count
}

fn same_classes<D: DomView>(dom: &D, a: NodeId, b: NodeId, scratch: &mut Vec<String>) -> bool {
    let count = fill_classes(dom, a, scratch);
    let mut index = 0usize;
    let mut same = true;
    dom.for_each_class(b, &mut |class| {
        let matches = index < count && scratch.get(index).map(String::as_str) == Some(class);
        same &= matches;
        index += 1;
    });
    same && index == count
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::computed::{ComputedBox, Direction, DisplayMode, LengthPct, LengthPctAuto, Rgba8};
    use crate::dom::{DefaultFontMetrics, DefaultMediaEnv, TestDom};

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
        let rare = styles.pool.rare_layout(boxed.rare_layout);
        assert_eq!(rare.padding[3], LengthPct::Px(128.0));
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
        let ltr_pad = styles.pool.rare_layout(ltr_box.rare_layout).padding[1];
        assert_eq!(ltr_pad, LengthPct::Px(4.0));
        let rtl_box = computed(&styles, rtl);
        assert_eq!(rtl_box.direction, Direction::Rtl);
        assert_eq!(rtl_box.margin[1], LengthPctAuto::Px(10.0));
        let rtl_pad = styles.pool.rare_layout(rtl_box.rare_layout).padding[3];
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
        let extra = styles.pool.cssom_extra(boxed.cssom_extra);
        assert_eq!(extra.content.as_deref(), Some("\"hi\""));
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
    fn container_query_matches_viewport_width() {
        let mut dom = TestDom::new();
        let root = dom.root();
        let card = element(&mut dom, root, "div", &[("class", "card")]);
        let css = "@container (min-width: 400px) { .card { display: flex; } }";
        let config = SandConfig::default();
        let wide = DefaultMediaEnv {
            width: 800.0,
            height: 600.0,
            ..Default::default()
        };
        let styles = resolve_document(&dom, &wide, &DefaultFontMetrics, &config, &[css]);
        assert_eq!(computed(&styles, card).display, DisplayMode::Flex);
        let narrow = DefaultMediaEnv {
            width: 300.0,
            height: 600.0,
            ..Default::default()
        };
        let styles = resolve_document(&dom, &narrow, &DefaultFontMetrics, &config, &[css]);
        assert_eq!(computed(&styles, card).display, DisplayMode::Inline);
    }
}
