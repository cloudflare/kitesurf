// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Style fact lookups and caching for the stacking walk.
use wave_dom::NodeId;
use wave_layout::view::Piece;

use super::super::child_index;
use super::super::fragments::FragmentState;
use super::super::plan::PaintPhase;
use super::super::style_cache::StyleKey;
use super::super::stylo::{
    compute_style_facts, FACT_FETCHED, FACT_FLEX_OR_GRID, FACT_NO_BOX_DECORATION,
};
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
        if let Some(cache) = self.cache.as_deref() {
            if let Some((facts, origin)) = child_index::dense_facts(cache, id) {
                if let Some(origin) = origin {
                    state.set_pseudo_origin(id, Some(origin));
                }
                return facts;
            }
        }
        let positioned = self.view.is_positioned(id);
        let clips_overflow = self.view.clips_overflow(id);
        let mut pseudo_origin = None;
        let facts = match (self.view.node(id), self.styles) {
            (Some(node), Some(styles)) => styles.doc.with_computed_style(node, |cv| {
                let key = StyleKey::element(cv, positioned, clips_overflow);
                self.cached_facts(id, key, state, || {
                    compute_style_facts(cv, positioned, clips_overflow)
                })
            }),
            (None, Some(styles)) => match styles.pseudo(self.view, id) {
                Some(pseudo) => {
                    pseudo_origin = Some(pseudo.origin);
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
        let facts = facts.map_or(FACT_FETCHED, |facts| facts | FACT_FETCHED);
        if let Some(cache) = self.cache.as_deref_mut() {
            child_index::store_facts(cache, id, facts, pseudo_origin);
        }
        facts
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

    /// Whether an ordinary element box has nothing of its own to paint in `phase`.
    pub(super) fn skips_box_entry(
        &mut self,
        id: Piece,
        phase: PaintPhase,
        state: &mut FragmentState,
    ) -> bool {
        if phase == PaintPhase::ForegroundAndLines {
            return false;
        }
        if self.style_facts(id, state) & FACT_NO_BOX_DECORATION == 0 {
            return false;
        }
        let (Some(node), Some(styles)) = (self.view.node(id), self.styles) else {
            return false;
        };
        let Some(el) = styles.doc.element(node) else {
            return false;
        };
        if self.view.is_table_part(id)
            || self
                .view
                .facts(id)
                .is_some_and(|facts| facts.is_stacking_context)
            || el.replaced().is_some()
        {
            return false;
        }
        if !el.ns().is_html() {
            return false;
        }
        let tag: &str = styles.doc.tag_name(el);
        let kept_tag = matches!(tag, "html" | "body" | "fieldset" | "img" | "svg" | "canvas")
            || matches!(tag, "video" | "iframe" | "input" | "textarea")
            || matches!(tag, "select" | "object" | "button");
        !kept_tag
    }
}
