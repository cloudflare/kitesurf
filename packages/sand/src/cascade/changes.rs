// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Batched incremental restyles and change reporting.

#![forbid(unsafe_code)]

use rustc_hash::FxHashMap;

use crate::cascade::apply::ResolveEnv;
use crate::computed::StyleId;
use crate::dom::{DomView, ElementState, NodeId};
use crate::limits::StyleLimits;
use crate::selectors::{AncestorFilter, InvalidationScope, PseudoElement};

use super::{
    auto_direction_root, scan_doc_presence, sibling_index_and_count, sweep_pseudo_styles_if_needed,
    widen_dir_root, DocumentStyles, Resolver, RestyleCache, RuleIndex,
};

/// One arbitrary DOM change between two style passes.
#[derive(Clone, Copy, Debug)]
pub enum DomChange<'a> {
    Class { node: NodeId, name: &'a str },
    Id { node: NodeId, name: &'a str },
    Attr { node: NodeId, name: &'a str },
    State { node: NodeId, states: ElementState },
    Children { parent: NodeId },
    Text { parent: NodeId },
    Subtree { node: NodeId },
}

/// One node or pseudo-element whose resolved style changed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Restyled {
    pub node: NodeId,
    pub pseudo: Option<PseudoElement>,
    pub old: StyleId,
    pub new: StyleId,
}

/// Whether a marked element restyles only itself or its whole subtree.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Reach {
    SelfOnly,
    Subtree,
}

fn change_scope<D: DomView>(
    dom: &D,
    index: &RuleIndex,
    change: DomChange<'_>,
) -> (NodeId, InvalidationScope) {
    let features = index.feature_set();
    match change {
        DomChange::Class { node, name } => {
            let mut scope = features.scope_for_class(name);
            scope.merge(features.scope_for_attr("class"));
            (node, scope)
        }
        DomChange::Id { node, name } => {
            let mut scope = features.scope_for_id(name);
            scope.merge(features.scope_for_attr("id"));
            (node, scope)
        }
        DomChange::Attr { node, name } => (
            node,
            DocumentStyles::attr_change_scope(dom, index, node, name),
        ),
        DomChange::State { node, states } => (node, index.state_scope(states)),
        DomChange::Children { parent } => {
            let mut scope = InvalidationScope {
                self_dirty: true,
                descendants: true,
                ..InvalidationScope::default()
            };
            if index.has_empty_rules {
                scope.siblings = true;
            }
            if index.has_has_rules || index.has_dir_rules {
                scope.document = true;
            }
            (parent, scope)
        }
        DomChange::Text { parent } => {
            let mut scope = InvalidationScope::default();
            if index.has_empty_rules {
                scope.self_dirty = true;
            }
            if index.has_has_rules || index.has_dir_rules {
                scope.document = true;
            }
            (parent, scope)
        }
        DomChange::Subtree { node } => {
            let root = if index.has_has_rules {
                dom.root()
            } else if index.has_dir_rules {
                widen_dir_root(dom, node)
            } else {
                auto_direction_root(dom, node)
            };
            let mut scope = InvalidationScope {
                self_dirty: true,
                descendants: true,
                ..InvalidationScope::default()
            };
            if root == dom.root() {
                scope.document = true;
            }
            (root, scope)
        }
    }
}

fn prune_covered<D: DomView>(
    dom: &D,
    roots: Vec<(NodeId, InvalidationScope)>,
) -> Vec<(NodeId, InvalidationScope)> {
    let scopes: FxHashMap<NodeId, InvalidationScope> = roots.iter().copied().collect();
    let mut covered: FxHashMap<NodeId, bool> = FxHashMap::default();
    let mut kept = Vec::with_capacity(roots.len());
    for (node, scope) in roots {
        let mut path = Vec::new();
        let mut current = dom.parent(node);
        let mut is_covered = false;
        while let Some(ancestor) = current {
            if let Some(&known) = covered.get(&ancestor) {
                is_covered = known;
                break;
            }
            let covers = scopes.get(&ancestor).is_some_and(|parent_scope| {
                parent_scope.descendants || parent_scope.parent_children
            });
            if covers {
                is_covered = true;
                break;
            }
            path.push(ancestor);
            current = dom.parent(ancestor);
        }
        for ancestor in path {
            covered.insert(ancestor, is_covered);
        }
        if !is_covered {
            kept.push((node, scope));
        }
    }
    kept
}

