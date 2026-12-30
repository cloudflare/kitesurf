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
        match self {
            Self::Any => dom.is_element(node),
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
        let mut scope = InvalidationScope::default();
        match self {
            Self::SelfNode => scope.self_dirty = true,
            Self::Descendant => scope.descendants = true,
            Self::NextSibling(n) => scope.next_siblings = n,
            Self::Siblings => scope.siblings = true,
        }
        scope
    }
}

#[derive(Clone, Debug)]
struct HasRule {
    features: Box<[Feature]>,
    inner_states: ElementState,
    inner_structural: bool,
    anchor: Feature,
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
    /// Whether any rule reads sibling position or sibling combinators.
    pub has_structural: bool,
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
            let subject = compound_feature(&sel.ops);
            self.collect_ops(&sel.ops, Relation::SelfNode, &subject, &mut seen);
        }
    }

    fn scope_for(&self, kind: KeyKind, name: &str) -> InvalidationScope {
        let change = match kind {
            KeyKind::Class => Change::Class(name),
            KeyKind::Id => Change::Id(name),
            KeyKind::Attr => Change::Attr(name),
        };
        self.scope_with_has(self.entry(kind, name), change)
    }

    pub fn scope_for_class(&self, name: &str) -> InvalidationScope {
        self.scope_for(KeyKind::Class, name)
    }

    pub fn scope_for_id(&self, name: &str) -> InvalidationScope {
        self.scope_for(KeyKind::Id, name)
    }

    pub fn scope_for_attr(&self, name: &str) -> InvalidationScope {
        self.scope_for(KeyKind::Attr, name)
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
        each_state(states, |state| {
            if let Some(entry) = self.states.get(&state) {
                out.merge(entry.scope);
            }
        });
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
                self.mark_attribute(dom, node, name, change, mark);
            }
            Change::State(states) => self.mark_states(dom, node, states, mark),
            Change::Subtree => {
                let root = self.direction_root(dom, node);
                if root != node {
                    mark(root, DirtyMark::Subtree);
                }
            }
            Change::Children => {
                if self.has_structural {
                    mark(node, DirtyMark::Subtree);
                } else if self.has_empty {
                    // A shadow host's content stays styled when its light children change.
                    let reach = if dom.shadow_host(node).is_some() {
                        DirtyMark::Subtree
                    } else {
                        DirtyMark::SelfOnly
                    };
                    mark(node, reach);
                }
                if self.has_dir {
                    mark(dom.root(), DirtyMark::Subtree);
                }
            }
            Change::Text => {
                if self.has_empty {
                    mark(node, DirtyMark::Subtree);
                }
                if self.has_dir {
                    mark(dom.root(), DirtyMark::Subtree);
                }
            }
        }
        self.mark_has_change(dom, node, change, mark);
    }

    fn direction_root<D: DomView>(&self, dom: &D, node: NodeId) -> NodeId {
        if !self.has_dir {
            return auto_direction_root(dom, node);
        }
        let widest = auto_direction_root(dom, node);
        if widest != node {
            return widest;
        }
        dom.parent_in_tree(node).unwrap_or(node)
    }

    fn mark_attribute<D: DomView>(
        &self,
        dom: &D,
        node: NodeId,
        name: &str,
        change: Change<'_>,
        mark: &mut impl FnMut(NodeId, DirtyMark),
    ) {
        let kind = match change {
            Change::Class(_) => KeyKind::Class,
            Change::Id(_) => KeyKind::Id,
            _ => KeyKind::Attr,
        };
        let attr = matches!(change, Change::Attr(_));
        if attr && eq_ci_any(name, &["class", "id"]) {
            mark(dom.root(), DirtyMark::Subtree);
            return;
        }
        if let Some(entry) = self.entry(kind, name) {
            self.mark_entry(dom, node, entry, mark);
        }
        let alias = match kind {
            KeyKind::Class => Some("class"),
            KeyKind::Id => Some("id"),
            KeyKind::Attr => None,
        };
        if let Some(alias) = alias {
            if let Some(entry) = self.attrs.get(alias) {
                self.mark_entry(dom, node, entry, mark);
            }
        }
        if attr && name.eq_ignore_ascii_case("cellpadding") {
            // Cells below the table read its cellpadding hint.
            mark(node, DirtyMark::Subtree);
        } else if attr
            && (name.eq_ignore_ascii_case("style")
                || is_presentational_hint_attr(name)
                || inline_reads(dom, node, name))
        {
            mark(node, DirtyMark::SelfOnly);
        }
        if attr
            && eq_ci_any(name, &["dir", "value", "type"])
            && auto_direction_root(dom, node) != node
        {
            mark(dom.root(), DirtyMark::Subtree);
        }
    }

    fn mark_states<D: DomView>(
        &self,
        dom: &D,
        node: NodeId,
        states: ElementState,
        mark: &mut impl FnMut(NodeId, DirtyMark),
    ) {
        each_state(states, |state| {
            if let Some(entry) = self.states.get(&state) {
                self.mark_entry(dom, node, entry, mark);
            }
        });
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
        mark_reach(dom, node, scope, entry.subjects.as_deref(), mark);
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
                Change::Class(_) | Change::Id(_) | Change::Attr(_) => rule
                    .features
                    .iter()
                    .any(|feature| feature.matches_change(change)),
                Change::Text => {
                    rule.inner_structural
                        && (rule.features.is_empty()
                            || rule
                                .features
                                .iter()
                                .any(|feature| feature.matches_element(dom, node)))
                }
                Change::Subtree | Change::Children => {
                    rule.inner_structural
                        || matches!(change, Change::Children)
                        || rule.features.is_empty()
                        || feature_in_subtree(dom, node, &rule.features)
                }
            };
            if relevant {
                walk_has(dom, node, rule, mark);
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
                    if matches!(
                        comb,
                        Combinator::NextSibling | Combinator::SubsequentSibling
                    ) {
                        self.has_structural = true;
                    }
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
                        for selector in list.iter() {
                            self.collect_ops(&selector.ops, relation, subject, seen);
                        }
                    }
                }
                SelectorOp::Not(list) => {
                    for selector in list.iter() {
                        self.collect_ops(&selector.ops, relation, subject, seen);
                    }
                }
                SelectorOp::Pseudo(PseudoClass::Host(Some(list))) => {
                    for selector in list.as_slice() {
                        self.collect_ops(&selector.ops, relation, subject, seen);
                    }
                }
                SelectorOp::Pseudo(PseudoClass::HostContext(list)) => {
                    // The host and its ancestors both match the inner list.
                    for selector in list.as_slice() {
                        self.collect_ops(&selector.ops, Relation::SelfNode, subject, seen);
                        self.collect_ops(&selector.ops, Relation::Descendant, subject, seen);
                    }
                }
                SelectorOp::Pseudo(PseudoClass::Nth(nth)) => {
                    self.has_structural = true;
                    if let Some(of) = &nth.of {
                        self.collect_parent_children(of.as_slice());
                    }
                }
                _ => visit_op_dependencies(op, &mut |dependency| {
                    self.record_dependency(dependency, relation, subject);
                }),
            }
        }
    }

    fn record_dependency(
        &mut self,
        dependency: Dependency<'_>,
        relation: Relation,
        subject: &Feature,
    ) {
        match dependency {
            Dependency::Class(name) => self.record(KeyKind::Class, name, relation, subject),
            Dependency::Id(name) => self.record(KeyKind::Id, name, relation, subject),
            Dependency::Attr(attr) => self.record(KeyKind::Attr, &attr.name, relation, subject),
            Dependency::Lang => self.record(KeyKind::Attr, "lang", relation, subject),
            Dependency::Dir => ["dir", "value", "type"]
                .into_iter()
                .for_each(|name| self.record(KeyKind::Attr, name, relation, subject)),
            Dependency::Part => self.record(KeyKind::Attr, "part", relation, subject),
            Dependency::State(states) => self.record_state(states, relation, subject),
            Dependency::SiblingPosition => self.has_structural = true,
            _ => {}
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
                    if let Dependency::State(states) = dependency {
                        self.add_state_scope(states, scope);
                    }
                });
            });
        }
    }

    fn add_state_scope(&mut self, states: ElementState, scope: InvalidationScope) {
        each_state(states, |state| {
            self.states.entry(state).or_default().scope.merge(scope);
        });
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
            if matches!(ops.last(), Some(SelectorOp::Anchor)) {
                inner_end = ops.len().saturating_sub(1);
                if matches!(
                    ops.get(inner_end.saturating_sub(1)),
                    Some(SelectorOp::Combinator(_))
                ) {
                    inner_end -= 1;
                }
            }
            let inner_ops = &ops[..inner_end];
            let mut features = Vec::new();
            let mut inner_states = ElementState::EMPTY;
            let mut inner_structural = false;
            visit_selector_ops(inner_ops, &mut |op| {
                visit_op_dependencies(op, &mut |dependency| match dependency {
                    Dependency::Dir => ["dir", "value", "type"]
                        .into_iter()
                        .for_each(|name| push_feature(&mut features, Feature::Attr(name.into()))),
                    Dependency::State(state) => inner_states = inner_states.union(state),
                    Dependency::Combinator(comb) => {
                        if matches!(
                            comb,
                            Combinator::NextSibling | Combinator::SubsequentSibling
                        ) {
                            inner_structural = true;
                        }
                    }
                    Dependency::Tag("", _) | Dependency::Nested(_) => {}
                    _ => match dependency_feature(dependency) {
                        Some(feature) => push_feature(&mut features, feature),
                        None => inner_structural = true,
                    },
                });
            });
            self.has_rules.push(HasRule {
                features: features.into_boxed_slice(),
                inner_states,
                inner_structural,
                anchor: anchor.clone(),
                scope: relation.scope(),
                subject: subject.clone(),
            });
        }
    }

    fn touch(&mut self, kind: KeyKind, name: &str, scope: InvalidationScope) -> Option<&mut Entry> {
        if self.overflowed {
            return None;
        }
        if !self.merge_existing(kind, name, scope) {
            if self.entry_count >= MAX_INVALIDATION_ENTRIES {
                self.overflowed = true;
                self.drop_maps();
                return None;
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
        self.map_mut(kind).get_mut(name)
    }

    fn record(&mut self, kind: KeyKind, name: &str, relation: Relation, subject: &Feature) {
        let scope = relation.scope();
        let subject = (relation != Relation::SelfNode).then(|| subject.clone());
        let Some(entry) = self.touch(kind, name, scope) else {
            return;
        };
        if let Some(subject) = subject {
            push_subject(entry, subject);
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
        let Some(entry) = self.touch(kind, name, scope) else {
            return;
        };
        if scope.descendants || scope.siblings || scope.next_siblings > 0 {
            push_subject(entry, Feature::Any);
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

fn compound_feature(ops: &[SelectorOp]) -> Feature {
    for op in ops {
        match op {
            SelectorOp::Combinator(_) | SelectorOp::Anchor => break,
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

fn dependency_feature(dependency: Dependency<'_>) -> Option<Feature> {
    match dependency {
        Dependency::Class(name) => Some(Feature::Class(name.into())),
        Dependency::Id(name) => Some(Feature::Id(name.into())),
        Dependency::Tag(name, _) => Some(Feature::Tag(name.into())),
        Dependency::Attr(attr) => Some(Feature::Attr(
            attr.name.as_str().to_ascii_lowercase().into(),
        )),
        Dependency::Lang => Some(Feature::Attr("lang".into())),
        Dependency::Part => Some(Feature::Attr("part".into())),
        _ => None,
    }
}

fn each_state(states: ElementState, mut visit: impl FnMut(ElementState)) {
    let mut bits = states.0;
    while bits != 0 {
        let low = bits & bits.wrapping_neg();
        visit(ElementState(low));
        bits &= bits - 1;
    }
}

fn walk_has<D: DomView>(
    dom: &D,
    node: NodeId,
    rule: &HasRule,
    mark: &mut impl FnMut(NodeId, DirtyMark),
) {
    let mut visit = |anchor: NodeId| {
        if !rule.anchor.matches_element(dom, anchor) {
            return;
        }
        let subjects = [rule.subject.clone()];
        mark_reach(dom, anchor, rule.scope, Some(&subjects), mark);
    };
    let mut current = Some(node);
    while let Some(at) = current {
        visit(at);
        let mut sibling = prev_element(dom, at);
        while let Some(previous) = sibling {
            visit(previous);
            sibling = prev_element(dom, previous);
        }
        current = dom.parent_in_tree(at);
    }
}

fn mark_reach<D: DomView>(
    dom: &D,
    start: NodeId,
    scope: InvalidationScope,
    subjects: Option<&[Feature]>,
    mark: &mut impl FnMut(NodeId, DirtyMark),
) {
    if scope.self_dirty {
        mark(start, DirtyMark::SelfOnly);
    }
    if !scope.descendants && !scope.siblings && scope.next_siblings == 0 {
        return;
    }
    let mut roots = Vec::new();
    if scope.descendants {
        let mut child = dom.first_child(start);
        while let Some(node) = child {
            if dom.is_element(node) {
                roots.push(node);
            } else {
                push_element_children(dom, node, &mut roots);
            }
            child = dom.next_sibling(node);
        }
    }
    if scope.siblings || scope.next_siblings > 0 {
        let limit = if scope.siblings {
            u16::MAX
        } else {
            scope.next_siblings
        };
        let mut sibling = next_element(dom, start);
        for _ in 0..limit {
            let Some(current) = sibling else {
                break;
            };
            roots.push(current);
            sibling = next_element(dom, current);
        }
    }
    let any = subjects.is_none_or(|list| {
        list.is_empty() || list.iter().any(|feature| matches!(feature, Feature::Any))
    });
    if any {
        for root in roots {
            mark(root, DirtyMark::Subtree);
        }
        return;
    }
    let subjects = subjects.unwrap_or(&[]);
    walk_subtree(dom, &roots, &mut |node| {
        if dom.is_element(node)
            && subjects
                .iter()
                .any(|feature| feature.matches_element(dom, node))
        {
            mark(node, DirtyMark::SelfOnly);
        }
    });
}

/// Element children of a non-element node, such as a shadow root under its host.
fn push_element_children<D: DomView>(dom: &D, node: NodeId, roots: &mut Vec<NodeId>) {
    let mut child = dom.first_child(node);
    while let Some(element) = child {
        if dom.is_element(element) {
            roots.push(element);
        }
        child = dom.next_sibling(element);
    }
}

fn feature_in_subtree<D: DomView>(dom: &D, root: NodeId, features: &[Feature]) -> bool {
    let mut found = false;
    walk_subtree(dom, &[root], &mut |element| {
        if !found
            && features
                .iter()
                .any(|feature| feature.matches_element(dom, element))
        {
            found = true;
        }
    });
    found
}

fn walk_subtree<D: DomView>(dom: &D, roots: &[NodeId], visit: &mut impl FnMut(NodeId)) {
    let mut stack: Vec<NodeId> = roots.iter().rev().copied().collect();
    while let Some(node) = stack.pop() {
        visit(node);
        let mut child = dom.last_child(node);
        while let Some(current) = child {
            stack.push(current);
            child = dom.prev_sibling(current);
        }
    }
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
