// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Cascade resolution, origin/layer/scope ordering, and style sharing.

pub mod apply;
pub mod rule_index;

use std::borrow::Cow;

use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use crate::cascade::apply::{apply_declarations_with_registry, ResolveEnv, WinnerDecl};
use crate::cascade::rule_index::{
    build_rule_index, expand_raw_decl, take_paren_group, CascadeKey, IndexedDecl, IndexedRule,
    Origin, RuleIndex,
};
use crate::computed::{CustomPropsId, DisplayMode, StyleId, StylePool};
use crate::cssom::{eval_container_query, ContainerMetrics};
use crate::dom::{DomView, FontMetrics, MediaEnv, NodeId};
use crate::hints::collect_presentational_hints;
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
        let mut resolver = Resolver::new(dom, index, limits, env);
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
    let mut resolver = Resolver::new(dom, &index, &config.limits, resolve_env(media, fonts));
    let mut styles = DocumentStyles {
        node_styles: vec![StyleId::INITIAL; dom.node_count()],
        ..DocumentStyles::default()
    };
    let start = Frame::new(StyleId::INITIAL, AncestorFilter::new(), dom.root());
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
    let mut resolver = Resolver::new(dom, &index, &config.limits, resolve_env(media, fonts));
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
struct PrevSibling {
    node: NodeId,
    style: StyleId,
    fingerprint: u64,
}

struct Frame {
    parent_style: StyleId,
    filter: AncestorFilter,
    next: Option<NodeId>,
    prev: Option<PrevSibling>,
}

impl Frame {
    fn new(parent_style: StyleId, filter: AncestorFilter, node: NodeId) -> Self {
        Self {
            parent_style,
            filter,
            next: Some(node),
            prev: None,
        }
    }
}

struct Resolver<'a, D: DomView> {
    dom: &'a D,
    index: &'a RuleIndex,
    limits: &'a StyleLimits,
    env: ResolveEnv,
    classes: Vec<String>,
    candidates: Candidates,
    expanded: Vec<IndexedDecl>,
    tag_buf: String,
}