fn take_restyle_cache(styles: &mut DocumentStyles) -> RestyleCache {
    let slot = &mut styles.restyle_cache.0;
    let boxed = slot.get_or_insert_with(|| Box::new(RestyleCache::default()));
    let index_id = boxed.index_id;
    let mut cache = std::mem::take(&mut **boxed);
    cache.index_id = index_id;
    cache
}

fn restore_restyle_cache(styles: &mut DocumentStyles, cache: RestyleCache) {
    let slot = &mut styles.restyle_cache.0;
    let boxed = slot.get_or_insert_with(|| Box::new(RestyleCache::default()));
    **boxed = cache;
}

fn resolver_for<'a, 'e: 'a, D: DomView>(
    dom: &'a D,
    index: &'a RuleIndex,
    limits: &'a StyleLimits,
    env: ResolveEnv<'e>,
    document: bool,
    cache: RestyleCache,
) -> Resolver<'a, D> {
    if document {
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
        Resolver::new_incremental_cached(dom, index, limits, env, dom.is_quirks_mode(), Some(cache))
    }
}

fn node_depth<D: DomView>(
    dom: &D,
    root: NodeId,
    node: NodeId,
    memo: &mut FxHashMap<NodeId, u32>,
) -> Option<u32> {
    let mut path = Vec::new();
    let mut current = Some(node);
    let mut base = None;
    while let Some(at) = current {
        if let Some(&known) = memo.get(&at) {
            base = Some(known);
            break;
        }
        if at == root {
            memo.insert(at, 0);
            base = Some(0);
            break;
        }
        path.push(at);
        current = dom.parent(at);
    }
    let mut depth = base?;
    for at in path.into_iter().rev() {
        depth += 1;
        memo.insert(at, depth);
    }
    Some(depth)
}

fn order_marks<D: DomView>(dom: &D, marks: FxHashMap<NodeId, Reach>) -> Vec<(NodeId, Reach)> {
    let root = dom.root();
    let mut depths = FxHashMap::default();
    let mut ordered: Vec<(u32, NodeId, NodeId, Reach)> = Vec::with_capacity(marks.len());
    for (node, reach) in marks {
        let Some(depth) = node_depth(dom, root, node, &mut depths) else {
            continue;
        };
        let parent = dom.parent(node).unwrap_or(node);
        ordered.push((depth, parent, node, reach));
    }
    ordered.sort_unstable_by_key(|&(depth, parent, node, _)| (depth, parent, node));
    ordered
        .into_iter()
        .map(|(_, _, node, reach)| (node, reach))
        .collect()
}

fn restyle_roots<D: DomView>(
    resolver: &mut Resolver<'_, D>,
    dom: &D,
    index: &RuleIndex,
    roots: &[(NodeId, Reach)],
    styles: &mut DocumentStyles,
) -> usize {
    let sibling_bloom = if index.has_sibling_cond {
        AncestorFilter::saturated()
    } else {
        AncestorFilter::new()
    };
    let mut visited = 0usize;
    let mut cursor = 0;
    while cursor < roots.len() {
        let parent = dom.parent(roots[cursor].0);
        let mut end = cursor + 1;
        while end < roots.len() && dom.parent(roots[end].0) == parent {
            end += 1;
        }
        let pending = roots[cursor..end]
            .iter()
            .any(|&(node, _)| !styles.was_visited(node));
        if pending {
            let scope_base = resolver.cache.scope_undo.len();
            let container_base = resolver.cache.container_stack.len();
            let prepared = resolver.prepare_restyle_root(roots[cursor].0, styles);
            for &(node, reach) in &roots[cursor..end] {
                if styles.was_visited(node) {
                    continue;
                }
                let known = resolver
                    .saw_sibling_value
                    .then(|| sibling_index_and_count(dom, node));
                let prune = reach == Reach::SelfOnly;
                visited += resolver
                    .restyle_prepared(&prepared, node, styles, known, prune, sibling_bloom)
                    .0;
            }
            resolver.pop_scopes_to(scope_base);
            resolver.pop_containers_to(container_base);
        }
        cursor = end;
    }
    visited
}

