// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![forbid(unsafe_code)]

use crate::hash::TextMap;
use rustc_hash::FxHashSet;

use super::dependencies::{visit_op_dependencies, Dependency};
use super::{Combinator, CompiledSelector, SelectorOp};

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
    classes: TextMap<String, InvalidationScope>,
    ids: TextMap<String, InvalidationScope>,
    attrs: TextMap<String, InvalidationScope>,
    /// Set once the entry cap was hit; queries then invalidate conservatively.
    pub overflowed: bool,
    entry_count: usize,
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
            self.collect_ops(&sel.ops, Relation::SelfNode, &mut seen);
        }
    }

    pub fn invalidation_for_class(&self, class: &str) -> Option<InvalidationScope> {
        self.classes.get(class).copied()
    }

    pub fn invalidation_for_id(&self, id: &str) -> Option<InvalidationScope> {
        self.ids.get(id).copied()
    }

    pub fn invalidation_for_attr(&self, attr: &str) -> Option<InvalidationScope> {
        self.attrs.get(attr).copied()
    }

    pub fn scope_for_class(&self, name: &str) -> InvalidationScope {
        if self.overflowed {
            return full_scope();
        }
        self.invalidation_for_class(name).unwrap_or_default()
    }

    pub fn scope_for_id(&self, name: &str) -> InvalidationScope {
        if self.overflowed {
            return full_scope();
        }
        self.invalidation_for_id(name).unwrap_or_default()
    }

    pub fn scope_for_attr(&self, name: &str) -> InvalidationScope {
        if self.overflowed {
            return full_scope();
        }
        if !name.bytes().any(|byte| byte.is_ascii_uppercase()) {
            return self.invalidation_for_attr(name).unwrap_or_default();
        }
        self.invalidation_for_attr(&name.to_ascii_lowercase())
            .unwrap_or_default()
    }

    fn collect_ops(
        &mut self,
        ops: &[SelectorOp],
        outer: Relation,
        seen: &mut FxHashSet<(usize, Relation)>,
    ) {
        let mut relation = outer;
        for op in ops {
            if self.overflowed {
                return;
            }
            visit_op_dependencies(op, &mut |dependency| match dependency {
                Dependency::Class(name) => self.record(KeyKind::Class, name, relation),
                Dependency::Id(name) => self.record(KeyKind::Id, name, relation),
                Dependency::Attr(attr) => self.record(KeyKind::Attr, &attr.name, relation),
                Dependency::Lang => self.record(KeyKind::Attr, "lang", relation),
                Dependency::Dir => ["dir", "value", "type"]
                    .into_iter()
                    .for_each(|name| self.record(KeyKind::Attr, name, relation)),
                Dependency::Part => self.record(KeyKind::Attr, "part", relation),
                Dependency::Combinator(comb) => {
                    relation = Relation::from_combinator(comb, relation);
                }
                Dependency::Nested(list) => {
                    if matches!(op, SelectorOp::Is(_))
                        && !seen.insert((list.as_ptr() as usize, relation))
                    {
                        return;
                    }
                    self.collect_list(list, relation, &mut *seen);
                }
                Dependency::Tag(..)
                | Dependency::State(_)
                | Dependency::SiblingPosition
                | Dependency::Empty
                | Dependency::Root
                | Dependency::Descendants
                | Dependency::Scope
                | Dependency::ShadowHost => {}
            });
        }
    }

    fn collect_list(
        &mut self,
        list: &[CompiledSelector],
        outer: Relation,
        seen: &mut FxHashSet<(usize, Relation)>,
    ) {
        for selector in list {
            self.collect_ops(&selector.ops, outer, seen);
        }
    }

    fn record(&mut self, kind: KeyKind, name: &str, relation: Relation) {
        self.add_scope(kind, name, relation.scope());
    }

    pub fn add_class_scope(&mut self, name: &str, scope: InvalidationScope) {
        self.add_scope(KeyKind::Class, name, scope);
    }

    pub fn add_id_scope(&mut self, name: &str, scope: InvalidationScope) {
        self.add_scope(KeyKind::Id, name, scope);
    }

    pub fn add_attr_scope(&mut self, name: &str, scope: InvalidationScope) {
        self.add_scope(KeyKind::Attr, name, scope);
    }

    fn add_scope(&mut self, kind: KeyKind, name: &str, scope: InvalidationScope) {
        if self.overflowed {
            return;
        }
        let existing = match kind {
            KeyKind::Class => self.classes.get_mut(name),
            KeyKind::Id => self.ids.get_mut(name),
            KeyKind::Attr => self.attrs.get_mut(name),
        };
        if let Some(existing) = existing {
            existing.merge(scope);
            return;
        }
        if self.entry_count >= MAX_INVALIDATION_ENTRIES {
            self.overflowed = true;
            self.drop_maps();
            return;
        }
        self.entry_count += 1;
        let map = match kind {
            KeyKind::Class => &mut self.classes,
            KeyKind::Id => &mut self.ids,
            KeyKind::Attr => &mut self.attrs,
        };
        map.insert(name.to_owned(), scope);
    }

    fn drop_maps(&mut self) {
        self.classes.clear();
        self.ids.clear();
        self.attrs.clear();
        self.entry_count = 0;
    }
}

#[cfg(test)]
mod tests;
