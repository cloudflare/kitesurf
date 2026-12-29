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
use crate::selectors::{InvalidationScope, PseudoElement};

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
    let mut kept: Vec<(NodeId, InvalidationScope)> = Vec::new();
    for (node, scope) in roots {
        let mut ancestor = dom.parent(node);
        let mut covered = false;
        while let Some(parent) = ancestor {
            if let Some((_, parent_scope)) = kept.iter().find(|(kept_node, _)| *kept_node == parent)
            {
                if parent_scope.descendants || parent_scope.parent_children {
                    covered = true;
                    break;
                }
            }
            ancestor = dom.parent(parent);
        }
        if !covered {
            kept.push((node, scope));
        }
    }
    kept
}

fn diff_styles<D: DomView>(
    dom: &D,
    old_nodes: &[StyleId],
    old_pseudos: &FxHashMap<(u32, PseudoElement), StyleId>,
    styles: &DocumentStyles,
    out: &mut Vec<Restyled>,
) {
    for index in 0..dom.node_count() {
        let old = old_nodes.get(index).copied().unwrap_or(StyleId::INITIAL);
        let new = styles.style_for(index);
        if old != new {
            out.push(Restyled {
                node: NodeId(index as u32),
                pseudo: None,
                old,
                new,
            });
        }
    }
    let mut keys: Vec<(u32, PseudoElement)> = old_pseudos
        .keys()
        .chain(styles.pseudo_styles.keys())
        .copied()
        .collect();
    keys.sort_unstable_by_key(|&(node, pseudo)| (node, pseudo as u8));
    keys.dedup();
    for (node, pseudo) in keys {
        let old = old_pseudos
            .get(&(node, pseudo))
            .copied()
            .unwrap_or(StyleId::INITIAL);
        let new = styles
            .pseudo_styles
            .get(&(node, pseudo))
            .copied()
            .unwrap_or(StyleId::INITIAL);
        if old != new {
            out.push(Restyled {
                node: NodeId(node),
                pseudo: Some(pseudo),
                old,
                new,
            });
        }
    }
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
        let old_nodes = self.node_styles.clone();
        let old_pseudos = self.pseudo_styles.clone();
        let document = self.poisoned || scopes.values().any(|scope| scope.document);
        let roots = if document {
            Vec::new()
        } else {
            let mut roots: Vec<_> = scopes.into_iter().collect();
            roots.sort_unstable_by_key(|&(node, _)| node.as_usize());
            prune_covered(dom, roots)
        };
        self.poisoned = true;
        let cache = {
            let slot = &mut self.restyle_cache.0;
            let boxed = slot.get_or_insert_with(|| Box::new(RestyleCache::default()));
            let index_id = boxed.index_id;
            let mut cache = std::mem::take(&mut **boxed);
            cache.index_id = index_id;
            cache
        };
        let mut resolver = if document {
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
        let slot = &mut self.restyle_cache.0;
        let boxed = slot.get_or_insert_with(|| Box::new(RestyleCache::default()));
        **boxed = resolver.into_restyle_cache();
        self.poisoned = false;
        sweep_pseudo_styles_if_needed(dom, self);
        diff_styles(dom, &old_nodes, &old_pseudos, self, restyled);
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
