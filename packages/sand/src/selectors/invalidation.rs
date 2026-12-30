// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![forbid(unsafe_code)]

use crate::ascii::eq_ci_any;
use crate::dom::{DomView, ElementState, NodeId};
use crate::hash::TextMap;
use crate::hints::is_presentational_hint_attr;
use crate::selectors::directionality::auto_direction_root;
use rustc_hash::{FxHashMap, FxHashSet};

use super::dependencies::{visit_op_dependencies, Dependency};
use super::{visit_selector_ops, Combinator, CompiledSelector, PseudoClass, SelectorOp};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct InvalidationScope {
    pub self_dirty: bool,
    pub descendants: bool,
    /// Number of following element siblings a `+` chain can reach.
    pub next_siblings: u16,
    pub siblings: bool,
    /// Restyle every child of the changed node's parent and their subtrees.
    pub parent_children: bool,
    pub document: bool,
}

impl InvalidationScope {
    pub fn merge(&mut self, other: Self) {
        self.self_dirty |= other.self_dirty;
        self.descendants |= other.descendants;
        self.next_siblings = self.next_siblings.max(other.next_siblings);
        self.siblings |= other.siblings;
        self.parent_children |= other.parent_children;
        self.document |= other.document;
    }
}

/// How far a mark reaches: the element alone, or it and every descendant.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DirtyMark {
    SelfOnly,
    Subtree,
}

