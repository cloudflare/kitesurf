// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Style facts cache keyed by what they depend on, shared across print pages.
use style::properties::ComputedValues;
use wave_dom::NodeId;
use wave_layout::view::{LayoutView, Piece};
use wave_layout::BoxId;
use super::child_index::ChildIndex;

/// What style facts depend on: the computed style, the fragment flags, and for a pseudo
/// its box and origin. A reused fragment id with another key recomputes its facts.
#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
pub(super) struct StyleKey {
    style: usize,
    box_id: u32,
    origin: u32,
    positioned: bool,
    clips_overflow: bool,
}

impl StyleKey {
    pub(super) fn element(cv: &ComputedValues, positioned: bool, clips_overflow: bool) -> Self {
        Self {
            style: cv as *const ComputedValues as usize,
            box_id: 0,
            origin: 0,
            positioned,
            clips_overflow,
        }
    }

    pub(super) fn pseudo(
        box_id: BoxId,
        origin: NodeId,
        positioned: bool,
        clips_overflow: bool,
    ) -> Self {
        Self {
            style: 0,
            box_id: box_id.index() + 1,
            origin: origin.raw(),
            positioned,
            clips_overflow,
        }
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct StyleCacheEntry {
    pub(super) key: StyleKey,
    pub(super) facts: u16,
}

/// Style facts kept across the page plans of one print layout, keyed by what they depend on,
/// and the per-parent child bounds built once for the same layout.
#[derive(Default)]
pub struct PlanStyleCache {
    /// Direct-mapped slots by piece index, up to the highest one used. A colliding piece
    /// computes its facts again.
    pub(super) entries: Vec<Option<(Piece, StyleCacheEntry)>>,
    pub(super) index: Option<ChildIndex>,
    /// How often the whole page was indexed, so that tests can prove an index was kept.
    pub index_builds: u32,
}

impl PlanStyleCache {
    /// Clear the style facts of the fragments owned by `nodes`, so the next paint computes
    /// them again while every other fragment keeps its facts.
    pub fn forget_nodes(&mut self, view: LayoutView<'_>, nodes: &[NodeId]) {
        let Some(index) = self.index.as_mut() else {
            return;
        };
        for &node in nodes {
            for piece in view.own_pieces(node).chain(view.inline_pieces(node)) {
                if let Some(facts) = index.facts.get_mut(piece.index() as usize) {
                    *facts = 0;
                }
            }
        }
    }
}
