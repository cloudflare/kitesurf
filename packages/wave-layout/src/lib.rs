// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![forbid(unsafe_code)]

//! Clean-room wasm32/Workers-native CSS layout engine for Kitesurf.

pub mod box_builder;
pub mod box_tree;
pub mod context;
pub mod fc;
pub mod fragment;
pub mod geometry;
pub mod query;
pub mod style_extract;

use std::mem::size_of;
use std::num::NonZeroU32;

use wave_dom::Document;
use wave_text::TextContext;

use crate::box_builder::build_box_tree;
use crate::box_tree::BoxTree;
use crate::context::{ConstraintSpace, ExclusionSpace};
use crate::fc::LayoutCtx;
use crate::fragment::{FragmentTree, LayoutCache};
use crate::geometry::{Direction, PhysicalRect, WritingMode};
use crate::query::ScrollState;

const _: () = assert!(size_of::<BoxId>() == 4);
const _: () = assert!(size_of::<Option<BoxId>>() == 4);
const _: () = assert!(size_of::<FragmentId>() == 4);
const _: () = assert!(size_of::<Option<FragmentId>>() == 4);
const _: () = assert!(size_of::<LayoutCacheEntry>() <= 56);

/// Identifier of a layout box.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct BoxId(NonZeroU32);

impl BoxId {
    /// Build an id from a zero-based arena index.
    pub fn from_index(index: u32) -> Option<Self> {
        index.checked_add(1).and_then(NonZeroU32::new).map(Self)
    }

    /// Return the zero-based arena index.
    pub fn index(self) -> u32 {
        self.0.get() - 1
    }

    /// Return the raw non-zero identifier value.
    pub fn raw(self) -> u32 {
        self.0.get()
    }
}

/// Identifier of a layout fragment.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct FragmentId(NonZeroU32);

impl FragmentId {
    /// Build an id from a zero-based arena index.
    pub fn from_index(index: u32) -> Option<Self> {
        index.checked_add(1).and_then(NonZeroU32::new).map(Self)
    }

    /// Return the zero-based arena index.
    pub fn index(self) -> u32 {
        self.0.get() - 1
    }

    /// Return the raw non-zero identifier value.
    pub fn raw(self) -> u32 {
        self.0.get()
    }
}

/// Cached layout result for a box under one constraint hash.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LayoutCacheEntry {
    pub constraint_hash: u64,
    pub width: f32,
    pub height: f32,
    pub content_width: f32,
    pub content_height: f32,
    pub first_baseline: f32,
    pub last_baseline: f32,
    pub min_content: f32,
    pub max_content: f32,
    pub flags: u32,
    pub rare_idx: Option<NonZeroU32>,
}

/// Top-level layout engine owning the box tree, fragment tree, cache, and scroll state.
#[derive(Debug, Default)]
pub struct LayoutEngine {
    boxes: BoxTree,
    fragments: FragmentTree,
    cache: LayoutCache,
    scroll: ScrollState,
}

impl LayoutEngine {
    /// Create an empty layout engine.
    pub fn new() -> Self {
        Self::default()
    }

    /// Rebuild boxes if needed and lay out `doc` into the owned [`FragmentTree`].
    pub fn layout_document(&mut self, doc: &Document, text: &mut TextContext) -> &FragmentTree {
        self.boxes = build_box_tree(doc);
        self.fragments.clear();
        let Some(root_box) = self.boxes.root() else {
            return &self.fragments;
        };
        let viewport = doc.viewport();
        let root_style = self.boxes.style(root_box);
        let mode = root_style.map_or(WritingMode::HorizontalTb, |s| s.writing_mode);
        let dir = root_style.map_or(Direction::Ltr, |s| s.direction);
        let quirks = doc.quirks_mode() == style::context::QuirksMode::Quirks;
        let mut space =
            ConstraintSpace::for_viewport(viewport.width, viewport.height, mode, dir, quirks);
        let vh = viewport.height.max(1.0);
        space.keep_inline_band = (-2.0 * vh, 3.0 * vh);
        let mut exclusions = ExclusionSpace::new();
        let root_frag = {
            let mut ctx = LayoutCtx::new(
                Some(doc),
                &self.boxes,
                text,
                &mut self.fragments,
                &mut self.cache,
            );
            ctx.layout_child(root_box, &space, &mut exclusions)
        };
        self.fragments.set_root(root_frag);
        &self.fragments
    }

    /// Current box tree produced by the latest layout pass.
    pub fn boxes(&self) -> &BoxTree {
        &self.boxes
    }

    /// Current fragment tree produced by the latest layout pass.
    pub fn fragments(&self) -> &FragmentTree {
        &self.fragments
    }

    /// Current scroll state used for geometry queries and hit-testing.
    pub fn scroll(&self) -> &ScrollState {
        &self.scroll
    }

    /// Mutable scroll state.
    pub fn scroll_mut(&mut self) -> &mut ScrollState {
        &mut self.scroll
    }

    /// Viewport-space bounding client rect for a DOM node.
    pub fn bounding_client_rect(&self, node: wave_dom::NodeId) -> Option<PhysicalRect> {
        query::bounding_client_rect(&self.fragments, node, &self.scroll)
    }

    /// Release transient layout scratch storage.
    pub fn release_scratch(&mut self) {
        self.cache.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::{BoxId, FragmentId, LayoutCacheEntry, LayoutEngine};
    use wave_dom::Document;
    use wave_text::TextContext;
    use std::mem::size_of;

    #[test]
    fn size_budgets_hold() {
        assert_eq!(size_of::<BoxId>(), 4);
        assert_eq!(size_of::<Option<BoxId>>(), 4);
        assert_eq!(size_of::<FragmentId>(), 4);
        assert_eq!(size_of::<Option<FragmentId>>(), 4);
        assert!(size_of::<LayoutCacheEntry>() <= 56);
    }

    #[test]
    fn layout_ids_round_trip_indices() {
        let box_id = BoxId::from_index(0).expect("zero index maps to a box id");
        assert_eq!(box_id.index(), 0);
        assert_eq!(box_id.raw(), 1);
        let fragment_id = FragmentId::from_index(9).expect("index maps to a fragment id");
        assert_eq!(fragment_id.index(), 9);
        assert_eq!(fragment_id.raw(), 10);
        assert!(BoxId::from_index(u32::MAX).is_none());
        assert!(FragmentId::from_index(u32::MAX).is_none());
    }

    #[test]
    fn layout_cache_entry_defaults_are_zeroed() {
        let entry = LayoutCacheEntry::default();
        assert_eq!(entry.constraint_hash, 0);
        assert_eq!(entry.rare_idx, None);
        assert_eq!(entry.flags, 0);
    }

    #[test]
    fn end_to_end_html_resolves_and_lays_out_blocks() {
        let mut doc = Document::from_html(
            "<!doctype html><html><head><style>\
             body { margin: 0; } \
             #card { width: 200px; height: 80px; padding: 10px; box-sizing: border-box; }\
             </style></head><body><div id='card'>Hello Kitesurf</div></body></html>",
        );
        doc.resolve_styles();
        let card = doc
            .query_selector(doc.root(), "#card")
            .expect("selector valid")
            .expect("card exists");
        let mut text = TextContext::new();
        let mut engine = LayoutEngine::new();
        let _frags = engine.layout_document(&doc, &mut text);
        let rect = engine.bounding_client_rect(card).expect("card has rect");
        assert!((rect.width - 200.0).abs() < 1e-2, "width={}", rect.width);
        assert!((rect.height - 80.0).abs() < 1e-2, "height={}", rect.height);
    }
}
