// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![forbid(unsafe_code)]

use rustc_hash::FxHashMap;

use crate::dom::ElementState;

use super::{Combinator, CompiledSelector, PseudoClass, SelectorOp};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct InvalidationScope {
    pub self_dirty: bool,
    pub descendants: bool,
    pub siblings: bool,
    pub document: bool,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct InvalidationSet {
    pub scope: InvalidationScope,
    pub classes: Vec<String>,
    pub ids: Vec<String>,
    pub tags: Vec<String>,
    pub attrs: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct RuleFeatureSet {
    pub classes: FxHashMap<String, InvalidationSet>,
    pub ids: FxHashMap<String, InvalidationSet>,
    pub attrs: FxHashMap<String, InvalidationSet>,
    pub state_mask: ElementState,
    pub has_structural: bool,
    pub has_has: bool,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Relation {
    SelfNode,
    Descendant,
    Sibling,
}

impl Relation {
    fn from_combinator(comb: Combinator) -> Self {
        match comb {
            Combinator::Descendant | Combinator::Child => Self::Descendant,
            Combinator::NextSibling | Combinator::SubsequentSibling => Self::Sibling,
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
            Self::Sibling => InvalidationScope {
                siblings: true,
                ..InvalidationScope::default()
            },
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum KeyKind {
    Class,
    Id,
    Attr,
}

#[derive(Default)]
struct FeatureNames<'a> {
    classes: Vec<&'a str>,
    ids: Vec<&'a str>,
    tags: Vec<&'a str>,
    attrs: Vec<&'a str>,
}

impl FeatureNames<'_> {
    fn clear(&mut self) {
        self.classes.clear();
        self.ids.clear();
        self.tags.clear();
        self.attrs.clear();
    }
}

impl RuleFeatureSet {
    pub fn collect_selector(&mut self, sel: &CompiledSelector) {
        let mut names = FeatureNames::default();
        self.collect_one(sel, &mut names);
    }

    /// Collect many selectors while reusing one name scratch across all of them.
    pub fn collect_selectors<'a, I>(&mut self, selectors: I)
    where
        I: IntoIterator<Item = &'a CompiledSelector>,
    {
        let mut names = FeatureNames::default();
        for sel in selectors {
            names.clear();
            self.collect_one(sel, &mut names);
        }
    }

    fn collect_one<'a>(&mut self, sel: &'a CompiledSelector, names: &mut FeatureNames<'a>) {
        collect_selector_names(&sel.ops, names);
        self.state_mask = self.state_mask.union(sel.flags.states);
        self.has_structural |= sel.flags.uses_structural;
        self.has_has |= sel.flags.uses_has;
        self.collect_ops(&sel.ops, Relation::SelfNode, names);
    }

    pub fn invalidation_for_class(&self, class: &str) -> Option<&InvalidationSet> {
        self.classes.get(class)
    }

    pub fn invalidation_for_id(&self, id: &str) -> Option<&InvalidationSet> {
        self.ids.get(id)
    }

    pub fn invalidation_for_attr(&self, attr: &str) -> Option<&InvalidationSet> {
        self.attrs.get(attr)
    }

    pub fn depends_on_state(&self, state: ElementState) -> bool {
        (self.state_mask.0 & state.0) != 0
    }

    pub fn scope_for_class(&self, name: &str) -> InvalidationScope {
        self.invalidation_for_class(name)
            .map_or_else(InvalidationScope::default, |set| set.scope)
    }

    pub fn scope_for_id(&self, name: &str) -> InvalidationScope {
        self.invalidation_for_id(name)
            .map_or_else(InvalidationScope::default, |set| set.scope)
    }

    pub fn scope_for_attr(&self, name: &str) -> InvalidationScope {
        let key = name.to_ascii_lowercase();
        self.invalidation_for_attr(&key)
            .map_or_else(InvalidationScope::default, |set| set.scope)
    }

    fn collect_ops(&mut self, ops: &[SelectorOp], outer: Relation, names: &FeatureNames<'_>) {
        let mut relation = outer;
        for op in ops {
            match op {
                SelectorOp::Combinator(comb) => relation = Relation::from_combinator(*comb),
                SelectorOp::Class(name) => self.record_class(name, relation, names),
                SelectorOp::Id(name) => self.record_id(name, relation, names),
                SelectorOp::Attr(attr) => self.record_attr(&attr.name, relation, names),
                SelectorOp::Is(list) | SelectorOp::Not(list) | SelectorOp::Has(list) => {
                    self.collect_list(list, relation, names);
                }
                SelectorOp::Pseudo(PseudoClass::Nth { of: Some(list), .. }) => {
                    self.collect_list(list, relation, names);
                }
                SelectorOp::Pseudo(PseudoClass::Host(Some(list)))
                | SelectorOp::Pseudo(PseudoClass::HostContext(list)) => {
                    self.collect_list(list, relation, names);
                }
                _ => {}
            }
        }
    }

    fn collect_list(
        &mut self,
        list: &[CompiledSelector],
        outer: Relation,
        names: &FeatureNames<'_>,
    ) {
        for selector in list {
            self.collect_ops(&selector.ops, outer, names);
        }
    }

    fn record_class(&mut self, name: &str, relation: Relation, names: &FeatureNames<'_>) {
        let map = &mut self.classes;
        record_key(map, name, KeyKind::Class, relation.scope(), names);
    }

    fn record_id(&mut self, name: &str, relation: Relation, names: &FeatureNames<'_>) {
        let map = &mut self.ids;
        record_key(map, name, KeyKind::Id, relation.scope(), names);
    }

    fn record_attr(&mut self, name: &str, relation: Relation, names: &FeatureNames<'_>) {
        let map = &mut self.attrs;
        record_key(map, name, KeyKind::Attr, relation.scope(), names);
    }
}

fn merge_scope(left: InvalidationScope, right: InvalidationScope) -> InvalidationScope {
    InvalidationScope {
        self_dirty: left.self_dirty || right.self_dirty,
        descendants: left.descendants || right.descendants,
        siblings: left.siblings || right.siblings,
        document: left.document || right.document,
    }
}

fn record_key(
    map: &mut FxHashMap<String, InvalidationSet>,
    key: &str,
    kind: KeyKind,
    scope: InvalidationScope,
    names: &FeatureNames<'_>,
) {
    let set = match map.get_mut(key) {
        Some(set) => set,
        None => map.entry(key.to_owned()).or_default(),
    };
    set.scope = merge_scope(set.scope, scope);
    let skip_class = (kind == KeyKind::Class).then_some(key);
    extend_unique(&mut set.classes, &names.classes, skip_class);
    let skip_id = (kind == KeyKind::Id).then_some(key);
    extend_unique(&mut set.ids, &names.ids, skip_id);
    let skip_attr = (kind == KeyKind::Attr).then_some(key);
    extend_unique(&mut set.attrs, &names.attrs, skip_attr);
    extend_unique(&mut set.tags, &names.tags, None);
}

fn extend_unique(target: &mut Vec<String>, source: &[&str], skip: Option<&str>) {
    for &name in source {
        if skip == Some(name) || target.iter().any(|existing| existing.as_str() == name) {
            continue;
        }
        target.push(name.to_owned());
    }
}

fn push_unique<'a>(out: &mut Vec<&'a str>, name: &'a str) {
    if !out.contains(&name) {
        out.push(name);
    }
}

fn collect_selector_names<'a>(ops: &'a [SelectorOp], names: &mut FeatureNames<'a>) {
    for op in ops {
        match op {
            SelectorOp::Class(name) => push_unique(&mut names.classes, name),
            SelectorOp::Id(name) => push_unique(&mut names.ids, name),
            SelectorOp::Attr(attr) => push_unique(&mut names.attrs, &attr.name),
            SelectorOp::Tag { name, .. } if !name.is_empty() => {
                push_unique(&mut names.tags, name);
            }
            SelectorOp::Is(list) | SelectorOp::Not(list) | SelectorOp::Has(list) => {
                collect_list_names(list, names);
            }
            SelectorOp::Pseudo(PseudoClass::Nth { of: Some(list), .. }) => {
                collect_list_names(list, names);
            }
            SelectorOp::Pseudo(PseudoClass::Host(Some(list)))
            | SelectorOp::Pseudo(PseudoClass::HostContext(list)) => {
                collect_list_names(list, names);
            }
            _ => {}
        }
    }
}

fn collect_list_names<'a>(list: &'a [CompiledSelector], names: &mut FeatureNames<'a>) {
    for selector in list {
        collect_selector_names(&selector.ops, names);
    }
}
