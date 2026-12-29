// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Style fact lookups and caching for the stacking walk.
use wave_dom::NodeId;
use wave_layout::view::Piece;

use super::super::child_index;
use super::super::fragments::FragmentState;
use super::super::style_cache::StyleKey;
use super::super::stylo::{compute_style_facts, FACT_FETCHED, FACT_FLEX_OR_GRID};
use super::PlanBuilder;

impl<'a> PlanBuilder<'a> {
    fn cached_facts(
        &mut self,
        id: Piece,
        key: StyleKey,
        state: &mut FragmentState,
        compute: impl FnOnce() -> u16,
    ) -> u16 {
        if let Some(cache) = self.cache.as_deref_mut() {
            return child_index::cached(cache, id, key, compute);
        }
        if let Some(facts) = state.local_style_facts(key) {
            return facts;
        }
        let facts = compute();
        state.set_local_style_facts(key, facts);
        facts
    }

    pub(super) fn style_facts(&mut self, id: Piece, state: &mut FragmentState) -> u16 {
        if let Some(facts) = state.style_facts(id) {
            return facts;
        }
        let facts = self.lookup_style_facts(id, state);
        state.set_style_facts(id, facts);
        facts
    }

    /// Compute style facts without recording a per-fragment slot for a culled fragment.
    pub(super) fn peek_style_facts(&mut self, id: Piece, state: &mut FragmentState) -> u16 {
        if let Some(facts) = state.style_facts(id) {
            return facts;
        }
        self.lookup_style_facts(id, state)
    }

    fn lookup_style_facts(&mut self, id: Piece, state: &mut FragmentState) -> u16 {
        let positioned = self.view.is_positioned(id);
        let clips_overflow = self.view.clips_overflow(id);
        let facts = match (self.view.node(id), self.styles) {
            (Some(node), Some(styles)) => styles.doc.with_computed_style(node, |cv| {
                let key = StyleKey::element(cv, positioned, clips_overflow);
                self.cached_facts(id, key, state, || {
                    compute_style_facts(cv, positioned, clips_overflow)
                })
            }),
            (None, Some(styles)) => match styles.pseudo(self.view, id) {
                Some(pseudo) => {
                    state.set_pseudo_origin(id, Some(pseudo.origin));
                    self.view.box_id(id).map(|box_id| {
                        let key =
                            StyleKey::pseudo(box_id, pseudo.origin, positioned, clips_overflow);
                        self.cached_facts(id, key, state, || {
                            compute_style_facts(&pseudo.style, positioned, clips_overflow)
                        })
                    })
                }
                None => {
                    state.set_pseudo_origin(id, None);
                    None
                }
            },
            (None, None) => {
                state.set_pseudo_origin(id, None);
                None
            }
            (Some(_), None) => None,
        };
        facts.map_or(FACT_FETCHED, |facts| facts | FACT_FETCHED)
    }

    pub(super) fn pseudo_origin_for(
        &mut self,
        id: Piece,
        state: &mut FragmentState,
    ) -> Option<NodeId> {
        if let Some(cached) = state.pseudo_origin(id) {
            return cached;
        }
        self.style_facts(id, state);
        state.pseudo_origin(id).flatten()
    }

    pub(super) fn is_flex_or_grid(&mut self, id: Piece, state: &mut FragmentState) -> bool {
        self.style_facts(id, state) & FACT_FLEX_OR_GRID != 0
    }
}
