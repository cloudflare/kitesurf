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

/// Cap on invalidation entries across the feature set's maps and nested sets.
const MAX_INVALIDATION_ENTRIES: usize = 65_536;

/// Full invalidation scope used once the entry cap is reached.
const fn full_scope() -> InvalidationScope {
    InvalidationScope {
        self_dirty: true,
        descendants: true,
        siblings: true,
        document: true,
    }
}

#[derive(Clone, Debug, Default)]
pub struct RuleFeatureSet {
    pub classes: FxHashMap<String, InvalidationSet>,
    pub ids: FxHashMap<String, InvalidationSet>,
    pub attrs: FxHashMap<String, InvalidationSet>,
    pub state_mask: ElementState,
    pub has_structural: bool,
    pub has_has: bool,
    /// Set once the entry cap was hit; queries then invalidate conservatively.
    pub overflowed: bool,
    entry_count: usize,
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
        self.state_mask = self.state_mask.union(sel.flags.states);
        self.has_structural |= sel.flags.uses_structural;
        self.has_has |= sel.flags.uses_has;
        if self.overflowed {
            return;
        }
        collect_selector_names(&sel.ops, names);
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
        self.overflowed || (self.state_mask.0 & state.0) != 0
    }

    pub fn scope_for_class(&self, name: &str) -> InvalidationScope {
        if self.overflowed {
            return full_scope();
        }
        self.invalidation_for_class(name)
            .map_or_else(InvalidationScope::default, |set| set.scope)
    }

    pub fn scope_for_id(&self, name: &str) -> InvalidationScope {
        if self.overflowed {
            return full_scope();
        }
        self.invalidation_for_id(name)
            .map_or_else(InvalidationScope::default, |set| set.scope)
    }

    pub fn scope_for_attr(&self, name: &str) -> InvalidationScope {
        if self.overflowed {
            return full_scope();
        }
        let key = name.to_ascii_lowercase();
        self.invalidation_for_attr(&key)
            .map_or_else(InvalidationScope::default, |set| set.scope)
    }

    fn collect_ops(&mut self, ops: &[SelectorOp], outer: Relation, names: &FeatureNames<'_>) {
        let mut relation = outer;
        for op in ops {
            match op {
                SelectorOp::Combinator(comb) => relation = Relation::from_combinator(*comb),
                SelectorOp::Class(name) => {
                    self.record(KeyKind::Class, &name[..], relation, names);
                }
                SelectorOp::Id(name) => self.record(KeyKind::Id, &name[..], relation, names),
                SelectorOp::Attr(attr) => {
                    self.record(KeyKind::Attr, &attr.name[..], relation, names);
                }
                SelectorOp::Is(list) | SelectorOp::Not(list) | SelectorOp::Has(list) => {
                    self.collect_list(list, relation, names);
                }
                SelectorOp::Pseudo(PseudoClass::Nth(nth)) => {
                    if let Some(list) = &nth.of {
                        self.collect_list(list.as_slice(), relation, names);
                    }
                }
                SelectorOp::Pseudo(PseudoClass::Host(Some(list)))
                | SelectorOp::Pseudo(PseudoClass::HostContext(list)) => {
                    self.collect_list(list.as_slice(), relation, names);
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

    fn record(&mut self, kind: KeyKind, name: &str, relation: Relation, names: &FeatureNames<'_>) {
        if self.overflowed {
            return;
        }
        let Self {
            classes,
            ids,
            attrs,
            has_structural,
            has_has,
            overflowed,
            entry_count,
            ..
        } = self;
        let map = match kind {
            KeyKind::Class => classes,
            KeyKind::Id => ids,
            KeyKind::Attr => attrs,
        };
        record_key(
            map,
            name,
            kind,
            relation.scope(),
            names,
            entry_count,
            overflowed,
        );
        if *overflowed {
            *has_structural = true;
            *has_has = true;
        }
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

fn reserve_entry(entry_count: &mut usize, overflowed: &mut bool) -> bool {
    if *entry_count >= MAX_INVALIDATION_ENTRIES {
        *overflowed = true;
        return false;
    }
    *entry_count += 1;
    true
}

fn record_key(
    map: &mut FxHashMap<String, InvalidationSet>,
    key: &str,
    kind: KeyKind,
    scope: InvalidationScope,
    names: &FeatureNames<'_>,
    entry_count: &mut usize,
    overflowed: &mut bool,
) {
    let set = match map.get_mut(key) {
        Some(set) => set,
        None => {
            if !reserve_entry(entry_count, overflowed) {
                return;
            }
            map.entry(key.to_owned()).or_default()
        }
    };
    set.scope = merge_scope(set.scope, scope);
    let skip_class = (kind == KeyKind::Class).then_some(key);
    extend_unique(
        &mut set.classes,
        &names.classes,
        skip_class,
        entry_count,
        overflowed,
    );
    let skip_id = (kind == KeyKind::Id).then_some(key);
    extend_unique(&mut set.ids, &names.ids, skip_id, entry_count, overflowed);
    let skip_attr = (kind == KeyKind::Attr).then_some(key);
    extend_unique(
        &mut set.attrs,
        &names.attrs,
        skip_attr,
        entry_count,
        overflowed,
    );
    extend_unique(&mut set.tags, &names.tags, None, entry_count, overflowed);
}

fn extend_unique(
    target: &mut Vec<String>,
    source: &[&str],
    skip: Option<&str>,
    entry_count: &mut usize,
    overflowed: &mut bool,
) {
    for &name in source {
        if *overflowed {
            return;
        }
        if skip == Some(name) || target.iter().any(|existing| existing.as_str() == name) {
            continue;
        }
        if !reserve_entry(entry_count, overflowed) {
            return;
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
            SelectorOp::Class(name) => push_unique(&mut names.classes, &name[..]),
            SelectorOp::Id(name) => push_unique(&mut names.ids, &name[..]),
            SelectorOp::Attr(attr) => push_unique(&mut names.attrs, &attr.name[..]),
            SelectorOp::Tag { name, .. } if !name.is_empty() => {
                push_unique(&mut names.tags, &name[..]);
            }
            SelectorOp::Is(list) | SelectorOp::Not(list) | SelectorOp::Has(list) => {
                collect_list_names(list, names);
            }
            SelectorOp::Pseudo(PseudoClass::Nth(nth)) => {
                if let Some(list) = &nth.of {
                    collect_list_names(list.as_slice(), names);
                }
            }
            SelectorOp::Pseudo(PseudoClass::Host(Some(list)))
            | SelectorOp::Pseudo(PseudoClass::HostContext(list)) => {
                collect_list_names(list.as_slice(), names);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::limits::StyleLimits;
    use crate::selectors::parse_selector_list;

    fn parse_one(input: &str) -> CompiledSelector {
        let mut list = parse_selector_list(input, &StyleLimits::default()).unwrap();
        assert_eq!(list.selectors.len(), 1);
        list.selectors.remove(0)
    }

    fn stored_entries(features: &RuleFeatureSet) -> usize {
        features
            .classes
            .values()
            .map(|set| 1 + set.classes.len() + set.ids.len() + set.attrs.len() + set.tags.len())
            .sum()
    }

    #[test]
    fn entry_cap_bounds_memory_and_invalidates_conservatively() {
        let count = 400usize;
        let text = (0..count)
            .map(|i| format!(".c{i}"))
            .collect::<Vec<_>>()
            .join(" ");
        let mut features = RuleFeatureSet::default();
        features.collect_selector(&parse_one(&text));
        assert!(features.overflowed);
        assert_eq!(features.entry_count, MAX_INVALIDATION_ENTRIES);
        assert_eq!(stored_entries(&features), MAX_INVALIDATION_ENTRIES);
        assert!(features.classes.len() < count);
        let full = InvalidationScope {
            self_dirty: true,
            descendants: true,
            siblings: true,
            document: true,
        };
        assert_eq!(features.scope_for_class("never-seen"), full);
        assert_eq!(features.scope_for_id("never-seen"), full);
        assert_eq!(features.scope_for_attr("never-seen"), full);
        assert!(features.depends_on_state(ElementState::ACTIVE));
        assert!(features.has_structural);
        assert!(features.has_has);
    }

    #[test]
    fn under_cap_keeps_exact_scopes() {
        let mut features = RuleFeatureSet::default();
        features.collect_selector(&parse_one(".anc .child"));
        assert!(!features.overflowed);
        assert_eq!(stored_entries(&features), 4);
        assert_eq!(
            features.scope_for_class("missing"),
            InvalidationScope::default()
        );
        assert!(features.scope_for_class("anc").descendants);
        assert!(!features.depends_on_state(ElementState::ACTIVE));
    }
}