/// One DOM change that can invalidate styles.
#[derive(Clone, Copy, Debug)]
pub enum Change<'a> {
    Class(&'a str),
    Id(&'a str),
    Attr(&'a str),
    State(ElementState),
    Subtree,
    Children,
    Text,
}

/// A necessary condition on an element for a rule subject or a `:has()` compound.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Feature {
    Any,
    Tag(Box<str>),
    Class(Box<str>),
    Id(Box<str>),
    Attr(Box<str>),
}

impl Feature {
    fn matches_element<D: DomView>(&self, dom: &D, node: NodeId) -> bool {
        if !dom.is_element(node) {
            return false;
        }
        match self {
            Self::Any => true,
            Self::Tag(name) => dom
                .tag_name(node)
                .is_some_and(|tag| tag.eq_ignore_ascii_case(name)),
            Self::Class(name) => dom.has_class(node, name, true),
            Self::Id(name) => dom
                .id_str(node)
                .is_some_and(|id| id.eq_ignore_ascii_case(name)),
            Self::Attr(name) => dom.has_attr(node, name),
        }
    }

    fn matches_change(&self, change: Change<'_>) -> bool {
        match (self, change) {
            (Self::Class(a), Change::Class(b)) => a.eq_ignore_ascii_case(b),
            (Self::Class(_), Change::Attr(n)) => n.eq_ignore_ascii_case("class"),
            (Self::Id(a), Change::Id(b)) => a.eq_ignore_ascii_case(b),
            (Self::Id(_), Change::Attr(n)) => n.eq_ignore_ascii_case("id"),
            (Self::Attr(a), Change::Attr(n)) => a.eq_ignore_ascii_case(n),
            (Self::Attr(a), Change::Class(_)) => a.eq_ignore_ascii_case("class"),
            (Self::Attr(a), Change::Id(_)) => a.eq_ignore_ascii_case("id"),
            _ => false,
        }
    }
}

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
enum Relation {
    SelfNode,
    Descendant,
    NextSibling(u16),
    Siblings,
}

impl Relation {
    fn from_combinator(comb: Combinator, outer: Self) -> Self {
        match comb {
            Combinator::Descendant | Combinator::Child => Self::Descendant,
            Combinator::SubsequentSibling => Self::Siblings,
            Combinator::NextSibling => match outer {
                Self::NextSibling(count) => Self::NextSibling(count.saturating_add(1)),
                Self::Siblings => Self::Siblings,
                Self::SelfNode | Self::Descendant => Self::NextSibling(1),
            },
        }
    }

    fn scope(self) -> InvalidationScope {
        match self {
            Self::SelfNode => InvalidationScope {
                self_dirty: true,
                ..Default::default()
            },
            Self::Descendant => InvalidationScope {
                descendants: true,
                ..Default::default()
            },
            Self::NextSibling(n) => InvalidationScope {
                next_siblings: n,
                ..Default::default()
            },
            Self::Siblings => InvalidationScope {
                siblings: true,
                ..Default::default()
            },
        }
    }
}

#[derive(Clone, Debug)]
struct HasRule {
    features: Box<[Feature]>,
    inner_states: ElementState,
    inner_structural: bool,
    inner_multi: bool,
    outer: Feature,
    anchor: Feature,
    leading: Combinator,
    scope: InvalidationScope,
    subject: Feature,
}

#[derive(Clone, Debug, Default)]
struct Entry {
    scope: InvalidationScope,
    subjects: Option<Box<[Feature]>>,
}

/// Cap on entries across the feature set's three maps.
const MAX_INVALIDATION_ENTRIES: usize = 65_536;

/// Full invalidation scope used once the entry cap is reached.
const fn full_scope() -> InvalidationScope {
    InvalidationScope {
        self_dirty: true,
        descendants: true,
        next_siblings: u16::MAX,
        siblings: true,
        parent_children: true,
        document: true,
    }
}

#[derive(Clone, Debug, Default)]
pub struct RuleFeatureSet {
    classes: TextMap<String, Entry>,
    ids: TextMap<String, Entry>,
    attrs: TextMap<String, Entry>,
    states: FxHashMap<ElementState, Entry>,
    has_rules: Vec<HasRule>,
    /// Whether any rule uses `:empty`, read by text changes.
    pub has_empty: bool,
    /// Whether any rule uses `:dir()`, read by direction and text changes.
    pub has_dir: bool,
    /// Set once the entry cap was hit; queries then invalidate conservatively.
    pub overflowed: bool,
    entry_count: usize,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum KeyKind {
    Class,
    Id,
    Attr,
}

impl RuleFeatureSet {
    /// Collect many selectors while reusing one entry counter across all of them.
    pub fn collect_selectors<'a, I>(&mut self, selectors: I)
    where
        I: IntoIterator<Item = &'a CompiledSelector>,
    {
        let mut seen = FxHashSet::default();
        for sel in selectors {
            if self.overflowed {
                return;
            }
            let subject = ops_subject(&sel.ops);
            self.collect_ops(&sel.ops, Relation::SelfNode, &subject, &mut seen);
        }
    }

    pub fn invalidation_for_class(&self, class: &str) -> Option<InvalidationScope> {
        self.classes.get(class).map(|entry| entry.scope)
    }

    pub fn invalidation_for_id(&self, id: &str) -> Option<InvalidationScope> {
        self.ids.get(id).map(|entry| entry.scope)
    }

    pub fn invalidation_for_attr(&self, attr: &str) -> Option<InvalidationScope> {
        self.attrs.get(attr).map(|entry| entry.scope)
    }

    pub fn scope_for_class(&self, name: &str) -> InvalidationScope {
        self.scope_with_has(self.classes.get(name), Change::Class(name))
    }

    pub fn scope_for_id(&self, name: &str) -> InvalidationScope {
        self.scope_with_has(self.ids.get(name), Change::Id(name))
    }

    pub fn scope_for_attr(&self, name: &str) -> InvalidationScope {
        self.scope_with_has(self.entry(KeyKind::Attr, name), Change::Attr(name))
    }

    fn scope_with_has(&self, entry: Option<&Entry>, change: Change<'_>) -> InvalidationScope {
        if self.overflowed {
            return full_scope();
        }
        let mut scope = entry.map_or_else(InvalidationScope::default, |entry| entry.scope);
        if self.has_rules.iter().any(|rule| {
            rule.features
                .iter()
                .any(|feature| feature.matches_change(change))
        }) {
            scope.document = true;
        }
        scope
    }

    /// Invalidation scope for a change of the `states` bits.
    pub fn state_scope(&self, states: ElementState) -> InvalidationScope {
        if states.is_empty() {
            return InvalidationScope::default();
        }
        if self.overflowed {
            return full_scope();
        }
        let mut out = InvalidationScope::default();
        let mut bits = states.0;
        while bits != 0 {
            let low = bits & bits.wrapping_neg();
            if let Some(entry) = self.states.get(&ElementState(low)) {
                out.merge(entry.scope);
            }
            bits &= bits - 1;
        }
        if self
            .has_rules
            .iter()
            .any(|rule| rule.inner_states.0 & states.0 != 0)
        {
            out.document = true;
        }
        out
    }

    /// Calls `mark` for every element whose style can change for `change` on `node`.
    pub fn for_each_dirty<D: DomView>(
        &self,
        dom: &D,
        node: NodeId,
        change: Change<'_>,
        mark: &mut impl FnMut(NodeId, DirtyMark),
    ) {
        if self.overflowed {
            mark(dom.root(), DirtyMark::Subtree);
            return;
        }
        match change {
            Change::Class(name) | Change::Id(name) | Change::Attr(name) => {
                let kind = match change {
                    Change::Class(_) => KeyKind::Class,
                    Change::Id(_) => KeyKind::Id,
                    _ => KeyKind::Attr,
                };
                if matches!(change, Change::Attr(_)) && eq_ci_any(name, &["class", "id"]) {
                    mark(dom.root(), DirtyMark::Subtree);
                    return;
                }
                if let Some(entry) = self.entry(kind, name) {
                    self.mark_entry(dom, node, entry, mark);
                }
                if kind == KeyKind::Class {
                    if let Some(entry) = self.attrs.get("class") {
                        self.mark_entry(dom, node, entry, mark);
                    }
                } else if kind == KeyKind::Id {
                    if let Some(entry) = self.attrs.get("id") {
                        self.mark_entry(dom, node, entry, mark);
                    }
                }
                if matches!(change, Change::Attr(_))
                    && (name.eq_ignore_ascii_case("style")
                        || is_presentational_hint_attr(name)
                        || inline_reads(dom, node, name))
                {
                    mark(node, DirtyMark::SelfOnly);
                }
                if matches!(change, Change::Attr(_))
                    && eq_ci_any(name, &["dir", "value", "type"])
                    && auto_direction_root(dom, node) != node
                {
                    mark(dom.root(), DirtyMark::Subtree);
                }
                self.mark_has_change(dom, node, change, mark);
            }
            Change::State(states) => {
                let mut bits = states.0;
                while bits != 0 {
                    let low = bits & bits.wrapping_neg();
                    if let Some(entry) = self.states.get(&ElementState(low)) {
                        self.mark_entry(dom, node, entry, mark);
                    }
                    bits &= bits - 1;
                }
                self.mark_has_change(dom, node, Change::State(states), mark);
            }
            Change::Subtree => {
                let root = if self.has_dir {
                    let widest = auto_direction_root(dom, node);
                    if widest != node {
                        widest
                    } else {
                        dom.parent_in_tree(node).unwrap_or(node)
                    }
                } else {
                    auto_direction_root(dom, node)
                };
                if root != node {
                    mark(root, DirtyMark::Subtree);
                }
                self.mark_has_subtree(dom, node, mark);
            }
            Change::Children => {
                mark(node, DirtyMark::Subtree);
                if self.has_dir {
                    mark(dom.root(), DirtyMark::Subtree);
                }
                self.mark_has_subtree(dom, node, mark);
            }
            Change::Text => {
                if self.has_empty {
                    mark(node, DirtyMark::SelfOnly);
                }
                if self.has_dir {
                    mark(dom.root(), DirtyMark::Subtree);
                }
                self.mark_has_text(dom, node, mark);
            }
        }
    }

    fn mark_entry<D: DomView>(
        &self,
        dom: &D,
        node: NodeId,
        entry: &Entry,
        mark: &mut impl FnMut(NodeId, DirtyMark),
    ) {
        let scope = entry.scope;
        if scope.document {
            mark(dom.root(), DirtyMark::Subtree);
            return;
        }
        if scope.parent_children {
            mark(dom.parent(node).unwrap_or(node), DirtyMark::Subtree);
        }
        if scope.self_dirty {
            mark(node, DirtyMark::SelfOnly);
        }
        let subjects = entry.subjects.as_deref();
        if scope.descendants {
            mark_descendants(dom, node, subjects, mark);
        }
        if scope.siblings || scope.next_siblings > 0 {
            mark_siblings(dom, node, scope, subjects, mark);
        }
    }

    fn mark_has_change<D: DomView>(
        &self,
        dom: &D,
        node: NodeId,
        change: Change<'_>,
        mark: &mut impl FnMut(NodeId, DirtyMark),
    ) {
        for rule in &self.has_rules {
            let relevant = match change {
                Change::State(states) => rule.inner_states.0 & states.0 != 0,
                _ => rule
                    .features
                    .iter()
                    .any(|feature| feature.matches_change(change)),
            };
            if !relevant {
                continue;
            }
            let mut visit = |anchor: NodeId| {
                if rule.anchor.matches_element(dom, anchor) {
                    self.mark_has_target(dom, anchor, rule, mark);
                }
            };
            self.walk_anchors(dom, node, rule, &mut visit);
        }
    }

    fn mark_has_subtree<D: DomView>(
        &self,
        dom: &D,
        node: NodeId,
        mark: &mut impl FnMut(NodeId, DirtyMark),
    ) {
        for rule in &self.has_rules {
            let mut elements = Vec::new();
            collect_subtree_elements(dom, node, &mut elements);
            let has_inner = rule.features.is_empty()
                || elements.iter().any(|&element| {
                    rule.features
                        .iter()
                        .any(|feature| feature.matches_element(dom, element))
                });
            if !has_inner && !rule.inner_structural {
                continue;
            }
            let mut visit = |anchor: NodeId| {
                if rule.anchor.matches_element(dom, anchor) {
                    self.mark_has_target(dom, anchor, rule, mark);
                }
            };
            if rule.inner_structural && !matches!(rule.leading, Combinator::Descendant) {
                wide_has_anchors(dom, node, &mut visit);
                continue;
            }
            if matches!(rule.leading, Combinator::Descendant) {
                self.walk_anchors(dom, node, rule, &mut visit);
                continue;
            }
            let outer_ok =
                matches!(rule.outer, Feature::Any) || rule.outer.matches_element(dom, node);
            if outer_ok {
                self.walk_anchors(dom, node, rule, &mut visit);
            }
        }
    }

    fn mark_has_text<D: DomView>(
        &self,
        dom: &D,
        node: NodeId,
        mark: &mut impl FnMut(NodeId, DirtyMark),
    ) {
        for rule in &self.has_rules {
            if !rule.inner_structural {
                continue;
            }
            let matches = rule.features.is_empty()
                || rule
                    .features
                    .iter()
                    .any(|feature| feature.matches_element(dom, node));
            if !matches {
                continue;
            }
            let mut visit = |anchor: NodeId| {
                if rule.anchor.matches_element(dom, anchor) {
                    self.mark_has_target(dom, anchor, rule, mark);
                }
            };
            wide_has_anchors(dom, node, &mut visit);
        }
    }

    fn mark_has_target<D: DomView>(
        &self,
        dom: &D,
        anchor: NodeId,
        rule: &HasRule,
        mark: &mut impl FnMut(NodeId, DirtyMark),
    ) {
        let scope = rule.scope;
        if scope.self_dirty {
            mark(anchor, DirtyMark::SelfOnly);
        }
        let subjects = [rule.subject.clone()];
        if scope.descendants {
            mark_descendants(dom, anchor, Some(&subjects), mark);
        }
        if scope.siblings || scope.next_siblings > 0 {
            mark_siblings(dom, anchor, scope, Some(&subjects), mark);
        }
    }

    fn walk_anchors<D: DomView>(
        &self,
        dom: &D,
        node: NodeId,
        rule: &HasRule,
        visit: &mut impl FnMut(NodeId),
    ) {
        let leading = rule.leading;
        let multi = rule.inner_multi;
        if multi && matches!(leading, Combinator::Descendant | Combinator::Child) {
            let mut parent = element_parent(dom, node);
            while let Some(ancestor) = parent {
                visit(ancestor);
                parent = element_parent(dom, ancestor);
            }
            return;
        }
        if multi
            && matches!(
                leading,
                Combinator::NextSibling | Combinator::SubsequentSibling
            )
        {
            wide_has_anchors(dom, node, visit);
            return;
        }
        match leading {
            Combinator::Descendant => {
                let mut parent = element_parent(dom, node);
                while let Some(ancestor) = parent {
                    visit(ancestor);
                    parent = element_parent(dom, ancestor);
                }
            }
            Combinator::Child => {
                if let Some(parent) = element_parent(dom, node) {
                    visit(parent);
                }
            }
            Combinator::NextSibling => {
                if let Some(previous) = prev_element(dom, node) {
                    visit(previous);
                }
            }
            Combinator::SubsequentSibling => {
                let mut previous = prev_element(dom, node);
                while let Some(sibling) = previous {
                    visit(sibling);
                    previous = prev_element(dom, sibling);
                }
            }
        }
    }

    fn entry(&self, kind: KeyKind, name: &str) -> Option<&Entry> {
        match kind {
            KeyKind::Class => self.classes.get(name),
            KeyKind::Id => self.ids.get(name),
            KeyKind::Attr => {
                if name.bytes().any(|byte| byte.is_ascii_uppercase()) {
                    self.attrs.get(&name.to_ascii_lowercase())
                } else {
                    self.attrs.get(name)
                }
            }
        }
    }

    fn map_mut(&mut self, kind: KeyKind) -> &mut TextMap<String, Entry> {
        match kind {
            KeyKind::Class => &mut self.classes,
            KeyKind::Id => &mut self.ids,
            KeyKind::Attr => &mut self.attrs,
        }
    }

    fn collect_ops(
        &mut self,
        ops: &[SelectorOp],
        mut relation: Relation,
        subject: &Feature,
        seen: &mut FxHashSet<(usize, Relation)>,
    ) {
        for (index, op) in ops.iter().enumerate() {
            if self.overflowed {
                return;
            }
            match op {
                SelectorOp::Combinator(comb) => {
                    relation = Relation::from_combinator(*comb, relation);
                }
                SelectorOp::Has(list) => {
                    let start = ops[..index]
                        .iter()
                        .rposition(|op| matches!(op, SelectorOp::Combinator(_)))
                        .map_or(0, |at| at + 1);
                    let end = ops[index + 1..]
                        .iter()
                        .position(|op| matches!(op, SelectorOp::Combinator(_)))
                        .map_or(ops.len(), |offset| index + 1 + offset);
                    let anchor = compound_feature(&ops[start..end]);
                    self.collect_has(list, relation, subject, &anchor);
                }
                SelectorOp::Is(list) => {
                    if seen.insert((list.as_ptr() as usize, relation)) {
                        self.collect_list(list, relation, subject, seen);
                    }
                }
                SelectorOp::Not(list) => self.collect_list(list, relation, subject, seen),
                SelectorOp::Pseudo(PseudoClass::Host(Some(list)))
                | SelectorOp::Pseudo(PseudoClass::HostContext(list)) => {
                    self.collect_list(list.as_slice(), relation, subject, seen);
                }
                SelectorOp::Pseudo(PseudoClass::Nth(nth)) => {
                    if let Some(of) = &nth.of {
                        self.collect_parent_children(of.as_slice());
                    }
                }
                _ => visit_op_dependencies(op, &mut |dependency| match dependency {
                    Dependency::Class(name) => self.record(KeyKind::Class, name, relation, subject),
                    Dependency::Id(name) => self.record(KeyKind::Id, name, relation, subject),
                    Dependency::Attr(attr) => {
                        self.record(KeyKind::Attr, &attr.name, relation, subject)
                    }
                    Dependency::Lang => self.record(KeyKind::Attr, "lang", relation, subject),
                    Dependency::Dir => ["dir", "value", "type"]
                        .into_iter()
                        .for_each(|name| self.record(KeyKind::Attr, name, relation, subject)),
                    Dependency::Part => self.record(KeyKind::Attr, "part", relation, subject),
                    Dependency::State(states) => self.record_state(states, relation, subject),
                    _ => {}
                }),
            }
        }
    }

    fn collect_list(
        &mut self,
        list: &[CompiledSelector],
        relation: Relation,
        subject: &Feature,
        seen: &mut FxHashSet<(usize, Relation)>,
    ) {
        for selector in list {
            self.collect_ops(&selector.ops, relation, subject, seen);
        }
    }

    /// States inside `:nth-child(… of …)` restyle the parent's children.
    fn collect_parent_children(&mut self, list: &[CompiledSelector]) {
        let scope = InvalidationScope {
            parent_children: true,
            ..Default::default()
        };
        for selector in list {
            visit_selector_ops(&selector.ops, &mut |op| {
                visit_op_dependencies(op, &mut |dependency| {
                    let Dependency::State(states) = dependency else {
                        return;
                    };
                    let mut bits = states.0;
                    while bits != 0 {
                        let low = bits & bits.wrapping_neg();
                        self.states
                            .entry(ElementState(low))
                            .or_default()
                            .scope
                            .merge(scope);
                        bits &= bits - 1;
                    }
                });
            });
        }
    }

    fn collect_has(
        &mut self,
        list: &[CompiledSelector],
        relation: Relation,
        subject: &Feature,
        anchor: &Feature,
    ) {
        for rel in list {
            let ops = &rel.ops;
            let mut inner_end = ops.len();
            let mut leading = Combinator::Descendant;
            if matches!(ops.last(), Some(SelectorOp::Anchor)) {
                inner_end = ops.len().saturating_sub(1);
                if let Some(SelectorOp::Combinator(comb)) = ops.get(inner_end.saturating_sub(1)) {
                    leading = *comb;
                    inner_end -= 1;
                }
            }
            let inner_ops = &ops[..inner_end];
            let mut features = Vec::new();
            let mut inner_states = ElementState::EMPTY;
            let mut inner_structural = false;
            let inner_multi = inner_ops
                .iter()
                .any(|op| matches!(op, SelectorOp::Combinator(_)));
            visit_selector_ops(inner_ops, &mut |op| {
                visit_op_dependencies(op, &mut |dependency| match dependency {
                    Dependency::Class(name) => {
                        push_feature(&mut features, Feature::Class((&name[..]).into()))
                    }
                    Dependency::Id(name) => {
                        push_feature(&mut features, Feature::Id((&name[..]).into()))
                    }
                    Dependency::Tag(name, _) if !name.is_empty() => {
                        push_feature(&mut features, Feature::Tag(name.as_str().into()))
                    }
                    Dependency::Attr(attr) => push_feature(
                        &mut features,
                        Feature::Attr(attr.name.as_str().to_ascii_lowercase().into()),
                    ),
                    Dependency::Lang => push_feature(&mut features, Feature::Attr("lang".into())),
                    Dependency::Dir => ["dir", "value", "type"]
                        .into_iter()
                        .for_each(|name| push_feature(&mut features, Feature::Attr(name.into()))),
                    Dependency::Part => push_feature(&mut features, Feature::Attr("part".into())),
                    Dependency::State(state) => inner_states = inner_states.union(state),
                    Dependency::Combinator(comb) => {
                        if matches!(
                            comb,
                            Combinator::NextSibling | Combinator::SubsequentSibling
                        ) {
                            inner_structural = true;
                        }
                    }
                    Dependency::SiblingPosition
                    | Dependency::Empty
                    | Dependency::Root
                    | Dependency::Scope
                    | Dependency::ShadowHost
                    | Dependency::Descendants => inner_structural = true,
                    Dependency::Nested(_) => {}
                });
            });
            let outer = inner_ops
                .iter()
                .rposition(|op| !matches!(op, SelectorOp::Combinator(_)))
                .map(|start| {
                    let end = inner_ops[start..]
                        .iter()
                        .position(|op| matches!(op, SelectorOp::Combinator(_)))
                        .map_or(inner_ops.len(), |offset| start + offset);
                    compound_feature(&inner_ops[start..end])
                })
                .unwrap_or(Feature::Any);
            self.has_rules.push(HasRule {
                features: features.into_boxed_slice(),
                inner_states,
                inner_structural,
                inner_multi,
                outer,
                anchor: anchor.clone(),
                leading,
                scope: relation.scope(),
                subject: subject.clone(),
            });
        }
    }

    fn record(&mut self, kind: KeyKind, name: &str, relation: Relation, subject: &Feature) {
        if self.overflowed {
            return;
        }
        let scope = relation.scope();
        let subject = (relation != Relation::SelfNode).then(|| subject.clone());
        if !self.merge_existing(kind, name, scope) {
            if self.entry_count >= MAX_INVALIDATION_ENTRIES {
                self.overflowed = true;
                self.drop_maps();
                return;
            }
            self.entry_count += 1;
            self.map_mut(kind).insert(
                name.to_owned(),
                Entry {
                    scope,
                    subjects: None,
                },
            );
        }
        if let Some(subject) = subject {
            if let Some(entry) = self.map_mut(kind).get_mut(name) {
                push_subject(entry, subject);
            }
        }
    }

    fn record_state(&mut self, states: ElementState, relation: Relation, subject: &Feature) {
        let mut bits = states.0;
        while bits != 0 {
            let low = bits & bits.wrapping_neg();
            let entry = self.states.entry(ElementState(low)).or_default();
            entry.scope.merge(relation.scope());
            if relation != Relation::SelfNode {
                push_subject(entry, subject.clone());
            }
            bits &= bits - 1;
        }
    }

    fn merge_existing(&mut self, kind: KeyKind, name: &str, scope: InvalidationScope) -> bool {
        let Some(entry) = self.map_mut(kind).get_mut(name) else {
            return false;
        };
        entry.scope.merge(scope);
        true
    }

    fn add_wide(&mut self, kind: KeyKind, name: &str, scope: InvalidationScope) {
        if self.overflowed {
            return;
        }
        if !self.merge_existing(kind, name, scope) {
            if self.entry_count >= MAX_INVALIDATION_ENTRIES {
                self.overflowed = true;
                self.drop_maps();
                return;
            }
            self.entry_count += 1;
            self.map_mut(kind).insert(
                name.to_owned(),
                Entry {
                    scope,
                    subjects: None,
                },
            );
        }
        if scope.descendants || scope.siblings || scope.next_siblings > 0 {
            if let Some(entry) = self.map_mut(kind).get_mut(name) {
                push_subject(entry, Feature::Any);
            }
        }
    }

    pub fn add_class_scope(&mut self, name: &str, scope: InvalidationScope) {
        self.add_wide(KeyKind::Class, name, scope);
    }

    pub fn add_id_scope(&mut self, name: &str, scope: InvalidationScope) {
        self.add_wide(KeyKind::Id, name, scope);
    }

    pub fn add_attr_scope(&mut self, name: &str, scope: InvalidationScope) {
        self.add_wide(KeyKind::Attr, name, scope);
    }

    fn drop_maps(&mut self) {
        self.classes.clear();
        self.ids.clear();
        self.attrs.clear();
        self.states.clear();
        self.has_rules.clear();
        self.entry_count = 0;
    }
}

fn push_subject(entry: &mut Entry, feature: Feature) {
    match &mut entry.subjects {
        Some(list) => {
            if list.contains(&feature) {
                return;
            }
            let mut next = list.to_vec();
            next.push(feature);
            *list = next.into_boxed_slice();
        }
        None => entry.subjects = Some(Box::new([feature])),
    }
}

fn ops_subject(ops: &[SelectorOp]) -> Feature {
    let end = ops
        .iter()
        .position(|op| matches!(op, SelectorOp::Combinator(_) | SelectorOp::Anchor))
        .unwrap_or(ops.len());
    compound_feature(&ops[..end])
}

fn compound_feature(ops: &[SelectorOp]) -> Feature {
    for op in ops {
        match op {
            SelectorOp::Id(id) => return Feature::Id((&id[..]).into()),
            SelectorOp::Class(class) => return Feature::Class((&class[..]).into()),
            SelectorOp::Tag { name, .. } if !name.is_empty() => {
                return Feature::Tag(name.as_str().into());
            }
            SelectorOp::Attr(attr) => return Feature::Attr(attr.name.as_str().into()),
            _ => {}
        }
    }
    Feature::Any
}

fn push_feature(features: &mut Vec<Feature>, feature: Feature) {
    if !features.contains(&feature) {
        features.push(feature);
    }
}

fn mark_descendants<D: DomView>(
    dom: &D,
    start: NodeId,
    subjects: Option<&[Feature]>,
    mark: &mut impl FnMut(NodeId, DirtyMark),
) {
    let any = subjects.is_none_or(|list| {
        list.is_empty() || list.iter().any(|feature| matches!(feature, Feature::Any))
    });
    if any {
        let mut child = dom.first_child(start);
        while let Some(node) = child {
            if dom.is_element(node) {
                mark(node, DirtyMark::Subtree);
            }
            child = dom.next_sibling(node);
        }
        return;
    }
    let subjects = subjects.unwrap_or(&[]);
    let mut elements = Vec::new();
    collect_subtree_elements(dom, start, &mut elements);
    for element in elements.into_iter().skip(1) {
        if subjects
            .iter()
            .any(|feature| feature.matches_element(dom, element))
        {
            mark(element, DirtyMark::SelfOnly);
        }
    }
}

fn mark_siblings<D: DomView>(
    dom: &D,
    start: NodeId,
    scope: InvalidationScope,
    subjects: Option<&[Feature]>,
    mark: &mut impl FnMut(NodeId, DirtyMark),
) {
    let any = subjects.is_none_or(|list| {
        list.is_empty() || list.iter().any(|feature| matches!(feature, Feature::Any))
    });
    let mut left = if scope.siblings {
        u16::MAX
    } else {
        scope.next_siblings
    };
    let mut sibling = next_element(dom, start);
    while let Some(current) = sibling {
        if left == 0 {
            break;
        }
        if any {
            mark(current, DirtyMark::Subtree);
        } else {
            let subjects = subjects.unwrap_or(&[]);
            let mut elements = Vec::new();
            collect_subtree_elements(dom, current, &mut elements);
            for element in elements {
                if subjects
                    .iter()
                    .any(|feature| feature.matches_element(dom, element))
                {
                    mark(element, DirtyMark::SelfOnly);
                }
            }
        }
        sibling = next_element(dom, current);
        left = left.saturating_sub(1);
    }
}

fn wide_has_anchors<D: DomView>(dom: &D, start: NodeId, visit: &mut impl FnMut(NodeId)) {
    let mut current = Some(start);
    while let Some(node) = current {
        visit(node);
        let mut sibling = prev_element(dom, node);
        while let Some(previous) = sibling {
            visit(previous);
            sibling = prev_element(dom, previous);
        }
        current = dom.parent_in_tree(node);
    }
}

fn collect_subtree_elements<D: DomView>(dom: &D, root: NodeId, out: &mut Vec<NodeId>) {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if dom.is_element(node) {
            out.push(node);
        }
        let mut child = dom.last_child(node);
        while let Some(current) = child {
            stack.push(current);
            child = dom.prev_sibling(current);
        }
    }
}

fn element_parent<D: DomView>(dom: &D, node: NodeId) -> Option<NodeId> {
    dom.parent_in_tree(node)
        .filter(|&parent| dom.is_element(parent))
}

fn prev_element<D: DomView>(dom: &D, node: NodeId) -> Option<NodeId> {
    let mut previous = dom.prev_sibling(node);
    while let Some(sibling) = previous {
        if dom.is_element(sibling) {
            return Some(sibling);
        }
        previous = dom.prev_sibling(sibling);
    }
    None
}

fn next_element<D: DomView>(dom: &D, node: NodeId) -> Option<NodeId> {
    let mut next = dom.next_sibling(node);
    while let Some(sibling) = next {
        if dom.is_element(sibling) {
            return Some(sibling);
        }
        next = dom.next_sibling(sibling);
    }
    None
}

fn inline_reads<D: DomView>(dom: &D, node: NodeId, name: &str) -> bool {
    dom.inline_style(node).is_some_and(|text| {
        crate::values::attr::contains_call(text) && {
            let mut names = Vec::new();
            crate::values::attr::append_names(text, &mut names);
            names.iter().any(|value| value.eq_ignore_ascii_case(name))
        }
    })
}

#[cfg(test)]
mod tests;
