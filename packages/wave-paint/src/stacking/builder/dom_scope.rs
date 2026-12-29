// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! DOM scopes around fragments whose effects reach inline content.
use std::collections::hash_map::Entry;

use wave_dom::NodeId;
use wave_layout::view::Piece;

use super::super::scratch::PlanScratch;
use super::super::stylo::inline_ancestor_has_effects;
use super::{DomScope, PlanBuilder};

impl<'a> PlanBuilder<'a> {
    pub(super) fn nearest_dom_scope_ancestor(
        &self,
        node: NodeId,
        scratch: &mut PlanScratch,
    ) -> Option<DomScope> {
        if let Some(cached) = scratch.dom_scope_cache.get(&node) {
            return *cached;
        }
        let doc = self.styles?.doc;
        let mut path = std::mem::take(&mut scratch.dom_path_scratch);
        path.clear();
        let mut current = node;
        let result = loop {
            if let Some(cached) = scratch.dom_scope_cache.get(&current) {
                break *cached;
            }
            path.push(current);
            let Some(parent) = doc.links(current).and_then(|links| links.parent) else {
                break None;
            };
            if let Some(own) = scratch.dom_own_cache.get(&parent).copied() {
                if let Some(scope) = own {
                    break Some(scope);
                }
                if let Some(cached) = scratch.dom_scope_cache.get(&parent) {
                    break *cached;
                }
            }
            if let Some(scope) = self.dom_scope_for_node(parent, scratch) {
                break Some(scope);
            }
            current = parent;
        };
        for visited in path.drain(..) {
            scratch.dom_scope_cache.insert(visited, result);
        }
        scratch.dom_path_scratch = path;
        result
    }

    pub(super) fn dom_scope_for_node(
        &self,
        node: NodeId,
        scratch: &mut PlanScratch,
    ) -> Option<DomScope> {
        match scratch.dom_own_cache.entry(node) {
            Entry::Occupied(entry) => *entry.get(),
            Entry::Vacant(entry) => {
                let scope = self.compute_dom_scope_for_node(node);
                entry.insert(scope);
                scope
            }
        }
    }

    fn compute_dom_scope_for_node(&self, node: NodeId) -> Option<DomScope> {
        if let Some(fragment) = self.stacking_fragment_for_node(node) {
            return Some(DomScope {
                fragment,
                node: None,
            });
        }
        let doc = self.styles?.doc;
        if !inline_ancestor_has_effects(doc, node) {
            return None;
        }
        let anchor = self
            .view
            .inline_pieces(node)
            .next()
            .or_else(|| self.view.own_pieces(node).next())
            .or_else(|| self.view.root_piece())?;
        Some(DomScope {
            fragment: anchor,
            node: Some(node),
        })
    }

    fn stacking_fragment_for_node(&self, node: NodeId) -> Option<Piece> {
        self.view
            .own_pieces(node)
            .find(|&piece| self.view.is_stacking_context(piece))
    }
}