impl DocumentStyles {
    /// Restyles after a batch of DOM changes and reports each changed style.
    #[allow(clippy::too_many_arguments)]
    pub fn apply_changes<D: DomView>(
        &mut self,
        dom: &D,
        index: &RuleIndex,
        changes: &[DomChange<'_>],
        env: ResolveEnv,
        limits: &StyleLimits,
        restyled: &mut Vec<Restyled>,
    ) {
        restyled.clear();
        let mut scopes: FxHashMap<NodeId, InvalidationScope> = FxHashMap::default();
        for &change in changes {
            let (node, scope) = change_scope(dom, index, change);
            if scope != InvalidationScope::default() {
                scopes.entry(node).or_default().merge(scope);
            }
        }
        if scopes.is_empty() && !self.poisoned {
            return;
        }
        let document = self.poisoned || scopes.values().any(|scope| scope.document);
        let roots = if document {
            Vec::new()
        } else {
            let mut roots: Vec<_> = scopes.into_iter().collect();
            roots.sort_unstable_by_key(|&(node, _)| node.as_usize());
            prune_covered(dom, roots)
        };
        self.begin_report();
        self.poisoned = true;
        let cache = take_restyle_cache(self);
        let mut resolver = resolver_for(dom, index, limits, env, document, cache);
        if document {
            resolver.restyle_from(dom.root(), self);
        } else {
            for (node, scope) in roots {
                if scope.parent_children {
                    resolver.restyle_from(dom.parent(node).unwrap_or(node), self);
                    continue;
                }
                let known = resolver
                    .saw_sibling_value
                    .then(|| sibling_index_and_count(dom, node));
                resolver.restyle_siblings_with(
                    node,
                    self,
                    known,
                    scope.siblings,
                    scope.next_siblings,
                    !scope.descendants,
                );
            }
        }
        restore_restyle_cache(self, resolver.into_restyle_cache());
        self.poisoned = false;
        sweep_pseudo_styles_if_needed(dom, self);
        self.finish_report(restyled);
    }

    /// Restyles marked elements, descending on inherited changes or a subtree mark.
    #[allow(clippy::too_many_arguments)]
    pub fn restyle_marked<D: DomView>(
        &mut self,
        dom: &D,
        index: &RuleIndex,
        marked: &[(NodeId, Reach)],
        env: ResolveEnv,
        limits: &StyleLimits,
        restyled: &mut Vec<Restyled>,
    ) -> usize {
        restyled.clear();
        let full = self.poisoned;
        let mut marks: FxHashMap<NodeId, Reach> = FxHashMap::default();
        if !full {
            for &(node, reach) in marked {
                if dom.is_element(node) {
                    let entry = marks.entry(node).or_insert(reach);
                    if reach == Reach::Subtree {
                        *entry = Reach::Subtree;
                    }
                }
            }
            if marks.is_empty() {
                return 0;
            }
        }
        self.clear_probed_pseudos();
        self.begin_report();
        self.poisoned = true;
        let cache = take_restyle_cache(self);
        let mut resolver = resolver_for(dom, index, limits, env, full, cache);
        let visited = if full {
            resolver.restyle_from(dom.root(), self)
        } else {
            let roots = order_marks(dom, marks);
            restyle_roots(&mut resolver, dom, index, &roots, self)
        };
        restore_restyle_cache(self, resolver.into_restyle_cache());
        self.poisoned = false;
        sweep_pseudo_styles_if_needed(dom, self);
        self.finish_report(restyled);
        visited
    }

    /// Drops the old pool generation after callers have read `Restyled::old` ids.
    pub fn compact_if_needed<D: DomView>(
        &mut self,
        dom: &D,
        index: &RuleIndex,
        env: ResolveEnv,
        limits: &StyleLimits,
    ) -> usize {
        if !self.pool.over_retained_limit() {
            return 0;
        }
        let visited = self.full_restyle_fresh(dom, index, limits, env);
        self.pseudo_sweep_at = self.pseudo_styles.len();
        visited
    }
}

#[cfg(test)]
mod tests;
