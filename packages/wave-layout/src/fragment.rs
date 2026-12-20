// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Immutable LayoutNG-style fragment tree and chunk-pooled layout cache.

use std::num::NonZeroU32;

use wave_dom::arena::ChunkedArena;
use wave_dom::NodeId;
use wave_text::shape::ShapedGlyph;
use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use crate::geometry::{PhysicalEdges, PhysicalRect, PhysicalSize};
use crate::{BoxId, FragmentId, LayoutCacheEntry};
pub const DEFAULT_CACHE_CAP: usize = 16_384;

const _: () = assert!(std::mem::size_of::<LayoutCacheEntry>() <= 56);
const _: () = assert!(std::mem::size_of::<Option<BoxId>>() == 4);
const _: () = assert!(std::mem::size_of::<Option<FragmentId>>() == 4);
const _: () = assert!(std::mem::size_of::<Option<NodeId>>() == 4);
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct StickyConstraint {
    pub top: Option<f32>,
    pub right: Option<f32>,
    pub bottom: Option<f32>,
    pub left: Option<f32>,
    pub containing_block: PhysicalRect,
    pub scroll_container_fragment: Option<FragmentId>,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DetailedGridInfo {
    pub col_positions: Vec<f32>,
    pub col_sizes: Vec<f32>,
    pub col_gutter: f32,
    pub row_positions: Vec<f32>,
    pub row_sizes: Vec<f32>,
    pub row_gutter: f32,
}
#[derive(Clone, Debug, PartialEq)]
pub enum LineItem {
    TextRun {
        node_id: Option<NodeId>,
        font_id: u32,
        font_size_px: f32,
        glyph_start: u32,
        glyph_len: u32,
        source_start: u32,
        source_end: u32,
        x: f32,
        y: f32,
        width: f32,
        is_rtl: bool,
        is_vertical: bool,
    },
    AtomicBox {
        fragment_id: FragmentId,
        x: f32,
        y: f32,
    },
    InlineBoxDecoration {
        node_id: Option<NodeId>,
        rect: PhysicalRect,
        margin_offset_x: f32,
        opacity: f32,
    },
}
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LineBox {
    pub rect: PhysicalRect,
    pub baseline: f32,
    pub ascent: f32,
    pub descent: f32,
    pub item_start: u32,
    pub item_len: u32,
    pub truncated_by_line_clamp: bool,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FragmentPayload {
    #[default]
    None,
    LineRange {
        start: u32,
        len: u32,
    },
    EvictedInline {
        line_count: u32,
    },
    Sticky(u32),
    Grid(u32),
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fragment {
    pub box_id: BoxId,
    pub node_id: Option<NodeId>,
    pub border_rect: PhysicalRect,
    pub padding: PhysicalEdges,
    pub border: PhysicalEdges,
    pub margin: PhysicalEdges,
    pub ink_overflow: PhysicalRect,
    pub scroll_overflow: PhysicalSize,
    pub first_baseline: Option<f32>,
    pub last_baseline: Option<f32>,
    pub first_child: Option<FragmentId>,
    pub last_child: Option<FragmentId>,
    pub next_sibling: Option<FragmentId>,
    pub parent: Option<FragmentId>,
    pub z_index: Option<i32>,
    pub is_stacking_context: bool,
    pub is_positioned: bool,
    pub is_float: bool,
    pub clips_overflow: bool,
    pub payload: FragmentPayload,
}
impl Fragment {
    pub fn padding_rect(&self) -> PhysicalRect {
        inset_rect(self.border_rect, self.border)
    }
    pub fn content_rect(&self) -> PhysicalRect {
        inset_rect(self.padding_rect(), self.padding)
    }
    pub fn margin_rect(&self) -> PhysicalRect {
        PhysicalRect {
            x: self.border_rect.x - self.margin.left,
            y: self.border_rect.y - self.margin.top,
            width: self.border_rect.width + self.margin.left + self.margin.right,
            height: self.border_rect.height + self.margin.top + self.margin.bottom,
        }
    }
}

fn inset_rect(rect: PhysicalRect, edges: PhysicalEdges) -> PhysicalRect {
    PhysicalRect {
        x: rect.x + edges.left,
        y: rect.y + edges.top,
        width: (rect.width - edges.left - edges.right).max(0.0),
        height: (rect.height - edges.top - edges.bottom).max(0.0),
    }
}

#[derive(Clone, Debug)]
pub struct FragmentChildren<'a> {
    tree: &'a FragmentTree,
    next: Option<FragmentId>,
}

impl Iterator for FragmentChildren<'_> {
    type Item = FragmentId;
    fn next(&mut self) -> Option<Self::Item> {
        let current = self.next?;
        self.next = self
            .tree
            .get(current)
            .and_then(|fragment| fragment.next_sibling);
        Some(current)
    }
}

#[derive(Debug, Default)]
pub struct FragmentTree {
    fragments: ChunkedArena<Fragment>,
    lines: Vec<LineBox>,
    line_items: Vec<LineItem>,
    shaped_glyphs: Vec<ShapedGlyph>,
    sticky_constraints: Vec<StickyConstraint>,
    grid_infos: Vec<DetailedGridInfo>,
    root: Option<FragmentId>,
    node_first_fragment: FxHashMap<NodeId, FragmentId>,
    node_extra_fragments: FxHashMap<NodeId, SmallVec<[FragmentId; 2]>>,
}

impl FragmentTree {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn clear(&mut self) {
        *self = Self::default();
    }
    // Index every fragment under its DOM node; only allocate a list when a node splits.
    pub fn alloc_fragment(&mut self, fragment: Fragment) -> FragmentId {
        let node_id = fragment.node_id;
        let index = self.fragments.alloc(fragment);
        let id = FragmentId::from_index(index).expect("fragment arena exhausted");
        if let Some(node) = node_id {
            match self.node_first_fragment.entry(node) {
                std::collections::hash_map::Entry::Vacant(slot) => {
                    slot.insert(id);
                }
                std::collections::hash_map::Entry::Occupied(slot) => {
                    let first = *slot.get();
                    let list = self.node_extra_fragments.entry(node).or_insert_with(|| {
                        let mut v = SmallVec::new();
                        v.push(first);
                        v
                    });
                    list.push(id);
                }
            }
        }
        id
    }
    pub fn append_child(&mut self, parent: FragmentId, child: FragmentId) {
        let Some(last_child) = self.get(parent).map(|fragment| fragment.last_child) else {
            return;
        };
        let Some(fragment) = self.get_mut(child) else {
            return;
        };
        fragment.parent = Some(parent);
        fragment.next_sibling = None;
        if let Some(last) = last_child {
            if let Some(sibling) = self.get_mut(last) {
                sibling.next_sibling = Some(child);
            }
        }
        if let Some(parent_fragment) = self.get_mut(parent) {
            if last_child.is_none() {
                parent_fragment.first_child = Some(child);
            }
            parent_fragment.last_child = Some(child);
        }
    }
    pub fn get(&self, id: FragmentId) -> Option<&Fragment> {
        self.fragments.get(id.index())
    }
    pub fn get_mut(&mut self, id: FragmentId) -> Option<&mut Fragment> {
        self.fragments.get_mut(id.index())
    }
    pub fn push_line_items(&mut self, items: &[LineItem]) -> (u32, u32) {
        let start_index = self.line_items.len();
        let start = u32_len(start_index);
        self.line_items.extend_from_slice(items);
        (start, u32_len(self.line_items.len() - start_index))
    }
    pub fn line_items(&self, line: &LineBox) -> &[LineItem] {
        let start = line.item_start as usize;
        let Some(end) = start.checked_add(line.item_len as usize) else {
            return &[];
        };
        self.line_items.get(start..end).unwrap_or(&[])
    }
    pub fn push_lines(&mut self, lines: impl IntoIterator<Item = LineBox>) -> (u32, u32) {
        let start_index = self.lines.len();
        let start = u32_len(start_index);
        self.lines.extend(lines);
        (start, u32_len(self.lines.len() - start_index))
    }
    pub fn lines_for(&self, frag: &Fragment) -> &[LineBox] {
        match frag.payload {
            FragmentPayload::LineRange { start, len } => {
                let start = start as usize;
                let Some(end) = start.checked_add(len as usize) else {
                    return &[];
                };
                self.lines.get(start..end).unwrap_or(&[])
            }
            _ => &[],
        }
    }
    pub fn push_glyphs(&mut self, glyphs: &[ShapedGlyph]) -> (u32, u32) {
        let start_index = self.shaped_glyphs.len();
        let start = u32_len(start_index);
        self.shaped_glyphs.extend_from_slice(glyphs);
        (start, u32_len(self.shaped_glyphs.len() - start_index))
    }
    pub fn glyphs(&self) -> &[ShapedGlyph] {
        &self.shaped_glyphs
    }
    pub fn push_sticky(&mut self, s: StickyConstraint) -> u32 {
        let index = u32_len(self.sticky_constraints.len());
        self.sticky_constraints.push(s);
        index
    }
    pub fn sticky(&self, idx: u32) -> Option<&StickyConstraint> {
        self.sticky_constraints.get(idx as usize)
    }
    pub fn push_grid_info(&mut self, info: DetailedGridInfo) -> u32 {
        let index = u32_len(self.grid_infos.len());
        self.grid_infos.push(info);
        index
    }
    pub fn grid_info(&self, idx: u32) -> Option<&DetailedGridInfo> {
        self.grid_infos.get(idx as usize)
    }
    pub fn fragments_for_node(&self, node: NodeId) -> &[FragmentId] {
        if !self.node_extra_fragments.is_empty() {
            if let Some(list) = self.node_extra_fragments.get(&node) {
                return list.as_slice();
            }
        }
        self.node_first_fragment
            .get(&node)
            .map_or(&[], std::slice::from_ref)
    }
    pub fn set_root(&mut self, id: FragmentId) {
        self.root = Some(id);
    }
    pub fn root(&self) -> Option<FragmentId> {
        self.root
    }
    pub fn children(&self, id: FragmentId) -> FragmentChildren<'_> {
        let first = self.get(id).and_then(|fragment| fragment.first_child);
        FragmentChildren {
            tree: self,
            next: first,
        }
    }
    pub fn len(&self) -> usize {
        self.fragments.live_count()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}
fn u32_len(len: usize) -> u32 {
    u32::try_from(len).expect("layout storage length exceeds u32")
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CachedRare {
    pub content_rect: PhysicalRect,
    pub positioning_area: PhysicalRect,
}

#[derive(Debug, Default)]
pub struct LayoutCache {
    entries: ChunkedArena<LayoutCacheEntry>,
    rare: Vec<CachedRare>,
    rare_free: Vec<u32>,
    index: FxHashMap<(BoxId, u64), u32>,
    by_box: FxHashMap<BoxId, SmallVec<[u64; 2]>>,
}
impl LayoutCache {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn lookup(
        &self,
        box_id: BoxId,
        constraint_hash: u64,
    ) -> Option<(&LayoutCacheEntry, Option<&CachedRare>)> {
        let &entry_index = self.index.get(&(box_id, constraint_hash))?;
        let entry = self.entries.get(entry_index)?;
        let rare = entry
            .rare_idx
            .and_then(|slot| self.rare.get((slot.get() - 1) as usize));
        Some((entry, rare))
    }
    pub fn insert(&mut self, box_id: BoxId, mut entry: LayoutCacheEntry, rare: Option<CachedRare>) {
        let hash = entry.constraint_hash;
        let key = (box_id, hash);
        if let Some(&entry_index) = self.index.get(&key) {
            let old_rare = self
                .entries
                .get(entry_index)
                .and_then(|cached| cached.rare_idx);
            entry.rare_idx = self.resolve_rare(old_rare, rare);
            if let Some(cached) = self.entries.get_mut(entry_index) {
                *cached = entry;
            }
            return;
        }
        if self.index.len() >= DEFAULT_CACHE_CAP {
            if let Some(&evict) = self.index.keys().next() {
                self.remove_key(evict);
            }
        }
        entry.rare_idx = rare.and_then(|value| self.alloc_rare(value));
        let entry_index = self.entries.alloc(entry);
        self.index.insert(key, entry_index);
        self.by_box.entry(box_id).or_default().push(hash);
    }
    pub fn invalidate_box(&mut self, box_id: BoxId) {
        let Some(hashes) = self.by_box.remove(&box_id) else {
            return;
        };
        for hash in hashes {
            self.remove_entry(box_id, hash);
        }
    }
    pub fn clear(&mut self) {
        *self = Self::default();
    }
    pub fn len(&self) -> usize {
        self.index.len()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    fn resolve_rare(
        &mut self,
        old_slot: Option<NonZeroU32>,
        rare: Option<CachedRare>,
    ) -> Option<NonZeroU32> {
        match (old_slot, rare) {
            (Some(slot), Some(value)) => {
                let index = (slot.get() - 1) as usize;
                if let Some(existing) = self.rare.get_mut(index) {
                    *existing = value;
                    return Some(slot);
                }
                self.alloc_rare(value)
            }
            (Some(slot), None) => {
                self.release_rare(slot);
                None
            }
            (None, Some(value)) => self.alloc_rare(value),
            (None, None) => None,
        }
    }
    // Rare payloads live in a free-listed side vec so entries stay <= 56 bytes.
    fn alloc_rare(&mut self, value: CachedRare) -> Option<NonZeroU32> {
        if let Some(index) = self.rare_free.pop() {
            self.rare[index as usize] = value;
            return NonZeroU32::new(index.checked_add(1)?);
        }
        let index = u32::try_from(self.rare.len()).ok()?;
        self.rare.push(value);
        NonZeroU32::new(index.checked_add(1)?)
    }
    fn release_rare(&mut self, slot: NonZeroU32) {
        let index = slot.get() - 1;
        if self.rare.get(index as usize).is_some() {
            self.rare_free.push(index);
        }
    }
    fn remove_entry(&mut self, box_id: BoxId, hash: u64) {
        let Some(entry_index) = self.index.remove(&(box_id, hash)) else {
            return;
        };
        if let Some(entry) = self.entries.free(entry_index) {
            if let Some(slot) = entry.rare_idx {
                self.release_rare(slot);
            }
        }
    }
    fn remove_key(&mut self, key: (BoxId, u64)) {
        let (box_id, hash) = key;
        let Some(hashes) = self.by_box.get_mut(&box_id) else {
            return;
        };
        hashes.retain(|cached_hash| *cached_hash != hash);
        let empty = hashes.is_empty();
        if empty {
            self.by_box.remove(&box_id);
        }
        self.remove_entry(box_id, hash);
    }
}

#[cfg(test)]
mod tests {
    use super::{
        CachedRare, DetailedGridInfo, Fragment, FragmentPayload, FragmentTree, LayoutCache,
        LineBox, StickyConstraint, DEFAULT_CACHE_CAP,
    };
    use crate::geometry::{PhysicalEdges, PhysicalRect, PhysicalSize};
    use crate::{BoxId, FragmentId, LayoutCacheEntry};
    use wave_dom::NodeId;
    use wave_text::shape::ShapedGlyph;
    use std::mem::size_of;

    fn box_id(index: u32) -> BoxId {
        BoxId::from_index(index).expect("box id")
    }
    fn rect(x: f32, y: f32, width: f32, height: f32) -> PhysicalRect {
        PhysicalRect {
            x,
            y,
            width,
            height,
        }
    }
    fn edges(top: f32, right: f32, bottom: f32, left: f32) -> PhysicalEdges {
        PhysicalEdges {
            top,
            right,
            bottom,
            left,
        }
    }
    fn entry(constraint_hash: u64, width: f32) -> LayoutCacheEntry {
        LayoutCacheEntry {
            constraint_hash,
            width,
            ..Default::default()
        }
    }
    fn rare(content_width: f32) -> CachedRare {
        CachedRare {
            content_rect: rect(0.0, 0.0, content_width, 0.0),
            positioning_area: PhysicalRect::default(),
        }
    }
    fn empty_fragment(box_index: u32, node_index: Option<u32>) -> Fragment {
        Fragment {
            box_id: box_id(box_index),
            node_id: node_index.and_then(NodeId::from_index),
            border_rect: PhysicalRect::default(),
            padding: PhysicalEdges::default(),
            border: PhysicalEdges::default(),
            margin: PhysicalEdges::default(),
            ink_overflow: PhysicalRect::default(),
            scroll_overflow: PhysicalSize::default(),
            first_baseline: None,
            last_baseline: None,
            first_child: None,
            last_child: None,
            next_sibling: None,
            parent: None,
            z_index: None,
            is_stacking_context: false,
            is_positioned: false,
            is_float: false,
            clips_overflow: false,
            payload: FragmentPayload::None,
        }
    }
    #[test]
    fn size_budgets_hold() {
        assert!(size_of::<LayoutCacheEntry>() <= 56);
        assert_eq!(size_of::<Option<BoxId>>(), 4);
        assert_eq!(size_of::<Option<FragmentId>>(), 4);
        assert_eq!(size_of::<Option<NodeId>>(), 4);
        assert_eq!(size_of::<FragmentPayload>(), 12);
        assert_eq!(size_of::<CachedRare>(), 32);
    }
    #[test]
    fn parent_child_links_and_node_index() {
        let mut tree = FragmentTree::new();
        let root = tree.alloc_fragment(empty_fragment(0, Some(0)));
        let node = NodeId::from_index(5).expect("node id");
        let first = tree.alloc_fragment(empty_fragment(1, Some(5)));
        let second = tree.alloc_fragment(empty_fragment(2, Some(5)));
        tree.append_child(root, first);
        tree.append_child(root, second);
        tree.set_root(root);
        assert_eq!(tree.root(), Some(root));
        assert_eq!(tree.len(), 3);
        let root_fragment = tree.get(root).expect("root fragment");
        assert_eq!(root_fragment.first_child, Some(first));
        assert_eq!(root_fragment.last_child, Some(second));
        assert_eq!(tree.get(first).and_then(|f| f.parent), Some(root));
        assert_eq!(tree.get(second).and_then(|f| f.parent), Some(root));
        assert_eq!(tree.get(first).and_then(|f| f.next_sibling), Some(second));
        assert_eq!(tree.get(second).and_then(|f| f.next_sibling), None);
        assert_eq!(tree.children(root).collect::<Vec<_>>(), vec![first, second]);
        assert_eq!(tree.fragments_for_node(node), &[first, second]);
        let root_node = NodeId::from_index(0).expect("node id");
        assert_eq!(tree.fragments_for_node(root_node), &[root]);
        let missing = NodeId::from_index(99).expect("node id");
        assert!(tree.fragments_for_node(missing).is_empty());
    }
    #[test]
    fn fragment_rects_apply_edges() {
        let mut fragment = empty_fragment(0, None);
        fragment.border_rect = rect(10.0, 20.0, 100.0, 60.0);
        fragment.border = edges(2.0, 4.0, 6.0, 8.0);
        fragment.padding = edges(1.0, 3.0, 5.0, 7.0);
        fragment.margin = edges(10.0, 20.0, 30.0, 40.0);
        assert_eq!(fragment.padding_rect(), rect(18.0, 22.0, 88.0, 52.0));
        assert_eq!(fragment.content_rect(), rect(25.0, 23.0, 78.0, 46.0));
        assert_eq!(fragment.margin_rect(), rect(-30.0, 10.0, 160.0, 100.0));
    }
    #[test]
    fn line_boxes_glyphs_and_side_tables_store_ranges() {
        let mut tree = FragmentTree::new();
        let glyph = ShapedGlyph {
            glyph_id: 4,
            ..Default::default()
        };
        assert_eq!(tree.push_glyphs(&[glyph, glyph]), (0, 2));
        assert_eq!(tree.glyphs(), &[glyph, glyph]);
        let lines = vec![
            LineBox::default(),
            LineBox {
                truncated_by_line_clamp: true,
                ..Default::default()
            },
        ];
        let (start, len) = tree.push_lines(lines.clone());
        assert_eq!((start, len), (0, 2));
        let mut fragment = empty_fragment(0, None);
        fragment.payload = FragmentPayload::LineRange { start, len };
        assert_eq!(tree.lines_for(&fragment), lines.as_slice());
        fragment.payload = FragmentPayload::None;
        assert!(tree.lines_for(&fragment).is_empty());
        let sticky_idx = tree.push_sticky(StickyConstraint::default());
        assert!(tree.sticky(sticky_idx).is_some());
        let grid_idx = tree.push_grid_info(DetailedGridInfo::default());
        assert!(tree.grid_info(grid_idx).is_some());
    }
    #[test]
    fn layout_cache_hits_updates_and_invalidates() {
        let mut cache = LayoutCache::new();
        let (box_a, box_b) = (box_id(1), box_id(2));
        let mut cached_entry = entry(7, 100.0);
        let first_rare = rare(90.0);
        assert!(cache.lookup(box_a, 7).is_none());
        cache.insert(box_a, cached_entry, Some(first_rare));
        let (cached, cached_rare) = cache.lookup(box_a, 7).expect("cache hit");
        assert_eq!(cached.width, 100.0);
        assert_eq!(cached_rare, Some(&first_rare));
        cached_entry.width = 120.0;
        let updated_rare = rare(110.0);
        cache.insert(box_a, cached_entry, Some(updated_rare));
        assert_eq!(cache.len(), 1);
        let (cached, cached_rare) = cache.lookup(box_a, 7).expect("cache hit");
        assert_eq!(cached.width, 120.0);
        assert_eq!(cached_rare, Some(&updated_rare));
        cache.insert(box_a, entry(8, 0.0), None);
        cache.insert(box_b, entry(7, 0.0), None);
        cache.invalidate_box(box_a);
        assert!(cache.lookup(box_a, 7).is_none());
        assert!(cache.lookup(box_a, 8).is_none());
        assert!(cache.lookup(box_b, 7).is_some());
        assert_eq!(cache.len(), 1);
        cache.clear();
        assert_eq!(cache.len(), 0);
        assert!(cache.lookup(box_b, 7).is_none());
    }
    #[test]
    fn layout_cache_capacity_stays_bounded() {
        let mut cache = LayoutCache::new();
        let total = DEFAULT_CACHE_CAP + 16;
        for index in 0..total {
            let index = u32::try_from(index).expect("index fits");
            cache.insert(box_id(index), entry(u64::from(index), 0.0), None);
        }
        assert_eq!(cache.len(), DEFAULT_CACHE_CAP);
        let last = u32::try_from(total - 1).expect("index fits");
        assert!(cache.lookup(box_id(last), u64::from(last)).is_some());
    }
}