impl<'a, D: DomView> Resolver<'a, D> {
    fn new(dom: &'a D, index: &'a RuleIndex, limits: &'a StyleLimits, env: ResolveEnv) -> Self {
        Self {
            dom,
            index,
            limits,
            env,
            classes: Vec::new(),
            candidates: Candidates::new(),
            expanded: Vec::new(),
            tag_buf: String::new(),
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
            filter,
            next: None,
            prev: None,
        }];
        self.visit_node(root, &mut stack, styles);
        1 + self.walk_stack(&mut stack, styles)
    }

    fn visit_node(&mut self, node: NodeId, stack: &mut Vec<Frame>, styles: &mut DocumentStyles) {
        let Some(frame) = stack.last() else {
            return;
        };
        let (parent_style, filter, prev) = (frame.parent_style, frame.filter, frame.prev);
        if !self.dom.is_element(node) {
            styles.node_styles[node.as_usize()] = StyleId::INITIAL;
            if let Some(child) = self.dom.first_child(node) {
                stack.push(Frame::new(parent_style, filter, child));
            }
            return;
        }
        let hints = collect_presentational_hints(self.dom, node);
        let fingerprint = self.dom.element_fingerprint(node);
        let shareable = !self.index.has_structural_rules
            && !self.index.has_attr_rules
            && hints.is_empty()
            && self.dom.id_str(node).is_none()
            && self.dom.inline_style(node).is_none();
        let shared = if shareable {
            prev.filter(|p| {
                p.fingerprint == fingerprint
                    && self.dom.tag_name(p.node) == self.dom.tag_name(node)
                    && same_classes(self.dom, p.node, node, &mut self.classes)
            })
        } else {
            None
        };
        let style = match shared {
            Some(p) => p.style,
            None => self.resolve_uncached(node, parent_style, filter, &hints, &mut styles.pool),
        };
        styles.node_styles[node.as_usize()] = style;
        let is_root = parent_style == StyleId::INITIAL
            && !self
                .dom
                .parent(node)
                .is_some_and(|p| self.dom.is_element(p));
        if is_root {
            self.env.root_font_size = styles.pool.get(style).font_size;
        }
        self.resolve_pseudo_styles(node, filter, style, styles);
        if let Some(frame) = stack.last_mut() {
            frame.prev = shareable.then_some(PrevSibling {
                node,
                style,
                fingerprint,
            });
        }
        if let Some(child) = self.dom.first_child(node) {
            let mut child_filter = filter;
            let dom = self.dom;
            push_ancestor_keys(dom, node, &mut child_filter, &mut self.tag_buf);
            stack.push(Frame::new(style, child_filter, child));
        }
    }

    fn resolve_uncached(
        &mut self,
        node: NodeId,
        parent_style: StyleId,
        filter: AncestorFilter,
        hints: &[(PropertyId, String)],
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
            if !self.container_matches(rule, parent_style, pool) {
                continue;
            }
            let Some(hops) = self.match_rule(node, rule, filter) else {
                continue;
            };
            let start = rule.decl_start as usize;
            let end = start.saturating_add(rule.decl_len as usize);
            for decl in index.decls.get(start..end).unwrap_or(&[]) {
                push_winner(&mut winners, rule_key(rule, decl, hops), decl);
            }
        }
        for (order, (property, value)) in hints.iter().enumerate() {
            let key = simple_key(Origin::PresentationalHint, false, order as u32);
            let text = value.as_str();
            let property = *property;
            winners.push(WinnerDecl {
                key,
                property,
                custom_name: None,
                value: text,
                pending_shorthand: None,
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
        let Some(prelude) = rule.container_query.as_deref() else {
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
        let custom = pool.get(parent_style).custom_props;
        let resolved = resolve_style_queries(prelude, custom, pool);
        fn no_lookup(_: &str) -> Option<&str> {
            None
        }
        eval_container_query(&resolved, &[metrics], &no_lookup, self.limits)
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

fn resolve_style_queries<'a>(
    prelude: &'a str,
    custom: CustomPropsId,
    pool: &StylePool,
) -> Cow<'a, str> {
    let has_style = prelude
        .as_bytes()
        .windows(6)
        .any(|w| w.eq_ignore_ascii_case(b"style("));
    if !has_style {
        return Cow::Borrowed(prelude);
    }
    let lower = prelude.to_ascii_lowercase();
    let mut out = String::with_capacity(prelude.len());
    let mut cursor = 0usize;
    while let Some(rel) = lower.get(cursor..).and_then(|s| s.find("style(")) {
        let start = cursor + rel;
        let prev = start.checked_sub(1).and_then(|i| prelude.as_bytes().get(i));
        if prev.is_some_and(|&b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
            out.push_str(prelude.get(cursor..start + 1).unwrap_or(""));
            cursor = start + 1;
            continue;
        }
        let Some((inner, after)) = prelude.get(start + 5..).and_then(take_paren_group) else {
            break;
        };
        out.push_str(prelude.get(cursor..start).unwrap_or(""));
        let hit = style_query_matches(inner, custom, pool);
        out.push_str(if hit {
            "(min-width: 0px)"
        } else {
            "(max-width: -1px)"
        });
        cursor = prelude.len() - after.len();
    }
    if out.is_empty() && cursor == 0 {
        return Cow::Borrowed(prelude);
    }
    out.push_str(prelude.get(cursor..).unwrap_or(""));
    Cow::Owned(out)
}

fn style_query_matches(inner: &str, custom: CustomPropsId, pool: &StylePool) -> bool {
    let Some((name, expected)) = inner.split_once(':') else {
        return pool
            .lookup_atom(inner.trim())
            .is_some_and(|atom| pool.get_custom_prop(custom, atom).is_some());
    };
    pool.lookup_atom(name.trim())
        .and_then(|atom| pool.get_custom_prop(custom, atom))
        .is_some_and(|actual| actual.trim().eq_ignore_ascii_case(expected.trim()))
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
