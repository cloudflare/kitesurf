// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS 2.2 Appendix E stacking plan construction for fragment trees.

use std::cell::RefCell;
use std::cmp::Ordering;

use rustc_hash::FxHashMap;
use style::properties::ComputedValues;
use style::values::computed::{Display, LengthOrAuto, Overflow};
use style::values::generics::ClipRectOrAuto;
use wave_dom::{Document, NodeId};
use wave_layout::fragment::{FragmentTree, LineItem};
use wave_layout::geometry::{snap_to_pixel, PhysicalPoint, PhysicalRect};
use wave_layout::query::ScrollState;
use wave_layout::view::{LayoutView, Piece, PieceFacts, Rounded, ViewItem};
use wave_layout::{BoxId, FragmentId};

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
use core::arch::wasm32::{f32x4_max, f32x4_min, v128};

use crate::border_image;
use crate::borders_shadows::CornerRadius;
use crate::box_styles::BoxStyles;
use crate::effects_replaced;
use crate::style_extract;

mod child_index;
use child_index::ChildIndex;

/// Paint phase within one stacking context.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PaintPhase {
    /// Stacking context root and in-flow non-positioned block content.
    BackgroundAndBorders,
    /// Non-positioned floats.
    Floats,
    /// In-flow inline and line-box foreground.
    ForegroundAndLines,
    /// Positioned descendants and z-indexed stacking contexts.
    Positioned,
    /// Outlines painted last within their stacking context.
    Outline,
}

/// One piece scheduled in a stacking plan.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PaintEntry {
    pub piece: Piece,
    pub abs_origin: PhysicalPoint,
    pub clip_rect: Option<PhysicalRect>,
    pub clip_radii: [CornerRadius; 4],
    pub phase: PaintPhase,
    pub z_index: i32,
    pub transformed: bool,
}

/// Effective clip inherited from overflow-clipping ancestors.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClipInfo {
    pub rect: PhysicalRect,
    pub radii: [CornerRadius; 4],
}

impl ClipInfo {
    fn intersect(self, other: ClipInfo) -> Self {
        let rect = intersect_rect(self.rect, other.rect);
        let radii = intersect_corner_radii(self, other, rect);
        Self { rect, radii }
    }
}

/// Explicit effect and clip scope boundaries interleaved with paint entries.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ScopeMarkerKind {
    BeginEffectScope {
        piece: Piece,
        abs_origin: PhysicalPoint,
        node_id: Option<NodeId>,
        border_rect: Option<PhysicalRect>,
    },
    EndEffectScope {
        piece: Piece,
    },
    BeginClip {
        piece: Piece,
        rect: PhysicalRect,
        radii: [CornerRadius; 4],
    },
    EndClip {
        piece: Piece,
    },
}

/// One scope boundary positioned before `entries[entry_index]`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScopeMarker {
    pub entry_index: u32,
    pub kind: ScopeMarkerKind,
}

/// Ordered paint entries, scope markers, and culling count for a fragment tree.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StackingPlan {
    pub entries: Vec<PaintEntry>,
    pub scope_markers: Vec<ScopeMarker>,
    pub culled_count: u32,
}

impl StackingPlan {
    /// Empty the plan while retaining its buffers for the next frame.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.scope_markers.clear();
        self.culled_count = 0;
    }
}

/// Build a stacking plan for `view` clipped to `viewport_clip`.
pub fn build_stacking_plan_for_view(
    view: LayoutView<'_>,
    scroll: &ScrollState,
    viewport_clip: PhysicalRect,
) -> StackingPlan {
    let no_radii = |_: Piece| [CornerRadius::ZERO; 4];
    build_stacking_plan_with_context(view, scroll, viewport_clip, None, &no_radii, None)
}

/// Build a stacking plan for `tree` clipped to `viewport_clip`.
pub fn build_stacking_plan(
    tree: &FragmentTree,
    scroll: &ScrollState,
    viewport_clip: PhysicalRect,
) -> StackingPlan {
    build_stacking_plan_for_view(LayoutView::for_paint(tree), scroll, viewport_clip)
}

/// Build a stacking plan with per-piece circular padding-box radii for clips.
pub fn build_stacking_plan_for_view_with_radii(
    view: LayoutView<'_>,
    scroll: &ScrollState,
    viewport_clip: PhysicalRect,
    clip_radii: &dyn Fn(Piece) -> [f32; 4],
) -> StackingPlan {
    let elliptical = |id: Piece| clip_radii(id).map(CornerRadius::circular);
    build_stacking_plan_with_context(view, scroll, viewport_clip, None, &elliptical, None)
}

/// Build a stacking plan with per-fragment circular padding-box radii for clips.
pub fn build_stacking_plan_with_radii(
    tree: &FragmentTree,
    scroll: &ScrollState,
    viewport_clip: PhysicalRect,
    clip_radii: &dyn Fn(FragmentId) -> [f32; 4],
) -> StackingPlan {
    let piece_radii = |piece: Piece| clip_radii(FragmentId::from(piece));
    build_stacking_plan_for_view_with_radii(
        LayoutView::for_paint(tree),
        scroll,
        viewport_clip,
        &piece_radii,
    )
}

/// Build a stacking plan preserving elliptical padding-box clip radii.
pub fn build_stacking_plan_for_view_with_elliptical_radii(
    view: LayoutView<'_>,
    scroll: &ScrollState,
    viewport_clip: PhysicalRect,
    styles: Option<BoxStyles<'_>>,
    clip_radii: &dyn Fn(Piece) -> [CornerRadius; 4],
) -> StackingPlan {
    build_stacking_plan_with_context(view, scroll, viewport_clip, styles, clip_radii, None)
}

/// Build a stacking plan preserving elliptical padding-box clip radii.
pub fn build_stacking_plan_with_elliptical_radii(
    tree: &FragmentTree,
    scroll: &ScrollState,
    viewport_clip: PhysicalRect,
    styles: Option<BoxStyles<'_>>,
    clip_radii: &dyn Fn(FragmentId) -> [CornerRadius; 4],
) -> StackingPlan {
    let piece_radii = |piece: Piece| clip_radii(FragmentId::from(piece));
    build_stacking_plan_for_view_with_elliptical_radii(
        LayoutView::for_paint(tree),
        scroll,
        viewport_clip,
        styles,
        &piece_radii,
    )
}

/// What style facts depend on: the computed style, the fragment flags, and for a pseudo
/// its box and origin. A reused fragment id with another key recomputes its facts.
#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
struct StyleKey {
    style: usize,
    box_id: u32,
    origin: u32,
    positioned: bool,
    clips_overflow: bool,
}

impl StyleKey {
    fn element(cv: &ComputedValues, positioned: bool, clips_overflow: bool) -> Self {
        Self {
            style: cv as *const ComputedValues as usize,
            box_id: 0,
            origin: 0,
            positioned,
            clips_overflow,
        }
    }

    fn pseudo(box_id: BoxId, origin: NodeId, positioned: bool, clips_overflow: bool) -> Self {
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
struct StyleCacheEntry {
    key: StyleKey,
    facts: u16,
}

/// Style facts kept across the page plans of one print layout, keyed by what they depend on,
/// and the per-parent child bounds built once for the same layout.
#[derive(Default)]
pub struct PlanStyleCache {
    entries: Vec<StyleCacheEntry>,
    index: Option<ChildIndex>,
}

/// Build a stacking plan while reusing style facts from earlier pages of the same layout.
pub fn build_stacking_plan_for_view_with_elliptical_radii_cached(
    view: LayoutView<'_>,
    scroll: &ScrollState,
    viewport_clip: PhysicalRect,
    styles: Option<BoxStyles<'_>>,
    clip_radii: &dyn Fn(Piece) -> [CornerRadius; 4],
    cache: &mut PlanStyleCache,
) -> StackingPlan {
    build_stacking_plan_with_context(view, scroll, viewport_clip, styles, clip_radii, Some(cache))
}

/// Build a stacking plan while reusing style facts from earlier pages of the same layout.
pub fn build_stacking_plan_with_elliptical_radii_cached(
    tree: &FragmentTree,
    scroll: &ScrollState,
    viewport_clip: PhysicalRect,
    styles: Option<BoxStyles<'_>>,
    clip_radii: &dyn Fn(FragmentId) -> [CornerRadius; 4],
    cache: &mut PlanStyleCache,
) -> StackingPlan {
    let piece_radii = |piece: Piece| clip_radii(FragmentId::from(piece));
    build_stacking_plan_for_view_with_elliptical_radii_cached(
        LayoutView::for_paint(tree),
        scroll,
        viewport_clip,
        styles,
        &piece_radii,
        cache,
    )
}

#[cfg_attr(hotpath_wasm, hotpath::measure)]
fn build_stacking_plan_with_context(
    view: LayoutView<'_>,
    scroll: &ScrollState,
    viewport_clip: PhysicalRect,
    styles: Option<BoxStyles<'_>>,
    clip_radii: &dyn Fn(Piece) -> [CornerRadius; 4],
    cache: Option<&mut PlanStyleCache>,
) -> StackingPlan {
    let mut plan = StackingPlan::default();
    build_stacking_plan_into(
        &mut plan,
        view,
        scroll,
        viewport_clip,
        styles,
        clip_radii,
        cache,
    );
    plan
}

/// Build a stacking plan into the given plan, reusing its buffers and the thread scratch tables.
#[cfg_attr(hotpath_wasm, hotpath::measure)]
pub fn build_stacking_plan_into(
    plan: &mut StackingPlan,
    view: LayoutView<'_>,
    scroll: &ScrollState,
    viewport_clip: PhysicalRect,
    styles: Option<BoxStyles<'_>>,
    clip_radii: &dyn Fn(Piece) -> [CornerRadius; 4],
    cache: Option<&mut PlanStyleCache>,
) {
    plan.clear();
    let Some(root) = view.root_piece() else {
        return;
    };
    let Some(Rounded(root_border)) = view.border_box(root) else {
        return;
    };
    let sticky = sticky_offset_for(view, root, scroll);
    let root_scroll = view.scroll_offset_in(scroll, root);
    let root_origin = PhysicalPoint {
        x: root_border.x - root_scroll.x + sticky.x,
        y: root_border.y - root_scroll.y + sticky.y,
    };
    let mut cache = cache;
    if let Some(cache) = &mut cache {
        if cache.index.is_none() {
            let index = ChildIndex::build(view, styles, cache);
            cache.index = Some(index);
        }
    }
    let mut builder = PlanBuilder::new(
        view,
        scroll,
        viewport_clip,
        styles,
        clip_radii,
        root,
        root_origin,
        root_scroll,
        cache,
    );
    PLAN_SCRATCH.with(|cell| {
        let _trim = ScratchTrim(cell);
        let mut scratch = cell.borrow_mut();
        scratch.begin();
        builder.prepare_root(root, &mut scratch);
        builder.emit_context(
            root,
            root_origin,
            None,
            PaintPhase::BackgroundAndBorders,
            plan,
            &mut scratch,
        );
        builder.finish_scopes(plan);
    });
}

const NO_PSEUDO_GROUP: u32 = u32::MAX;
const MAX_STACKING_SCRATCH_DEPTH: usize = 16;
/// Retained scratch bytes above which a plan buffer is released after a frame.
const PLAN_SCRATCH_KEEP_BYTES: usize = 512 * 1024;
/// Retained fragment page bytes kept across frames.
const PLAN_SCRATCH_PAGE_BYTES: usize = 1024 * 1024;
/// Style fact cache entries kept for one plan.
const PLAN_SCRATCH_CACHE_ENTRIES: usize = 1024;
const CORNER_EPSILON: f32 = 1e-4;
/// Far enough past any viewport that an unclipped axis never clips.
const UNCLIPPED_REACH: f32 = 1.0e6;
/// Painting snaps origins and clip edges to pixels, and sums them in another order.
const CHILD_BAND_SLACK: f32 = 2.0;

fn near(a: f32, b: f32) -> bool {
    (a - b).abs() <= CORNER_EPSILON
}

fn rect_edges(r: PhysicalRect) -> (f32, f32, f32, f32) {
    (r.x, r.y, r.x + r.width, r.y + r.height)
}

fn active_corner(
    clip: ClipInfo,
    corner: usize,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
) -> CornerRadius {
    let (cx0, cy0, cx1, cy1) = rect_edges(clip.rect);
    let active = match corner {
        0 => near(x0, cx0) && near(y0, cy0),
        1 => near(x1, cx1) && near(y0, cy0),
        2 => near(x1, cx1) && near(y1, cy1),
        _ => near(x0, cx0) && near(y1, cy1),
    };
    if active {
        clip.radii
            .get(corner)
            .copied()
            .unwrap_or(CornerRadius::ZERO)
    } else {
        CornerRadius::ZERO
    }
}

fn intersect_corner_radii(a: ClipInfo, b: ClipInfo, rect: PhysicalRect) -> [CornerRadius; 4] {
    if rect.width <= 0.0 || rect.height <= 0.0 {
        return [CornerRadius::ZERO; 4];
    }
    let (x0, y0, x1, y1) = rect_edges(rect);
    let mut out = [CornerRadius::ZERO; 4];
    for (index, slot) in out.iter_mut().enumerate() {
        let ca = active_corner(a, index, x0, y0, x1, y1);
        let cb = active_corner(b, index, x0, y0, x1, y1);
        *slot = CornerRadius::new(ca.rx.max(cb.rx), ca.ry.max(cb.ry));
    }
    out
}

#[derive(Clone, Copy)]
struct ContextItem {
    id: Piece,
    origin: PhysicalPoint,
    clip: Option<ClipInfo>,
    z_index: i32,
    phase: PaintPhase,
    is_stacking_context: bool,
    pseudo_group: u32,
    visible: bool,
    transformed: bool,
}

#[derive(Default)]
struct ContextBuckets {
    negative: Vec<ContextItem>,
    blocks: Vec<ContextItem>,
    floats: Vec<ContextItem>,
    foreground: Vec<ContextItem>,
    zero: Vec<ContextItem>,
    positive: Vec<ContextItem>,
}

impl ContextBuckets {
    fn buckets(&mut self) -> [&mut Vec<ContextItem>; 6] {
        [
            &mut self.negative,
            &mut self.blocks,
            &mut self.floats,
            &mut self.foreground,
            &mut self.zero,
            &mut self.positive,
        ]
    }

    fn clear(&mut self) {
        for bucket in self.buckets() {
            bucket.clear();
        }
    }

    fn trim(&mut self) {
        for bucket in self.buckets() {
            trim_vec(bucket);
        }
    }
}

fn trim_vec<T>(vec: &mut Vec<T>) {
    let bytes = vec.capacity().saturating_mul(std::mem::size_of::<T>());
    if bytes > PLAN_SCRATCH_KEEP_BYTES {
        *vec = Vec::new();
    }
}

fn trim_map<K, V>(map: &mut FxHashMap<K, V>) {
    let bytes = map.capacity().saturating_mul(std::mem::size_of::<(K, V)>());
    if bytes > PLAN_SCRATCH_KEEP_BYTES {
        *map = FxHashMap::default();
    }
}

#[derive(Default)]
struct PlanScratch {
    pending: Vec<PendingFragment>,
    bucket_pool: Vec<ContextBuckets>,
    groups: Vec<ContextBuckets>,
    free_groups: Vec<usize>,
    state: FragmentState,
    frames_scratch: Vec<FrameSpec>,
    outline_entries: Vec<ScheduledOutline>,
    z_sort: Vec<ContextItem>,
    dom_scope_cache: FxHashMap<NodeId, Option<DomScope>>,
    dom_own_cache: FxHashMap<NodeId, Option<DomScope>>,
    dom_path_scratch: Vec<NodeId>,
    dom_chain_scratch: Vec<DomScope>,
}

#[derive(Clone, Copy)]
struct ScheduledOutline {
    entry: PaintEntry,
    base_head: Option<u32>,
}

impl PlanScratch {
    /// Start a frame: tables are epoch-stamped, so only the small frame lists are reset.
    fn begin(&mut self) {
        self.pending.clear();
        self.frames_scratch.clear();
        self.outline_entries.clear();
        self.z_sort.clear();
        for buckets in &mut self.groups {
            buckets.clear();
        }
        self.free_groups.clear();
        self.free_groups.extend(0..self.groups.len());
        for buckets in &mut self.bucket_pool {
            buckets.clear();
        }
        self.dom_scope_cache.clear();
        self.dom_own_cache.clear();
        self.dom_path_scratch.clear();
        self.dom_chain_scratch.clear();
        self.state.begin();
    }

    fn take_buckets(&mut self) -> ContextBuckets {
        let mut buckets = self.bucket_pool.pop().unwrap_or_default();
        buckets.clear();
        buckets
    }

    fn return_buckets(&mut self, mut buckets: ContextBuckets) {
        if self.bucket_pool.len() < MAX_STACKING_SCRATCH_DEPTH {
            buckets.clear();
            self.bucket_pool.push(buckets);
        }
    }

    fn alloc_group(&mut self) -> usize {
        if let Some(index) = self.free_groups.pop() {
            if let Some(group) = self.groups.get_mut(index) {
                group.clear();
            }
            return index;
        }
        let index = self.groups.len();
        self.groups.push(ContextBuckets::default());
        index
    }

    fn take_group(&mut self, index: usize) -> ContextBuckets {
        self.groups
            .get_mut(index)
            .map(std::mem::take)
            .unwrap_or_default()
    }

    fn return_group(&mut self, index: usize, mut buckets: ContextBuckets) {
        buckets.clear();
        let Some(group) = self.groups.get_mut(index) else {
            return;
        };
        *group = buckets;
        self.free_groups.push(index);
    }

    /// A group's buckets, or the context's own buckets when the group is gone.
    fn group_bucket<'m>(
        &'m mut self,
        group: Option<usize>,
        main: &'m mut ContextBuckets,
    ) -> &'m mut ContextBuckets {
        match group {
            Some(index) => self.groups.get_mut(index).unwrap_or(main),
            None => main,
        }
    }

    /// Drop large retained buffers so one huge page does not pin memory for the thread.
    fn trim(&mut self) {
        trim_vec(&mut self.pending);
        trim_vec(&mut self.frames_scratch);
        trim_vec(&mut self.outline_entries);
        trim_vec(&mut self.z_sort);
        trim_vec(&mut self.free_groups);
        for buckets in &mut self.groups {
            buckets.trim();
        }
        trim_vec(&mut self.groups);
        for buckets in &mut self.bucket_pool {
            buckets.trim();
        }
        trim_vec(&mut self.bucket_pool);
        trim_vec(&mut self.dom_path_scratch);
        trim_vec(&mut self.dom_chain_scratch);
        trim_map(&mut self.dom_scope_cache);
        trim_map(&mut self.dom_own_cache);
        self.state.trim();
    }
}

std::thread_local! {
    /// One frame's plan scratch, kept so the dense tables are not allocated and cleared again.
    static PLAN_SCRATCH: RefCell<PlanScratch> = RefCell::new(PlanScratch::default());
}

/// Trims the thread's plan scratch on scope exit, including early returns and panics.
struct ScratchTrim<'a>(&'a RefCell<PlanScratch>);

impl Drop for ScratchTrim<'_> {
    fn drop(&mut self) {
        if let Ok(mut scratch) = self.0.try_borrow_mut() {
            scratch.trim();
        }
    }
}

#[derive(Clone, Copy)]
struct PendingFragment {
    id: Piece,
    parent_id: Piece,
    parent_is_flex_or_grid: bool,
    parent_origin: PhysicalPoint,
    parent_scroll: PhysicalPoint,
    /// Clip that every child of the parent receives, already intersected with the parent's own.
    parent_clip: Option<ClipInfo>,
    clip_ancestor: Option<Piece>,
    ancestor_in_fixed: bool,
    ancestor_transformed: bool,
    group: Option<usize>,
    siblings_pushed: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FrameSpec {
    Effect(Piece),
    DomEffect {
        fragment: Piece,
        node: NodeId,
        fallback: Piece,
    },
    Clip(Piece),
    LegacyClip(Piece),
}

const LEGACY_UNRESOLVED: u8 = 0;
const LEGACY_ABSENT: u8 = 1;
const LEGACY_PRESENT: u8 = 2;
const BASE_UNKNOWN: u32 = 0;
const BASE_NONE: u32 = 1;
const BASE_FIRST: u32 = 2;
const FLAG_RECORDED: u8 = 4;

/// Style-derived facts for a fragment, computed once per plan walk and cached as bits.
const FACT_FETCHED: u16 = 1 << 0;
const FACT_STYLE_PRESENT: u16 = 1 << 1;
const FACT_REACHES_OUT: u16 = 1 << 2;
const FACT_HAS_OUTLINE: u16 = 1 << 3;
const FACT_FLEX_OR_GRID: u16 = 1 << 5;
const FACT_ATOMIC_INLINE: u16 = 1 << 6;
const FACT_CLIPS_X: u16 = 1 << 7;
const FACT_CLIPS_Y: u16 = 1 << 8;
const FACT_ABS_CLIP: u16 = 1 << 9;
const PSEUDO_UNKNOWN: u32 = 0;
const PSEUDO_NONE: u32 = 1;

fn compute_style_facts(cv: &ComputedValues, positioned: bool, clips_overflow: bool) -> u16 {
    use style::values::specified::box_::{DisplayInside, DisplayOutside};
    let mut facts = FACT_FETCHED | FACT_STYLE_PRESENT;
    let effects = cv.get_effects();
    let outline = crate::style_extract::extract_outline(cv);
    if !effects.box_shadow.0.is_empty() || !effects.filter.0.is_empty() || outline.is_some() {
        facts |= FACT_REACHES_OUT;
    }
    if outline.is_some() {
        facts |= FACT_HAS_OUTLINE;
    }
    let display = cv.get_box().display;
    if matches!(
        display.inside(),
        DisplayInside::Flex | DisplayInside::Grid | DisplayInside::GridLanes
    ) {
        facts |= FACT_FLEX_OR_GRID;
    }
    if display.outside() == DisplayOutside::Inline && display.inside() != DisplayInside::Flow {
        facts |= FACT_ATOMIC_INLINE;
    }
    if clips_overflow {
        if *cv.get_overflow_x() != Overflow::Visible {
            facts |= FACT_CLIPS_X;
        }
        if *cv.get_overflow_y() != Overflow::Visible {
            facts |= FACT_CLIPS_Y;
        }
    }
    if positioned
        && cv.get_box().position.is_absolutely_positioned()
        && matches!(&effects.clip, ClipRectOrAuto::Rect(_))
    {
        facts |= FACT_ABS_CLIP;
    }
    facts
}

#[derive(Clone, Copy)]
struct FrameNode {
    frame: FrameSpec,
    prev: Option<u32>,
}

const ORIGIN_SET: u8 = 8;

/// Slots in one page of the fragment table. A page is allocated when a fragment on it is
/// written, so painting a viewport pays only for the pages it reaches.
const SLOT_PAGE_LEN: usize = 64;

#[derive(Clone, Copy, Default)]
struct FragmentSlot {
    stamp: u32,
    flags: u8,
    legacy: u8,
    style_facts: u16,
    pseudo_origin: u32,
    base_head: u32,
    clip_info: u32,
    clip_parent: Option<Piece>,
    origin: PhysicalPoint,
}

#[derive(Default)]
struct FragmentState {
    /// Pages of fragment records, allocated on first write. A record is valid only when its
    /// stamp is the current frame's epoch.
    pages: Vec<Option<Box<[FragmentSlot]>>>,
    epoch: u32,
    clip_infos: Vec<ClipInfo>,
    legacy_rects: FxHashMap<Piece, PhysicalRect>,
    frame_nodes: Vec<FrameNode>,
    /// Style facts shared by fragments with the same computed style within one plan.
    style_cache: FxHashMap<StyleKey, u16>,
    last_style: StyleKey,
    last_style_facts: u16,
}

/// The innermost frame around a fragment, as an index into `frame_nodes`.
type FrameHead = Option<u32>;

fn dense_slot<T: Clone + Default>(vec: &mut Vec<T>, index: usize) -> &mut T {
    if vec.len() <= index {
        vec.resize(index + 1, T::default());
    }
    &mut vec[index]
}

impl FragmentState {
    fn begin(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        if self.epoch == 0 {
            self.pages.clear();
            self.epoch = 1;
        }
        self.clip_infos.clear();
        self.legacy_rects.clear();
        self.frame_nodes.clear();
        self.style_cache.clear();
        self.last_style = StyleKey::default();
        self.last_style_facts = 0;
    }

    fn trim(&mut self) {
        for page in &mut self.pages {
            if !page
                .as_ref()
                .is_some_and(|slots| slots.iter().any(|slot| slot.stamp == self.epoch))
            {
                *page = None;
            }
        }
        while self.pages.last().is_some_and(Option::is_none) {
            self.pages.pop();
        }
        let page_bytes = self
            .pages
            .len()
            .saturating_mul(SLOT_PAGE_LEN)
            .saturating_mul(std::mem::size_of::<FragmentSlot>());
        if page_bytes > PLAN_SCRATCH_PAGE_BYTES {
            self.pages = Vec::new();
        }
        trim_vec(&mut self.clip_infos);
        trim_vec(&mut self.frame_nodes);
        trim_map(&mut self.legacy_rects);
        trim_map(&mut self.style_cache);
    }

    fn local_style_facts(&self, key: StyleKey) -> Option<u16> {
        if key == StyleKey::default() {
            return None;
        }
        if self.last_style == key {
            return Some(self.last_style_facts);
        }
        self.style_cache.get(&key).copied()
    }

    fn set_local_style_facts(&mut self, key: StyleKey, facts: u16) {
        if key == StyleKey::default() {
            return;
        }
        self.last_style = key;
        self.last_style_facts = facts;
        if self.style_cache.len() < PLAN_SCRATCH_CACHE_ENTRIES {
            self.style_cache.insert(key, facts);
        }
    }

    fn get(&self, id: Piece) -> Option<&FragmentSlot> {
        let index = id.index() as usize;
        let page = self.pages.get(index / SLOT_PAGE_LEN)?.as_deref()?;
        let slot = page.get(index % SLOT_PAGE_LEN)?;
        (slot.stamp == self.epoch).then_some(slot)
    }

    fn slot(&mut self, id: Piece) -> Option<&mut FragmentSlot> {
        let index = id.index() as usize;
        let page_index = index / SLOT_PAGE_LEN;
        if self.pages.len() <= page_index {
            self.pages.resize_with(page_index + 1, || None);
        }
        let page = self
            .pages
            .get_mut(page_index)?
            .get_or_insert_with(|| vec![FragmentSlot::default(); SLOT_PAGE_LEN].into_boxed_slice());
        let slot = page.get_mut(index % SLOT_PAGE_LEN)?;
        if slot.stamp != self.epoch {
            *slot = FragmentSlot {
                stamp: self.epoch,
                ..Default::default()
            };
        }
        Some(slot)
    }

    fn origin(&self, id: Piece) -> Option<PhysicalPoint> {
        let slot = self.get(id)?;
        (slot.flags & ORIGIN_SET != 0).then_some(slot.origin)
    }

    fn record_origin(&mut self, id: Piece, origin: PhysicalPoint) {
        if self.origin(id).is_none() {
            self.set_origin(id, origin);
        }
    }

    fn set_origin(&mut self, id: Piece, origin: PhysicalPoint) {
        if let Some(slot) = self.slot(id) {
            slot.origin = origin;
            slot.flags |= ORIGIN_SET;
        }
    }

    fn clip_info(&self, id: Piece) -> Option<ClipInfo> {
        let slot = self.get(id)?.clip_info;
        if slot == 0 {
            return None;
        }
        self.clip_infos.get((slot - 1) as usize).copied()
    }

    fn set_clip_info(&mut self, id: Piece, info: ClipInfo) {
        if self.get(id).is_some_and(|slot| slot.clip_info != 0) {
            return;
        }
        self.clip_infos.push(info);
        let slot_index = self.clip_infos.len() as u32;
        if let Some(slot) = self.slot(id) {
            slot.clip_info = slot_index;
        }
    }

    fn legacy_clip_state(&self, id: Piece) -> u8 {
        self.get(id).map_or(LEGACY_UNRESOLVED, |slot| slot.legacy)
    }

    fn legacy_clip_rect(&self, id: Piece) -> Option<PhysicalRect> {
        self.legacy_rects.get(&id).copied()
    }

    fn set_legacy_clip(&mut self, id: Piece, rect: Option<PhysicalRect>) {
        match rect {
            Some(rect) => {
                if let Some(slot) = self.slot(id) {
                    slot.legacy = LEGACY_PRESENT;
                }
                self.legacy_rects.insert(id, rect);
            }
            None => {
                if let Some(slot) = self.slot(id) {
                    slot.legacy = LEGACY_ABSENT;
                }
            }
        }
    }

    fn clip_parent(&self, id: Piece) -> Option<Piece> {
        self.get(id).and_then(|slot| slot.clip_parent)
    }

    fn set_clip_parent(&mut self, id: Piece, parent: Option<Piece>) {
        if let Some(slot) = self.slot(id) {
            slot.clip_parent = parent;
        }
    }

    fn flags(&self, id: Piece) -> Option<(bool, bool)> {
        let raw = self.get(id)?.flags;
        if raw & FLAG_RECORDED == 0 {
            return None;
        }
        Some((raw & 1 != 0, raw & 2 != 0))
    }

    fn set_flags(&mut self, id: Piece, flags: (bool, bool)) {
        let raw = FLAG_RECORDED | u8::from(flags.0) | (u8::from(flags.1) << 1);
        if let Some(slot) = self.slot(id) {
            slot.flags = (slot.flags & ORIGIN_SET) | raw;
        }
    }

    fn style_facts(&self, id: Piece) -> Option<u16> {
        let raw = self.get(id)?.style_facts;
        (raw != 0).then_some(raw)
    }

    fn set_style_facts(&mut self, id: Piece, facts: u16) {
        if let Some(slot) = self.slot(id) {
            slot.style_facts = facts;
        }
    }

    fn pseudo_origin(&self, id: Piece) -> Option<Option<NodeId>> {
        match self.get(id)?.pseudo_origin {
            PSEUDO_UNKNOWN => None,
            PSEUDO_NONE => Some(None),
            raw => Some(NodeId::from_raw(raw)),
        }
    }

    fn set_pseudo_origin(&mut self, id: Piece, origin: Option<NodeId>) {
        let raw = match origin {
            Some(node) => node.raw(),
            None => PSEUDO_NONE,
        };
        if let Some(slot) = self.slot(id) {
            slot.pseudo_origin = raw;
        }
    }

    fn base_head(&self, id: Piece) -> Option<FrameHead> {
        match self.get(id)?.base_head {
            BASE_UNKNOWN => None,
            BASE_NONE => Some(None),
            index => Some(Some(index - BASE_FIRST)),
        }
    }

    fn set_base_head(&mut self, id: Piece, head: Option<u32>) {
        let raw = match head {
            None => BASE_NONE,
            Some(index) => index.saturating_add(BASE_FIRST),
        };
        if let Some(slot) = self.slot(id) {
            slot.base_head = raw;
        }
    }

    fn head_without_own_effect(&self, head: Option<u32>, id: Piece) -> Option<u32> {
        let index = head?;
        let node = self.frame_nodes.get(index as usize)?;
        if matches!(node.frame, FrameSpec::Effect(frame) if frame == id) {
            node.prev
        } else {
            head
        }
    }

    fn push_frame(&mut self, frame: FrameSpec, prev: Option<u32>) -> u32 {
        let index = u32::try_from(self.frame_nodes.len()).unwrap_or(u32::MAX);
        self.frame_nodes.push(FrameNode { frame, prev });
        index
    }

    fn chain_has_effect(&self, head: Option<u32>, ancestor: Piece) -> bool {
        let mut current = head;
        while let Some(index) = current {
            let Some(node) = self.frame_nodes.get(index as usize) else {
                break;
            };
            if matches!(node.frame, FrameSpec::Effect(id) if id == ancestor) {
                return true;
            }
            current = node.prev;
        }
        false
    }

    fn chain_has_dom_effect(&self, head: Option<u32>, node_id: NodeId) -> bool {
        let mut current = head;
        while let Some(index) = current {
            let Some(node) = self.frame_nodes.get(index as usize) else {
                break;
            };
            if matches!(node.frame, FrameSpec::DomEffect { node, .. } if node == node_id) {
                return true;
            }
            current = node.prev;
        }
        false
    }

    fn materialize(&self, head: Option<u32>, out: &mut Vec<FrameSpec>) {
        out.clear();
        let mut current = head;
        while let Some(index) = current {
            let Some(node) = self.frame_nodes.get(index as usize) else {
                break;
            };
            out.push(node.frame);
            current = node.prev;
        }
        out.reverse();
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct DomScope {
    fragment: Piece,
    node: Option<NodeId>,
}

struct PlanBuilder<'a> {
    view: LayoutView<'a>,
    scroll: &'a ScrollState,
    viewport_clip: PhysicalRect,
    styles: Option<BoxStyles<'a>>,
    clip_radii: &'a dyn Fn(Piece) -> [CornerRadius; 4],
    root: Piece,
    root_origin: PhysicalPoint,
    root_scroll: PhysicalPoint,
    active_frames: Vec<FrameSpec>,
    head_path_scratch: Vec<Piece>,
    cache: Option<&'a mut PlanStyleCache>,
}

impl<'a> PlanBuilder<'a> {
    #[allow(clippy::too_many_arguments)]
    fn new(
        view: LayoutView<'a>,
        scroll: &'a ScrollState,
        viewport_clip: PhysicalRect,
        styles: Option<BoxStyles<'a>>,
        clip_radii: &'a dyn Fn(Piece) -> [CornerRadius; 4],
        root: Piece,
        root_origin: PhysicalPoint,
        root_scroll: PhysicalPoint,
        cache: Option<&'a mut PlanStyleCache>,
    ) -> Self {
        Self {
            view,
            scroll,
            viewport_clip,
            styles,
            clip_radii,
            root,
            root_origin,
            root_scroll,
            active_frames: Vec::new(),
            head_path_scratch: Vec::new(),
            cache,
        }
    }

    fn prepare_root(&mut self, root: Piece, scratch: &mut PlanScratch) {
        let transformed = self.view.transform(root).is_some();
        let in_fixed = self.view.is_fixed_position(root);
        self.record_fragment(root, self.root_origin, None, in_fixed, transformed, scratch);
        let mut head = None;
        if self
            .legacy_clip_for(root, self.root_origin, scratch)
            .is_some()
        {
            head = Some(scratch.state.push_frame(FrameSpec::LegacyClip(root), head));
        }
        if self.view.is_stacking_context(root) {
            head = Some(scratch.state.push_frame(FrameSpec::Effect(root), head));
        }
        scratch.state.set_base_head(root, head);
    }

    fn record_fragment(
        &mut self,
        id: Piece,
        origin: PhysicalPoint,
        clip_ancestor: Option<Piece>,
        in_fixed: bool,
        transformed: bool,
        scratch: &mut PlanScratch,
    ) {
        scratch.state.record_origin(id, origin);
        scratch.state.set_clip_parent(id, clip_ancestor);
        scratch.state.set_flags(id, (in_fixed, transformed));
    }

    /// The frames around a fragment that the walk has reached. Most of a long page is out of view,
    /// so they are only worked out for what is painted.
    fn frame_head(&mut self, id: Piece, scratch: &mut PlanScratch) -> FrameHead {
        let mut pending = std::mem::take(&mut self.head_path_scratch);
        let mut current = Some(id);
        while let Some(id) = current {
            if scratch.state.base_head(id).is_some() {
                break;
            }
            pending.push(id);
            current = self.view.parent(id);
        }
        for id in pending.drain(..).rev() {
            self.build_base_frames(id, scratch);
        }
        self.head_path_scratch = pending;
        scratch.state.base_head(id).flatten()
    }

    fn build_base_frames(&mut self, child_id: Piece, scratch: &mut PlanScratch) {
        if self.view.border_box(child_id).is_none() {
            return;
        }
        let mut head = None;
        if let Some(parent_id) = self.view.parent(child_id) {
            head = scratch.state.base_head(parent_id).flatten();
            if self.view.clips_overflow(parent_id) {
                head = Some(scratch.state.push_frame(FrameSpec::Clip(parent_id), head));
            }
        }
        head = self.append_missing_dom_effects(child_id, head, scratch);
        let origin = scratch.state.origin(child_id).unwrap_or_default();
        if self.legacy_clip_for(child_id, origin, scratch).is_some() {
            head = Some(
                scratch
                    .state
                    .push_frame(FrameSpec::LegacyClip(child_id), head),
            );
        }
        if self.view.is_stacking_context(child_id) {
            head = Some(scratch.state.push_frame(FrameSpec::Effect(child_id), head));
        }
        scratch.state.set_base_head(child_id, head);
    }

    fn append_missing_dom_effects(
        &mut self,
        child_id: Piece,
        mut head: Option<u32>,
        scratch: &mut PlanScratch,
    ) -> Option<u32> {
        if self.styles.is_none() || self.view.border_box(child_id).is_none() {
            return head;
        }
        // A pseudo-element's box is a child of its element, whose own effects reach it even
        // when its containing block, and so its parent fragment, is further out.
        let nearest = match self.view.node(child_id) {
            Some(node) => self.nearest_dom_scope_ancestor(node, scratch),
            None => self
                .pseudo_origin_for(child_id, &mut scratch.state)
                .and_then(|origin| {
                    self.dom_scope_for_node(origin, scratch)
                        .or_else(|| self.nearest_dom_scope_ancestor(origin, scratch))
                }),
        };
        scratch.dom_chain_scratch.clear();
        let mut current = nearest;
        while let Some(scope) = current {
            if scope.node.is_none() && scope.fragment == child_id {
                break;
            }
            scratch.dom_chain_scratch.push(scope);
            let scope_node = match scope.node {
                Some(node) => Some(node),
                None => self.view.node(scope.fragment),
            };
            current = scope_node.and_then(|node| self.nearest_dom_scope_ancestor(node, scratch));
        }
        let chain = std::mem::take(&mut scratch.dom_chain_scratch);
        for scope in chain.iter().rev().copied() {
            match scope.node {
                Some(node) => {
                    if !scratch.state.chain_has_dom_effect(head, node) {
                        let frame = FrameSpec::DomEffect {
                            fragment: scope.fragment,
                            node,
                            fallback: child_id,
                        };
                        head = Some(scratch.state.push_frame(frame, head));
                    }
                }
                None => {
                    if !scratch.state.chain_has_effect(head, scope.fragment) {
                        let frame = FrameSpec::Effect(scope.fragment);
                        head = Some(scratch.state.push_frame(frame, head));
                    }
                }
            }
        }
        scratch.dom_chain_scratch = chain;
        head
    }

    fn nearest_dom_scope_ancestor(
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

    fn dom_scope_for_node(&self, node: NodeId, scratch: &mut PlanScratch) -> Option<DomScope> {
        if let Some(cached) = scratch.dom_own_cache.get(&node) {
            return *cached;
        }
        let scope = self.compute_dom_scope_for_node(node);
        scratch.dom_own_cache.insert(node, scope);
        scope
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

    fn origin_for(&mut self, id: Piece, scratch: &mut PlanScratch) -> PhysicalPoint {
        if let Some(origin) = scratch.state.origin(id) {
            return origin;
        }
        let origin = self.compute_origin_uncached(id, &scratch.state);
        scratch.state.set_origin(id, origin);
        origin
    }

    fn compute_origin_uncached(&self, id: Piece, state: &FragmentState) -> PhysicalPoint {
        let Some(Rounded(border)) = self.view.border_box(id) else {
            return PhysicalPoint::default();
        };
        if id == self.root {
            return self.root_origin;
        }
        let Some(parent_id) = self.view.parent(id) else {
            return PhysicalPoint {
                x: border.x,
                y: border.y,
            };
        };
        let parent_origin = state
            .origin(parent_id)
            .unwrap_or_else(|| self.compute_origin_uncached(parent_id, state));
        let scroll_offset = if self.view.clips_overflow(parent_id) && parent_id != self.root {
            self.view.scroll_offset_in(self.scroll, parent_id)
        } else {
            PhysicalPoint::default()
        };
        let sticky = sticky_offset_for(self.view, id, self.scroll);
        let mut origin = PhysicalPoint {
            x: parent_origin.x + border.x - scroll_offset.x + sticky.x,
            y: parent_origin.y + border.y - scroll_offset.y + sticky.y,
        };
        if self.view.is_fixed_position(id) && parent_id == self.root {
            origin.x += self.root_scroll.x;
            origin.y += self.root_scroll.y;
        }
        self.transform_paint_origin(id, origin)
    }

    // A transform that is not a pure translation cannot carry a subpixel paint offset.
    fn transform_paint_origin(&self, id: Piece, origin: PhysicalPoint) -> PhysicalPoint {
        match self.view.transform(id) {
            Some([a, b, c, d, _, _]) if [a, b, c, d] != [1.0, 0.0, 0.0, 1.0] => PhysicalPoint {
                x: snap_to_pixel(origin.x),
                y: snap_to_pixel(origin.y),
            },
            _ => origin,
        }
    }

    fn cached_facts(
        &mut self,
        id: Piece,
        key: StyleKey,
        state: &mut FragmentState,
        compute: impl FnOnce() -> u16,
    ) -> u16 {
        if let Some(cache) = self.cache.as_deref_mut() {
            let index = id.index() as usize;
            if cache.entries.len() <= index {
                cache.entries.resize(index + 1, StyleCacheEntry::default());
            }
            if let Some(slot) = cache.entries.get_mut(index) {
                if slot.key == key && key != StyleKey::default() {
                    return slot.facts;
                }
                let facts = compute();
                *slot = StyleCacheEntry { key, facts };
                return facts;
            }
        }
        if let Some(facts) = state.local_style_facts(key) {
            return facts;
        }
        let facts = compute();
        state.set_local_style_facts(key, facts);
        facts
    }

    fn style_facts(&mut self, id: Piece, state: &mut FragmentState) -> u16 {
        if let Some(facts) = state.style_facts(id) {
            return facts;
        }
        let facts = self.lookup_style_facts(id, state);
        state.set_style_facts(id, facts);
        facts
    }

    /// Compute style facts without recording a per-fragment slot for a culled fragment.
    fn peek_style_facts(&mut self, id: Piece, state: &mut FragmentState) -> u16 {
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

    fn pseudo_origin_for(&mut self, id: Piece, state: &mut FragmentState) -> Option<NodeId> {
        if let Some(cached) = state.pseudo_origin(id) {
            return cached;
        }
        self.style_facts(id, state);
        state.pseudo_origin(id).flatten()
    }

    fn resolve_legacy_clip(
        &mut self,
        id: Piece,
        origin: PhysicalPoint,
        state: &mut FragmentState,
    ) -> Option<PhysicalRect> {
        if self.style_facts(id, state) & FACT_ABS_CLIP == 0 {
            return None;
        }
        let clip = self.styles?.with_style(self.view, id, |cv| {
            let ClipRectOrAuto::Rect(rect) = &cv.get_effects().clip else {
                return None;
            };
            let resolve = |component: &LengthOrAuto, fallback: f32| match component {
                LengthOrAuto::Auto => fallback,
                LengthOrAuto::LengthPercentage(length) => length.px(),
            };
            let Rounded(border) = self.view.border_box(id)?;
            let width = border.width;
            let height = border.height;
            let left = resolve(&rect.left, 0.0);
            let top = resolve(&rect.top, 0.0);
            let right = resolve(&rect.right, width).max(left);
            let bottom = resolve(&rect.bottom, height).max(top);
            Some(PhysicalRect {
                x: origin.x + left,
                y: origin.y + top,
                width: right - left,
                height: bottom - top,
            })
        });
        clip.flatten()
    }

    fn legacy_clip_for(
        &mut self,
        id: Piece,
        origin: PhysicalPoint,
        scratch: &mut PlanScratch,
    ) -> Option<PhysicalRect> {
        if !self.view.is_positioned(id) {
            return None;
        }
        match scratch.state.legacy_clip_state(id) {
            LEGACY_PRESENT => return scratch.state.legacy_clip_rect(id),
            LEGACY_ABSENT => return None,
            _ => {}
        }
        let rect = self.resolve_legacy_clip(id, origin, &mut scratch.state);
        scratch.state.set_legacy_clip(id, rect);
        rect
    }

    fn clip_axes_from_facts(&self, id: Piece, facts: u16) -> (bool, bool) {
        if !self.view.clips_overflow(id) {
            return (false, false);
        }
        if facts & FACT_STYLE_PRESENT == 0 {
            return (true, true);
        }
        let clip_x = facts & FACT_CLIPS_X != 0;
        let clip_y = facts & FACT_CLIPS_Y != 0;
        if !clip_x && !clip_y {
            (true, true)
        } else {
            (clip_x, clip_y)
        }
    }

    fn overflow_clip_axes(&mut self, id: Piece, state: &mut FragmentState) -> (bool, bool) {
        if !self.view.clips_overflow(id) {
            return (false, false);
        }
        let facts = self.style_facts(id, state);
        self.clip_axes_from_facts(id, facts)
    }

    fn clips_both_axes(&mut self, id: Piece, state: &mut FragmentState) -> bool {
        let (clip_x, clip_y) = self.overflow_clip_axes(id, state);
        clip_x && clip_y
    }

    fn clips_both_axes_peek(&mut self, id: Piece, state: &mut FragmentState) -> bool {
        if !self.view.clips_overflow(id) {
            return false;
        }
        let facts = self.peek_style_facts(id, state);
        let (clip_x, clip_y) = self.clip_axes_from_facts(id, facts);
        clip_x && clip_y
    }

    fn clip_info_for(
        &mut self,
        id: Piece,
        origin: PhysicalPoint,
        scratch: &mut PlanScratch,
    ) -> ClipInfo {
        if let Some(info) = scratch.state.clip_info(id) {
            return info;
        }
        let Some(padding_rect) = absolute_padding_rect(self.view, id, origin) else {
            let info = ClipInfo {
                rect: PhysicalRect::default(),
                radii: (self.clip_radii)(id),
            };
            scratch.state.set_clip_info(id, info);
            return info;
        };
        let overflow = if self.view.clips_overflow(id) {
            let rect = open_unclipped_axes(
                padding_rect,
                self.overflow_clip_axes(id, &mut scratch.state),
            );
            Some(ClipInfo {
                rect,
                radii: (self.clip_radii)(id),
            })
        } else {
            None
        };
        let legacy = self
            .legacy_clip_for(id, origin, scratch)
            .map(legacy_clip_info);
        let info = match (overflow, legacy) {
            (Some(overflow), Some(legacy)) => overflow.intersect(legacy),
            (Some(overflow), None) => overflow,
            (None, Some(legacy)) => legacy,
            (None, None) => ClipInfo {
                rect: padding_rect,
                radii: (self.clip_radii)(id),
            },
        };
        scratch.state.set_clip_info(id, info);
        info
    }

    fn foreground_clip(
        &mut self,
        clip: Option<ClipInfo>,
        id: Piece,
        origin: PhysicalPoint,
        scratch: &mut PlanScratch,
    ) -> Option<ClipInfo> {
        if self.view.border_box(id).is_none() {
            return clip;
        }
        let clips_overflow = self.view.clips_overflow(id);
        let legacy = self.legacy_clip_for(id, origin, scratch);
        if !clips_overflow && legacy.is_none() {
            return clip;
        }
        let own = self.clip_info_for(id, origin, scratch);
        Some(match clip {
            Some(outer) => outer.intersect(own),
            None => own,
        })
    }

    fn has_lines(&self, id: Piece) -> bool {
        self.view.has_lines(id)
    }

    fn emit_context(
        &mut self,
        id: Piece,
        origin: PhysicalPoint,
        clip: Option<ClipInfo>,
        root_phase: PaintPhase,
        plan: &mut StackingPlan,
        scratch: &mut PlanScratch,
    ) {
        let Some(facts) = self.view.facts(id) else {
            return;
        };
        let (in_fixed, transformed) = scratch
            .state
            .flags(id)
            .unwrap_or((facts.is_fixed_position, facts.transform.is_some()));
        let legacy_clip = self.legacy_clip_for(id, origin, scratch);
        if legacy_clip.is_some_and(rect_is_empty) {
            plan.culled_count += 1;
            return;
        }
        let entry_clip = with_legacy_clip(clip, legacy_clip);
        let visible = self.is_visible(id, facts, origin, transformed, &mut scratch.state);
        let z_index = self.view.z_index(id).unwrap_or(0);
        let outline_base = scratch.outline_entries.len();
        if visible {
            let entry = PaintEntry {
                piece: id,
                abs_origin: origin,
                clip_rect: entry_clip.map(|info| info.rect),
                clip_radii: entry_clip.map_or([CornerRadius::ZERO; 4], |info| info.radii),
                phase: root_phase,
                z_index,
                transformed,
            };
            self.push_paint_entry(plan, entry, scratch);
            self.schedule_outline(&entry, scratch);
        } else {
            plan.culled_count += 1;
            if self.clips_both_axes(id, &mut scratch.state) {
                return;
            }
        }
        let mut buckets = scratch.take_buckets();
        let skips_contents = facts.skips_contents;
        if !skips_contents && self.view.has_lines(id) {
            let fg_clip = self.foreground_clip(entry_clip, id, origin, scratch);
            buckets.foreground.push(ContextItem {
                id,
                origin,
                clip: fg_clip,
                z_index,
                phase: PaintPhase::ForegroundAndLines,
                is_stacking_context: false,
                pseudo_group: NO_PSEUDO_GROUP,
                visible: true,
                transformed,
            });
        }
        if let Some(first) = facts.first_child.filter(|_| !skips_contents) {
            let clips_overflow = facts.clips_overflow;
            let clip_ancestor = if clips_overflow {
                Some(id)
            } else {
                scratch.state.clip_parent(id)
            };
            let parent_clip =
                self.children_clip(id, clips_overflow, origin, clip, legacy_clip, scratch);
            let parent_scroll = self.child_scroll_offset(id, clips_overflow);
            let parent_is_flex_or_grid = self.is_flex_or_grid(id, &mut scratch.state);
            let template = PendingFragment {
                id: first,
                parent_id: id,
                parent_is_flex_or_grid,
                parent_origin: origin,
                parent_scroll,
                parent_clip,
                clip_ancestor,
                ancestor_in_fixed: in_fixed,
                ancestor_transformed: transformed,
                group: None,
                siblings_pushed: false,
            };
            scratch.pending.clear();
            self.push_children(plan, scratch, id, origin, template);
            self.collect_scope(&mut buckets, plan, scratch);
        }
        self.emit_buckets(buckets, plan, scratch, outline_base);
        self.flush_outlines(plan, scratch, outline_base);
    }

    fn push_children(
        &mut self,
        plan: &mut StackingPlan,
        scratch: &mut PlanScratch,
        parent_id: Piece,
        parent_origin: PhysicalPoint,
        template: PendingFragment,
    ) {
        let Some(first) = self
            .view
            .facts(parent_id)
            .and_then(|facts| facts.first_child)
        else {
            return;
        };
        // Spans are relative to the parent's layout y; its scroll shifts the painted children.
        let top =
            self.viewport_clip.y - parent_origin.y + template.parent_scroll.y - CHILD_BAND_SLACK;
        let bottom = top + self.viewport_clip.height + CHILD_BAND_SLACK * 2.0;
        let empty_box = self.empty_column_box(parent_id, first);
        let index = self.cache.as_mut().and_then(|cache| cache.index.take());
        if let Some(index) = index {
            let visited = if let Some(parent) = index.parents.get(&parent_id) {
                parent.visit_rev(top, bottom, |id| {
                    self.queue_child(template, id, plan, scratch);
                });
                true
            } else {
                false
            };
            if let Some(cache) = self.cache.as_mut() {
                cache.index = Some(index);
            }
            if visited {
                return;
            }
        }
        if let Some(index) = self.view.child_spans(parent_id) {
            let view = self.view;
            index.visit_rev(top, bottom, |id| {
                let piece = view.piece(id);
                if empty_box.is_none_or(|empty| view.box_id(piece) != Some(empty)) {
                    self.queue_child(template, piece, plan, scratch);
                }
            });
            return;
        }
        let mut item = template;
        item.id = first;
        item.siblings_pushed = false;
        scratch.pending.push(item);
    }

    /// The box of a column fragment that paints nothing, decided once for the whole box.
    fn empty_column_box(&self, parent: Piece, first: Piece) -> Option<BoxId> {
        self.view.column_info(parent)?;
        let facts = self.view.facts(first)?;
        if facts.is_stacking_context
            || facts.is_positioned
            || facts.is_float
            || facts.clips_overflow
            || facts.transform.is_some()
            || facts.skips_contents
            || facts.first_child.is_some()
            || self.view.has_lines(first)
            || self.view.field_text(first).is_some()
            || self.view.content_image_url(first).is_some()
        {
            return None;
        }
        let node = self.view.node(first)?;
        let styles = self.styles?;
        let links = styles.doc.links(node);
        if styles.doc.element(node)?.replaced().is_some()
            || styles.doc.default_form_control_state(node).is_some()
            || links.and_then(|l| l.first_child()).is_some()
        {
            return None;
        }
        let plain = styles.with_style(self.view, first, |cv| {
            let border = style_extract::computed_border_widths(cv);
            let spec =
                style_extract::extract_effect_spec_with_border_rect(cv, styles.doc, facts.border);
            let bits = compute_style_facts(cv, false, false);
            let ok = [
                !style_extract::has_background(cv) && bits & FACT_REACHES_OUT == 0,
                style_extract::extract_column_rule(cv).is_none(),
                !border_image::has_border_image_source(cv) && !effects_replaced::has_mask_image(cv),
                border.top + border.right + border.bottom + border.left <= 0.0,
                spec.clip_path.is_none() && spec.backdrop_filters.is_empty(),
                spec.opacity >= 1.0,
                spec.blend_mode == crate::BlendModeKind::Normal && !spec.isolation,
                spec.border_radii.iter().all(|r| *r <= 0.0),
                matches!(*cv.get_box().get_display(), Display::Block),
            ];
            ok.iter().all(|v| *v)
        });
        let box_id = self.view.box_id(first)?;
        (plain == Some(true)).then_some(box_id)
    }

    fn queue_child(
        &mut self,
        template: PendingFragment,
        id: Piece,
        plan: &mut StackingPlan,
        scratch: &mut PlanScratch,
    ) {
        let Some(facts) = self.view.facts(id) else {
            return;
        };
        if self.pre_cull_child(&template, id, facts, scratch) {
            plan.culled_count += 1;
            return;
        }
        let mut item = template;
        item.id = id;
        item.siblings_pushed = true;
        scratch.pending.push(item);
    }

    /// The early cull of collect_scope, applied before the fragment enters the pending stack.
    fn pre_cull_child(
        &mut self,
        pending: &PendingFragment,
        child: Piece,
        facts: PieceFacts,
        scratch: &mut PlanScratch,
    ) -> bool {
        if facts.is_stacking_context {
            return false;
        }
        let (origin, _, own_transformed) = self.child_state(pending, child, facts);
        let transformed = pending.ancestor_transformed || own_transformed;
        let visible = transformed
            || match self.visible_rect(child, facts, origin) {
                Some(rect) => {
                    self.rect_may_paint(child, facts, rect, rect)
                        || self.peek_style_facts(child, &mut scratch.state) & FACT_REACHES_OUT != 0
                }
                None => false,
            };
        let has_children = !facts.skips_contents && facts.first_child.is_some();
        if !visible && (!has_children || self.clips_both_axes_peek(child, &mut scratch.state)) {
            return true;
        }
        let legacy_clip = self.legacy_clip_for(child, origin, scratch);
        legacy_clip.is_some_and(rect_is_empty)
    }

    fn collect_scope(
        &mut self,
        main: &mut ContextBuckets,
        plan: &mut StackingPlan,
        scratch: &mut PlanScratch,
    ) {
        while let Some(pending) = scratch.pending.pop() {
            let child = pending.id;
            let Some(facts) = self.view.facts(child) else {
                continue;
            };
            if !pending.siblings_pushed {
                if let Some(sibling) = facts.next_sibling {
                    scratch.pending.push(PendingFragment {
                        id: sibling,
                        parent_id: pending.parent_id,
                        parent_is_flex_or_grid: pending.parent_is_flex_or_grid,
                        parent_origin: pending.parent_origin,
                        parent_scroll: pending.parent_scroll,
                        parent_clip: pending.parent_clip,
                        clip_ancestor: pending.clip_ancestor,
                        ancestor_in_fixed: pending.ancestor_in_fixed,
                        ancestor_transformed: pending.ancestor_transformed,
                        group: pending.group,
                        siblings_pushed: false,
                    });
                }
            }
            let (origin, clip, own_transformed) = self.child_state(&pending, child, facts);
            let transformed = pending.ancestor_transformed || own_transformed;
            let in_fixed = pending.ancestor_in_fixed || facts.is_fixed_position;
            let skips_contents = facts.skips_contents;
            let has_children = !skips_contents && facts.first_child.is_some();
            if facts.is_stacking_context {
                let legacy_clip = self.legacy_clip_for(child, origin, scratch);
                if legacy_clip.is_some_and(rect_is_empty) {
                    plan.culled_count += 1;
                    continue;
                }
                self.record_fragment(
                    child,
                    origin,
                    pending.clip_ancestor,
                    in_fixed,
                    transformed,
                    scratch,
                );
                let clip = with_legacy_clip(clip, legacy_clip);
                let z_index = self.view.z_index(child);
                let z = z_index.unwrap_or(0);
                let phase = if facts.is_positioned || z_index.is_some() {
                    PaintPhase::Positioned
                } else {
                    PaintPhase::BackgroundAndBorders
                };
                let item = ContextItem {
                    id: child,
                    origin,
                    clip,
                    z_index: z,
                    phase,
                    is_stacking_context: true,
                    pseudo_group: NO_PSEUDO_GROUP,
                    visible: true,
                    transformed,
                };
                push_stacking_item(main, z, item);
                continue;
            }
            let visible = self.is_visible(child, facts, origin, transformed, &mut scratch.state);
            if !visible {
                if !has_children || self.clips_both_axes(child, &mut scratch.state) {
                    plan.culled_count += 1;
                    continue;
                }
            }
            let legacy_clip = self.legacy_clip_for(child, origin, scratch);
            if legacy_clip.is_some_and(rect_is_empty) {
                plan.culled_count += 1;
                continue;
            }
            self.record_fragment(
                child,
                origin,
                pending.clip_ancestor,
                in_fixed,
                transformed,
                scratch,
            );
            let clip = with_legacy_clip(clip, legacy_clip);
            if !visible {
                plan.culled_count += 1;
            }
            let clips_overflow = facts.clips_overflow;
            let child_clip_ancestor = if clips_overflow {
                Some(child)
            } else {
                pending.clip_ancestor
            };
            if facts.is_positioned || facts.is_float {
                self.collect_pseudo_child(
                    child,
                    origin,
                    clip,
                    legacy_clip,
                    visible,
                    in_fixed,
                    transformed,
                    pending.group,
                    child_clip_ancestor,
                    main,
                    plan,
                    scratch,
                );
                continue;
            }
            let parent_is_flex_or_grid = pending.parent_is_flex_or_grid;
            let inline_like = facts.is_inline_level || parent_is_flex_or_grid;
            let atomic = inline_like
                && (parent_is_flex_or_grid
                    || self.style_facts(child, &mut scratch.state) & FACT_ATOMIC_INLINE != 0);
            let background = ContextItem {
                id: child,
                origin,
                clip,
                z_index: 0,
                phase: PaintPhase::BackgroundAndBorders,
                is_stacking_context: false,
                pseudo_group: NO_PSEUDO_GROUP,
                visible,
                transformed,
            };
            let lines = if visible && !skips_contents && self.view.has_lines(child) {
                let fg_clip = self.foreground_clip(clip, child, origin, scratch);
                Some(ContextItem {
                    id: child,
                    origin,
                    clip: fg_clip,
                    z_index: 0,
                    phase: PaintPhase::ForegroundAndLines,
                    is_stacking_context: false,
                    pseudo_group: NO_PSEUDO_GROUP,
                    visible: true,
                    transformed,
                })
            } else {
                None
            };
            let child_group = if atomic && (visible || has_children) {
                let needs_group = has_children || lines.is_some();
                let group_index = needs_group.then(|| scratch.alloc_group());
                if visible || group_index.is_some() {
                    let mut item = background;
                    if let Some(index) = group_index {
                        item.pseudo_group = index as u32;
                    }
                    let bucket = scratch.group_bucket(pending.group, main);
                    bucket.foreground.push(item);
                }
                if let (Some(index), Some(lines)) = (group_index, lines) {
                    if let Some(bucket) = scratch.groups.get_mut(index) {
                        bucket.foreground.push(lines);
                    }
                }
                group_index.or(pending.group)
            } else {
                if visible {
                    self.push_local_item(
                        main,
                        scratch,
                        pending.group,
                        facts.is_inline_level,
                        background,
                        lines,
                    );
                }
                pending.group
            };
            if let Some(first_child) = facts.first_child.filter(|_| !skips_contents) {
                let child_clip =
                    self.children_clip(child, clips_overflow, origin, clip, legacy_clip, scratch);
                let child_scroll = self.child_scroll_offset(child, clips_overflow);
                let child_is_flex_or_grid = self.is_flex_or_grid(child, &mut scratch.state);
                let template = PendingFragment {
                    id: first_child,
                    parent_id: child,
                    parent_is_flex_or_grid: child_is_flex_or_grid,
                    parent_origin: origin,
                    parent_scroll: child_scroll,
                    parent_clip: child_clip,
                    clip_ancestor: child_clip_ancestor,
                    ancestor_in_fixed: in_fixed,
                    ancestor_transformed: transformed,
                    group: child_group,
                    siblings_pushed: false,
                };
                self.push_children(plan, scratch, child, origin, template);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn collect_pseudo_child(
        &mut self,
        id: Piece,
        origin: PhysicalPoint,
        clip: Option<ClipInfo>,
        legacy_clip: Option<PhysicalRect>,
        visible: bool,
        in_fixed: bool,
        transformed: bool,
        parent_group: Option<usize>,
        clip_ancestor: Option<Piece>,
        main: &mut ContextBuckets,
        plan: &mut StackingPlan,
        scratch: &mut PlanScratch,
    ) {
        let skips_contents = self.view.skips_contents(id);
        let has_children = !skips_contents && self.view.has_children(id);
        let needs_group = has_children || (visible && !skips_contents && self.has_lines(id));
        let group_index = if needs_group {
            Some(scratch.alloc_group())
        } else {
            None
        };
        let positioned = self.view.is_positioned(id);
        if visible || group_index.is_some() {
            let phase = if positioned {
                PaintPhase::Positioned
            } else {
                PaintPhase::Floats
            };
            let item = ContextItem {
                id,
                origin,
                clip,
                z_index: 0,
                phase,
                is_stacking_context: false,
                pseudo_group: group_index.map_or(NO_PSEUDO_GROUP, |index| index as u32),
                visible,
                transformed,
            };
            if positioned {
                main.zero.push(item);
            } else if let Some(group) = parent_group {
                if let Some(bucket) = scratch.groups.get_mut(group) {
                    bucket.floats.push(item);
                }
            } else {
                main.floats.push(item);
            }
        }
        let Some(group_index) = group_index else {
            return;
        };
        if visible && !skips_contents && self.has_lines(id) {
            let fg_clip = self.foreground_clip(clip, id, origin, scratch);
            if let Some(bucket) = scratch.groups.get_mut(group_index) {
                bucket.foreground.push(ContextItem {
                    id,
                    origin,
                    clip: fg_clip,
                    z_index: 0,
                    phase: PaintPhase::ForegroundAndLines,
                    is_stacking_context: false,
                    pseudo_group: NO_PSEUDO_GROUP,
                    visible: true,
                    transformed,
                });
            }
        }
        if let Some(first_child) = self.view.children(id).next().filter(|_| !skips_contents) {
            let clips_overflow = self.view.clips_overflow(id);
            let child_clip =
                self.children_clip(id, clips_overflow, origin, clip, legacy_clip, scratch);
            let child_scroll = self.child_scroll_offset(id, clips_overflow);
            let child_is_flex_or_grid = self.is_flex_or_grid(id, &mut scratch.state);
            let template = PendingFragment {
                id: first_child,
                parent_id: id,
                parent_is_flex_or_grid: child_is_flex_or_grid,
                parent_origin: origin,
                parent_scroll: child_scroll,
                parent_clip: child_clip,
                clip_ancestor,
                ancestor_in_fixed: in_fixed,
                ancestor_transformed: transformed,
                group: Some(group_index),
                siblings_pushed: false,
            };
            self.push_children(plan, scratch, id, origin, template);
        }
    }

    fn children_clip(
        &mut self,
        id: Piece,
        clips_overflow: bool,
        origin: PhysicalPoint,
        clip: Option<ClipInfo>,
        legacy_clip: Option<PhysicalRect>,
        scratch: &mut PlanScratch,
    ) -> Option<ClipInfo> {
        if !clips_overflow && legacy_clip.is_none() {
            return clip;
        }
        let own = self.clip_info_for(id, origin, scratch);
        Some(match clip {
            Some(outer) => outer.intersect(own),
            None => own,
        })
    }

    fn child_scroll_offset(&self, parent_id: Piece, clips_overflow: bool) -> PhysicalPoint {
        if clips_overflow && parent_id != self.root {
            self.view.scroll_offset_in(self.scroll, parent_id)
        } else {
            PhysicalPoint::default()
        }
    }

    fn push_local_item(
        &self,
        main: &mut ContextBuckets,
        scratch: &mut PlanScratch,
        group: Option<usize>,
        inline_level: bool,
        background: ContextItem,
        lines: Option<ContextItem>,
    ) {
        let bucket = scratch.group_bucket(group, main);
        if inline_level {
            bucket.foreground.push(background);
        } else {
            bucket.blocks.push(background);
        }
        if let Some(lines) = lines {
            bucket.foreground.push(lines);
        }
    }

    fn emit_buckets(
        &mut self,
        mut buckets: ContextBuckets,
        plan: &mut StackingPlan,
        scratch: &mut PlanScratch,
        outline_base: usize,
    ) {
        sort_z_index(&mut buckets.negative, &mut scratch.z_sort);
        self.emit_items(&mut buckets.negative, plan, scratch, outline_base);
        self.emit_items(&mut buckets.blocks, plan, scratch, outline_base);
        self.emit_items(&mut buckets.floats, plan, scratch, outline_base);
        self.emit_items(&mut buckets.foreground, plan, scratch, outline_base);
        self.emit_items(&mut buckets.zero, plan, scratch, outline_base);
        sort_z_index(&mut buckets.positive, &mut scratch.z_sort);
        self.emit_items(&mut buckets.positive, plan, scratch, outline_base);
        scratch.return_buckets(buckets);
    }

    fn emit_items(
        &mut self,
        items: &mut Vec<ContextItem>,
        plan: &mut StackingPlan,
        scratch: &mut PlanScratch,
        outline_base: usize,
    ) {
        for item in items.iter().copied() {
            if item.is_stacking_context {
                self.emit_context(item.id, item.origin, item.clip, item.phase, plan, scratch);
            } else if item.pseudo_group != NO_PSEUDO_GROUP {
                self.emit_pseudo_context(item, plan, scratch, outline_base);
            } else {
                let entry = entry_from_item(item);
                self.push_paint_entry(plan, entry, scratch);
                self.schedule_outline(&entry, scratch);
            }
        }
        items.clear();
    }

    fn emit_pseudo_context(
        &mut self,
        item: ContextItem,
        plan: &mut StackingPlan,
        scratch: &mut PlanScratch,
        outline_base: usize,
    ) {
        if item.visible {
            let entry = entry_from_item(item);
            self.push_paint_entry(plan, entry, scratch);
            self.schedule_outline(&entry, scratch);
        }
        let group_index = item.pseudo_group as usize;
        let mut group = scratch.take_group(group_index);
        self.emit_items(&mut group.blocks, plan, scratch, outline_base);
        self.emit_items(&mut group.floats, plan, scratch, outline_base);
        self.emit_items(&mut group.foreground, plan, scratch, outline_base);
        scratch.return_group(group_index, group);
    }

    fn push_paint_entry(
        &mut self,
        plan: &mut StackingPlan,
        entry: PaintEntry,
        scratch: &mut PlanScratch,
    ) {
        let id = entry.piece;
        let head = self.frame_head(id, scratch);
        let extra_clip =
            entry.phase == PaintPhase::ForegroundAndLines && self.view.clips_overflow(id);
        self.push_paint_entry_with_head(plan, entry, head, extra_clip, scratch);
    }

    fn push_paint_entry_with_head(
        &mut self,
        plan: &mut StackingPlan,
        entry: PaintEntry,
        head: Option<u32>,
        extra_clip: bool,
        scratch: &mut PlanScratch,
    ) {
        let id = entry.piece;
        scratch.state.materialize(head, &mut scratch.frames_scratch);
        let desired_len = scratch.frames_scratch.len() + usize::from(extra_clip);
        let common = self.common_frame_prefix(&scratch.frames_scratch, id, extra_clip, desired_len);
        while self.active_frames.len() > common {
            let Some(frame) = self.active_frames.pop() else {
                break;
            };
            self.emit_end_marker(plan, frame);
        }
        for index in common..desired_len {
            let frame = scratch
                .frames_scratch
                .get(index)
                .copied()
                .unwrap_or(FrameSpec::Clip(id));
            self.emit_begin_marker(plan, frame, scratch);
            self.active_frames.push(frame);
        }
        plan.entries.push(entry);
    }

    fn is_flex_or_grid(&mut self, id: Piece, state: &mut FragmentState) -> bool {
        self.style_facts(id, state) & FACT_FLEX_OR_GRID != 0
    }

    fn visible_rect(
        &self,
        id: Piece,
        facts: PieceFacts,
        origin: PhysicalPoint,
    ) -> Option<PhysicalRect> {
        let ink = self.view.ink_overflow(id)?;
        let rect = ink_rect(ink, facts.border, origin);
        if rects_intersect(rect, self.viewport_clip) || !self.has_lines(id) {
            return Some(rect);
        }
        Some(ink_rect(self.line_ink(id, ink), facts.border, origin))
    }

    /// The ink of a piece's lines: a long nowrap line paints past the box that holds it.
    fn line_ink(&self, id: Piece, ink: PhysicalRect) -> PhysicalRect {
        let mut union = ink;
        for (line, items) in self.view.lines_with_items(id) {
            union = union_rect(union, line.rect);
            for item in items {
                let LineItem::TextRun {
                    x,
                    y,
                    width,
                    is_vertical,
                    ..
                } = item
                else {
                    continue;
                };
                union = union_rect(union, run_rect(line.rect, *x, *y, *width, *is_vertical));
            }
        }
        union
    }

    /// A zero-area box paints nothing unless it reaches out or owns painted content.
    fn rect_may_paint(
        &self,
        id: Piece,
        facts: PieceFacts,
        rect: PhysicalRect,
        bounds: PhysicalRect,
    ) -> bool {
        if !rects_intersect(bounds, self.viewport_clip) {
            return false;
        }
        rect.width > 0.0 && rect.height > 0.0
            || facts.skips_contents
            || facts.first_child.is_some()
            || self.has_lines(id)
    }

    fn is_visible(
        &mut self,
        id: Piece,
        facts: PieceFacts,
        origin: PhysicalPoint,
        transformed: bool,
        state: &mut FragmentState,
    ) -> bool {
        let Some(rect) = self.visible_rect(id, facts, origin) else {
            return transformed;
        };
        if transformed {
            return true;
        }
        self.rect_may_paint(id, facts, rect, rect)
            || self.style_facts(id, state) & FACT_REACHES_OUT != 0
    }

    fn has_outline(&mut self, id: Piece, state: &mut FragmentState) -> bool {
        self.style_facts(id, state) & FACT_HAS_OUTLINE != 0
    }

    fn has_clip_path(&self, id: Piece) -> bool {
        use style::values::computed::basic_shape::ClipPath;
        self.styles
            .and_then(|styles| {
                styles.with_style(self.view, id, |cv| {
                    !matches!(cv.get_svg().clip_path, ClipPath::None)
                })
            })
            .unwrap_or(false)
    }

    fn schedule_outline(&mut self, entry: &PaintEntry, scratch: &mut PlanScratch) {
        if entry.phase == PaintPhase::ForegroundAndLines {
            return;
        }
        let id = entry.piece;
        if self.view.border_box(id).is_none() {
            return;
        }
        if !self.has_outline(id, &mut scratch.state) {
            return;
        }
        let mut outline = *entry;
        outline.phase = PaintPhase::Outline;
        let head = self.frame_head(id, scratch);
        let base_head = if self.has_clip_path(id) {
            scratch.state.head_without_own_effect(head, id)
        } else {
            head
        };
        scratch.outline_entries.push(ScheduledOutline {
            entry: outline,
            base_head,
        });
    }

    fn flush_outlines(&mut self, plan: &mut StackingPlan, scratch: &mut PlanScratch, base: usize) {
        if base > scratch.outline_entries.len() {
            return;
        }
        let end = scratch.outline_entries.len();
        let mut index = base;
        while index < end {
            let outline = scratch.outline_entries[index];
            self.push_paint_entry_with_head(plan, outline.entry, outline.base_head, false, scratch);
            index += 1;
        }
        scratch.outline_entries.truncate(base);
    }

    fn inline_decoration_bounds(
        &self,
        piece: Piece,
        origin: PhysicalPoint,
        node: NodeId,
    ) -> Option<PhysicalRect> {
        let mut bounds: Option<PhysicalRect> = None;
        for line in self.view.lines(piece) {
            for item in line.items() {
                let ViewItem::Decoration {
                    node: Some(id),
                    rect: local,
                    margin_offset_x,
                    ..
                } = item
                else {
                    continue;
                };
                if id != node {
                    continue;
                }
                let segment = PhysicalRect {
                    x: origin.x + local.x + margin_offset_x,
                    y: origin.y + local.y,
                    width: local.width,
                    height: local.height,
                };
                bounds = Some(match bounds {
                    Some(existing) => union_rect(existing, segment),
                    None => segment,
                });
            }
        }
        bounds
    }

    fn common_frame_prefix(
        &self,
        base: &[FrameSpec],
        id: Piece,
        extra_clip: bool,
        desired_len: usize,
    ) -> usize {
        let mut common = 0;
        while common < self.active_frames.len() && common < desired_len {
            let desired = match base.get(common) {
                Some(frame) => *frame,
                None if extra_clip => FrameSpec::Clip(id),
                None => break,
            };
            if self.active_frames.get(common) != Some(&desired) {
                break;
            }
            common += 1;
        }
        common
    }

    fn emit_begin_marker(
        &mut self,
        plan: &mut StackingPlan,
        frame: FrameSpec,
        scratch: &mut PlanScratch,
    ) {
        let entry_index = plan.entries.len() as u32;
        let kind = match frame {
            FrameSpec::Effect(fragment_id) => {
                let abs_origin = self.origin_for(fragment_id, scratch);
                ScopeMarkerKind::BeginEffectScope {
                    piece: fragment_id,
                    abs_origin,
                    node_id: None,
                    border_rect: None,
                }
            }
            FrameSpec::DomEffect {
                fragment,
                node,
                fallback,
            } => {
                let abs_origin = self.origin_for(fragment, scratch);
                let border_rect = self
                    .inline_decoration_bounds(fragment, abs_origin, node)
                    .or_else(|| {
                        let fallback_origin = self.origin_for(fallback, scratch);
                        self.view
                            .border_box(fallback)
                            .map(|Rounded(border)| PhysicalRect {
                                x: fallback_origin.x,
                                y: fallback_origin.y,
                                width: border.width,
                                height: border.height,
                            })
                    })
                    .map(PhysicalRect::pixel_snapped);
                ScopeMarkerKind::BeginEffectScope {
                    piece: fragment,
                    abs_origin,
                    node_id: Some(node),
                    border_rect,
                }
            }
            FrameSpec::Clip(fragment_id) => {
                let origin = self.origin_for(fragment_id, scratch);
                let info = self.clip_info_for(fragment_id, origin, scratch);
                ScopeMarkerKind::BeginClip {
                    piece: fragment_id,
                    rect: info.rect,
                    radii: info.radii,
                }
            }
            FrameSpec::LegacyClip(fragment_id) => {
                let origin = self.origin_for(fragment_id, scratch);
                let legacy = self.legacy_clip_for(fragment_id, origin, scratch);
                let rect = match legacy {
                    Some(rect) => rect,
                    None => self.clip_info_for(fragment_id, origin, scratch).rect,
                };
                ScopeMarkerKind::BeginClip {
                    piece: fragment_id,
                    rect,
                    radii: [CornerRadius::ZERO; 4],
                }
            }
        };
        plan.scope_markers.push(ScopeMarker { entry_index, kind });
    }

    fn emit_end_marker(&mut self, plan: &mut StackingPlan, frame: FrameSpec) {
        let entry_index = plan.entries.len() as u32;
        let kind = match frame {
            FrameSpec::Effect(fragment_id)
            | FrameSpec::DomEffect {
                fragment: fragment_id,
                ..
            } => ScopeMarkerKind::EndEffectScope { piece: fragment_id },
            FrameSpec::Clip(fragment_id) | FrameSpec::LegacyClip(fragment_id) => {
                ScopeMarkerKind::EndClip { piece: fragment_id }
            }
        };
        plan.scope_markers.push(ScopeMarker { entry_index, kind });
    }

    fn finish_scopes(&mut self, plan: &mut StackingPlan) {
        while let Some(frame) = self.active_frames.pop() {
            self.emit_end_marker(plan, frame);
        }
    }

    fn child_state(
        &self,
        pending: &PendingFragment,
        child: Piece,
        facts: PieceFacts,
    ) -> (PhysicalPoint, Option<ClipInfo>, bool) {
        let sticky = if facts.is_sticky {
            self.view.sticky_offset(child, self.scroll)
        } else {
            PhysicalPoint::default()
        };
        let border = facts.border;
        let mut origin = PhysicalPoint {
            x: pending.parent_origin.x + border.x - pending.parent_scroll.x + sticky.x,
            y: pending.parent_origin.y + border.y - pending.parent_scroll.y + sticky.y,
        };
        if facts.is_fixed_position && pending.parent_id == self.root {
            origin.x += self.root_scroll.x;
            origin.y += self.root_scroll.y;
        }
        let transform = facts.transform;
        let origin = match transform {
            Some([a, b, c, d, _, _]) if [a, b, c, d] != [1.0, 0.0, 0.0, 1.0] => PhysicalPoint {
                x: snap_to_pixel(origin.x),
                y: snap_to_pixel(origin.y),
            },
            _ => origin,
        };
        (origin, pending.parent_clip, transform.is_some())
    }
}

fn entry_from_item(item: ContextItem) -> PaintEntry {
    PaintEntry {
        piece: item.id,
        abs_origin: item.origin,
        clip_rect: item.clip.map(|info| info.rect),
        clip_radii: item.clip.map_or([CornerRadius::ZERO; 4], |info| info.radii),
        phase: item.phase,
        z_index: item.z_index,
        transformed: item.transformed,
    }
}

fn push_stacking_item(buckets: &mut ContextBuckets, z_index: i32, item: ContextItem) {
    match z_index.cmp(&0) {
        Ordering::Less => buckets.negative.push(item),
        Ordering::Equal => buckets.zero.push(item),
        Ordering::Greater => buckets.positive.push(item),
    }
}

/// Buckets at least this long sort by an 8-bit LSD radix pass per byte that actually varies.
const RADIX_MIN_ITEMS: usize = 64;

/// Order a z-index bucket stably, so equal z-indexes keep their tree order in either path.
fn sort_z_index(items: &mut Vec<ContextItem>, buffer: &mut Vec<ContextItem>) {
    let len = items.len();
    if len < RADIX_MIN_ITEMS {
        items.sort_by_key(|item| item.z_index);
        return;
    }
    let key = |item: &ContextItem| (item.z_index as u32) ^ 0x8000_0000;
    let (mut any, mut all) = (0u32, !0u32);
    for item in items.iter() {
        let bits = key(item);
        any |= bits;
        all &= bits;
    }
    let varying = any ^ all;
    if varying == 0 {
        return;
    }
    buffer.clear();
    buffer.extend_from_slice(items);
    let mut counts = [0u32; 256];
    for shift in (0..u32::BITS).step_by(8) {
        if (varying >> shift) & 0xff == 0 {
            continue;
        }
        counts.fill(0);
        for item in items.iter() {
            counts[((key(item) >> shift) & 0xff) as usize] += 1;
        }
        let mut total = 0u32;
        for count in counts.iter_mut() {
            let bucket = *count;
            *count = total;
            total += bucket;
        }
        for item in items.iter() {
            let byte = ((key(item) >> shift) & 0xff) as usize;
            let slot = counts[byte] as usize;
            counts[byte] += 1;
            if let Some(out) = buffer.get_mut(slot) {
                *out = *item;
            }
        }
        // Each pass writes into `buffer` and swaps, so the sorted data stays in `items`.
        std::mem::swap(items, buffer);
    }
    buffer.clear();
}

fn sticky_offset_for(view: LayoutView, id: Piece, scroll: &ScrollState) -> PhysicalPoint {
    if view.is_sticky(id) {
        view.sticky_offset(id, scroll)
    } else {
        PhysicalPoint::default()
    }
}

fn inline_ancestor_has_effects(doc: &Document, node: NodeId) -> bool {
    use style::values::computed::basic_shape::ClipPath;
    use style::values::computed::{Blend, Isolation};
    doc.with_computed_style(node, |cv| {
        let effects = cv.get_effects();
        effects.opacity < 1.0
            || !effects.filter.0.is_empty()
            || !effects.backdrop_filter.0.is_empty()
            || effects.mix_blend_mode != Blend::Normal
            || matches!(cv.get_box().isolation, Isolation::Isolate)
            || !matches!(cv.get_svg().clip_path, ClipPath::None)
    })
    .unwrap_or(false)
}

fn absolute_padding_rect(
    view: LayoutView,
    piece: Piece,
    origin: PhysicalPoint,
) -> Option<PhysicalRect> {
    let Rounded(border) = view.border_box(piece)?;
    let Rounded(padding) = view.padding_box(piece)?;
    Some(
        PhysicalRect {
            x: origin.x + padding.x - border.x,
            y: origin.y + padding.y - border.y,
            width: padding.width,
            height: padding.height,
        }
        .pixel_snapped(),
    )
}

fn rect_is_empty(rect: PhysicalRect) -> bool {
    rect.width <= 0.0 || rect.height <= 0.0
}

fn legacy_clip_info(rect: PhysicalRect) -> ClipInfo {
    ClipInfo {
        rect,
        radii: [CornerRadius::ZERO; 4],
    }
}

fn with_legacy_clip(clip: Option<ClipInfo>, legacy: Option<PhysicalRect>) -> Option<ClipInfo> {
    let Some(rect) = legacy else {
        return clip;
    };
    let legacy = legacy_clip_info(rect);
    Some(match clip {
        Some(outer) => outer.intersect(legacy),
        None => legacy,
    })
}

fn open_unclipped_axes(mut rect: PhysicalRect, axes: (bool, bool)) -> PhysicalRect {
    let (clip_x, clip_y) = axes;
    if !clip_x {
        rect.x -= UNCLIPPED_REACH;
        rect.width += UNCLIPPED_REACH * 2.0;
    }
    if !clip_y {
        rect.y -= UNCLIPPED_REACH;
        rect.height += UNCLIPPED_REACH * 2.0;
    }
    rect
}

/// A text run's rect in the line's fragment, along the axis it advances on.
fn run_rect(line: PhysicalRect, x: f32, y: f32, width: f32, vertical: bool) -> PhysicalRect {
    if vertical {
        PhysicalRect {
            x: line.x,
            y,
            width: line.width,
            height: width,
        }
    } else {
        PhysicalRect {
            x,
            y: line.y,
            width,
            height: line.height,
        }
    }
}

fn ink_rect(ink: PhysicalRect, border: PhysicalRect, origin: PhysicalPoint) -> PhysicalRect {
    if ink.width <= 0.0 || ink.height <= 0.0 {
        return PhysicalRect {
            x: origin.x,
            y: origin.y,
            width: border.width,
            height: border.height,
        };
    }
    let (dx, dy) = if ink == border {
        (0.0, 0.0)
    } else {
        (ink.x, ink.y)
    };
    PhysicalRect {
        x: origin.x + dx,
        y: origin.y + dy,
        width: ink.width,
        height: ink.height,
    }
}

/// Edge lanes `(x, y, x + width, y + height)` of one rect, or `None` on a NaN lane, where
/// wasm `min`/`max` propagates NaN and `f32::min`/`f32::max` ignore it.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline]
fn simd_rect_edges(rect: PhysicalRect) -> Option<v128> {
    use core::arch::wasm32::{f32x4_ne, f32x4_replace_lane, f32x4_splat, i32x4_bitmask};
    let lanes = f32x4_splat(rect.x);
    let lanes = f32x4_replace_lane::<1>(lanes, rect.y);
    let lanes = f32x4_replace_lane::<2>(lanes, rect.x + rect.width);
    let lanes = f32x4_replace_lane::<3>(lanes, rect.y + rect.height);
    (i32x4_bitmask(f32x4_ne(lanes, lanes)) == 0).then_some(lanes)
}

/// Rect from `lo` lanes 0,1 and `hi` lanes 2,3, or `None` when a size is NaN, as `f32::max`
/// would zero it where wasm `max` keeps the NaN.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline]
fn rect_from_edges(lo: v128, hi: v128) -> Option<PhysicalRect> {
    use core::arch::wasm32::{
        f32x4_extract_lane, f32x4_ne, f32x4_splat, f32x4_sub, i32x4_bitmask, i32x4_shuffle,
    };
    let edges = i32x4_shuffle::<0, 1, 6, 7>(lo, hi);
    let span = f32x4_sub(i32x4_shuffle::<2, 3, 0, 0>(edges, edges), edges);
    let sizes = f32x4_max(span, f32x4_splat(0.0));
    if i32x4_bitmask(f32x4_ne(sizes, sizes)) != 0 {
        return None;
    }
    let out = i32x4_shuffle::<0, 1, 4, 5>(edges, sizes);
    Some(PhysicalRect {
        x: f32x4_extract_lane::<0>(out),
        y: f32x4_extract_lane::<1>(out),
        width: f32x4_extract_lane::<2>(out),
        height: f32x4_extract_lane::<3>(out),
    })
}

fn union_rect(a: PhysicalRect, b: PhysicalRect) -> PhysicalRect {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    if let (Some(ea), Some(eb)) = (simd_rect_edges(a), simd_rect_edges(b)) {
        if let Some(rect) = rect_from_edges(f32x4_min(ea, eb), f32x4_max(ea, eb)) {
            return rect;
        }
    }
    let x0 = a.x.min(b.x);
    let y0 = a.y.min(b.y);
    let x1 = (a.x + a.width).max(b.x + b.width);
    let y1 = (a.y + a.height).max(b.y + b.height);
    PhysicalRect {
        x: x0,
        y: y0,
        width: (x1 - x0).max(0.0),
        height: (y1 - y0).max(0.0),
    }
}

pub(crate) fn intersect_rect(a: PhysicalRect, b: PhysicalRect) -> PhysicalRect {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    if let (Some(ea), Some(eb)) = (simd_rect_edges(a), simd_rect_edges(b)) {
        if let Some(rect) = rect_from_edges(f32x4_max(ea, eb), f32x4_min(ea, eb)) {
            return rect;
        }
    }
    let x0 = a.x.max(b.x);
    let y0 = a.y.max(b.y);
    let x1 = (a.x + a.width).min(b.x + b.width);
    let y1 = (a.y + a.height).min(b.y + b.height);
    PhysicalRect {
        x: x0,
        y: y0,
        width: (x1 - x0).max(0.0),
        height: (y1 - y0).max(0.0),
    }
}

/// Rect intersection test: four comparisons at once on wasm SIMD, with the scalar form for a
/// host build or a NaN lane, which compares false exactly as the scalar form does.
pub(crate) fn rects_intersect(a: PhysicalRect, b: PhysicalRect) -> bool {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    if let (Some(ea), Some(eb)) = (simd_rect_edges(a), simd_rect_edges(b)) {
        use core::arch::wasm32::{f32x4_gt, f32x4_lt, i32x4_bitmask, i32x4_shuffle, v128_and};
        let lo = i32x4_shuffle::<0, 1, 6, 7>(ea, eb);
        let hi = i32x4_shuffle::<2, 3, 4, 5>(ea, eb);
        let left = f32x4_lt(lo, i32x4_shuffle::<2, 3, 0, 1>(lo, lo));
        let above = f32x4_gt(hi, i32x4_shuffle::<2, 3, 0, 1>(hi, hi));
        return i32x4_bitmask(v128_and(left, above)) & 0b11 == 0b11;
    }
    a.x < b.x + b.width && a.x + a.width > b.x && a.y < b.y + b.height && a.y + a.height > b.y
}

#[cfg(test)]
mod tests {
    use super::{
        build_stacking_plan, build_stacking_plan_with_elliptical_radii, ClipInfo, PaintPhase,
        ScopeMarkerKind, StackingPlan,
    };
    use crate::borders_shadows::CornerRadius;
    use crate::box_styles::BoxStyles;
    use wave_dom::Document;
    use wave_layout::fragment::{Fragment, FragmentInit, FragmentTree};
    use wave_layout::geometry::PhysicalRect;
    use wave_layout::query::ScrollState;
    use wave_layout::{BoxId, FragmentId};
    use wave_text::TextContext;

    fn rect(x: f32, y: f32, width: f32, height: f32) -> PhysicalRect {
        PhysicalRect {
            x,
            y,
            width,
            height,
        }
    }

    fn fragment(border_rect: PhysicalRect) -> FragmentInit {
        FragmentInit::new(BoxId::from_index(0).expect("box id"), None, border_rect)
    }

    fn add(tree: &mut FragmentTree, r: PhysicalRect) -> FragmentId {
        tree.alloc_fragment(fragment(r))
    }

    fn edit(tree: &mut FragmentTree, id: FragmentId) -> &mut Fragment {
        tree.get_mut(id).expect("fragment")
    }

    fn child(tree: &mut FragmentTree, parent: FragmentId, r: PhysicalRect) -> FragmentId {
        let id = add(tree, r);
        tree.append_child(parent, id);
        id
    }

    fn stacking_child(
        tree: &mut FragmentTree,
        parent: FragmentId,
        r: PhysicalRect,
        z_index: i32,
    ) -> FragmentId {
        let id = child(tree, parent, r);
        tree.set_z_index(id, Some(z_index));
        edit(tree, id).set_stacking_context(true);
        edit(tree, id).set_positioned(true);
        id
    }

    fn viewport() -> PhysicalRect {
        rect(0.0, 0.0, 200.0, 200.0)
    }

    fn ids(plan: &StackingPlan) -> Vec<FragmentId> {
        plan.entries
            .iter()
            .map(|entry| FragmentId::from(entry.piece))
            .collect()
    }

    fn layout_html(html: &str) -> (Document, wave_layout::LayoutEngine) {
        let mut doc = Document::from_html(html);
        doc.resolve_styles();
        let mut text = TextContext::new();
        let mut layout = wave_layout::LayoutEngine::new();
        layout.layout_document(&doc, &mut text);
        (doc, layout)
    }

    #[test]
    fn appendix_e_order_visits_stacking_buckets_in_sequence() {
        let mut tree = FragmentTree::new();
        let root = add(&mut tree, rect(0.0, 0.0, 500.0, 500.0));
        tree.set_root(root);
        let negative = stacking_child(&mut tree, root, rect(10.0, 10.0, 20.0, 20.0), -2);
        let block = child(&mut tree, root, rect(0.0, 0.0, 50.0, 50.0));
        let float = child(&mut tree, root, rect(60.0, 0.0, 30.0, 30.0));
        edit(&mut tree, float).set_float(true);
        let positioned = child(&mut tree, root, rect(0.0, 80.0, 40.0, 40.0));
        edit(&mut tree, positioned).set_positioned(true);
        let positive = stacking_child(&mut tree, root, rect(90.0, 0.0, 25.0, 25.0), 3);
        let plan = build_stacking_plan(&tree, &ScrollState::default(), viewport());
        assert_eq!(
            ids(&plan),
            vec![root, negative, block, float, positioned, positive]
        );
        let phases: Vec<_> = plan.entries.iter().map(|entry| entry.phase).collect();
        assert_eq!(
            phases,
            vec![
                PaintPhase::BackgroundAndBorders,
                PaintPhase::Positioned,
                PaintPhase::BackgroundAndBorders,
                PaintPhase::Floats,
                PaintPhase::Positioned,
                PaintPhase::Positioned,
            ]
        );
        let z_indexes: Vec<_> = plan.entries.iter().map(|entry| entry.z_index).collect();
        assert_eq!(z_indexes, vec![0, -2, 0, 0, 0, 3]);
    }

    #[test]
    fn equal_z_index_preserves_tree_order() {
        let mut tree = FragmentTree::new();
        let root = add(&mut tree, rect(0.0, 0.0, 500.0, 500.0));
        tree.set_root(root);
        let neg_first = stacking_child(&mut tree, root, rect(0.0, 0.0, 10.0, 10.0), -1);
        let neg_second = stacking_child(&mut tree, root, rect(10.0, 0.0, 10.0, 10.0), -1);
        let pos_first = stacking_child(&mut tree, root, rect(20.0, 0.0, 10.0, 10.0), 4);
        let pos_second = stacking_child(&mut tree, root, rect(30.0, 0.0, 10.0, 10.0), 4);
        let plan = build_stacking_plan(&tree, &ScrollState::default(), viewport());
        assert_eq!(
            ids(&plan),
            vec![root, neg_first, neg_second, pos_first, pos_second]
        );
    }

    #[test]
    fn hoisted_positive_child_keeps_ancestor_overflow_clip() {
        let mut tree = FragmentTree::new();
        let root = add(&mut tree, rect(0.0, 0.0, 400.0, 400.0));
        tree.set_root(root);
        let clipper = child(&mut tree, root, rect(20.0, 30.0, 100.0, 80.0));
        edit(&mut tree, clipper).set_clips_overflow(true);
        let hoisted = stacking_child(&mut tree, clipper, rect(5.0, 5.0, 50.0, 50.0), 2);
        let plan = build_stacking_plan(&tree, &ScrollState::default(), viewport());
        assert_eq!(ids(&plan), vec![root, clipper, hoisted]);
        let entry = plan
            .entries
            .iter()
            .find(|entry| FragmentId::from(entry.piece) == hoisted)
            .expect("hoisted entry");
        assert_eq!(entry.clip_rect, Some(rect(20.0, 30.0, 100.0, 80.0)));
        assert_eq!(entry.abs_origin.x, 25.0);
        assert_eq!(entry.abs_origin.y, 35.0);
    }

    #[test]
    fn culling_skips_offscreen_clipped_and_keeps_unclipped_overflow() {
        let mut tree = FragmentTree::new();
        let root = add(&mut tree, rect(0.0, 0.0, 200.0, 200.0));
        tree.set_root(root);
        let clipped = child(&mut tree, root, rect(300.0, 0.0, 50.0, 50.0));
        edit(&mut tree, clipped).set_clips_overflow(true);
        let _hidden = child(&mut tree, clipped, rect(0.0, 0.0, 20.0, 20.0));
        let unclipped = child(&mut tree, root, rect(300.0, 100.0, 50.0, 50.0));
        let overflowing = child(&mut tree, unclipped, rect(-290.0, 0.0, 30.0, 30.0));
        let plan = build_stacking_plan(&tree, &ScrollState::default(), viewport());
        assert_eq!(ids(&plan), vec![root, overflowing]);
        assert_eq!(plan.culled_count, 2);
    }

    #[test]
    fn indexed_zero_area_children_are_culled() {
        let mut tree = FragmentTree::new();
        let root = add(&mut tree, rect(0.0, 0.0, 200.0, 200.0));
        tree.set_root(root);
        let clipper = child(&mut tree, root, rect(10.0, 10.0, 100.0, 100.0));
        edit(&mut tree, clipper).set_clips_overflow(true);
        for _ in 0..8 {
            let leaf = child(&mut tree, clipper, rect(0.0, 0.0, 100.0, 0.0));
            edit(&mut tree, leaf).set_clips_overflow(true);
        }
        let plan = build_stacking_plan(&tree, &ScrollState::default(), viewport());
        assert_eq!(ids(&plan), vec![root, clipper]);
        assert_eq!(plan.culled_count, 8);
    }

    #[test]
    fn zero_area_transformed_child_stays_visible() {
        let mut tree = FragmentTree::new();
        let root = add(&mut tree, rect(0.0, 0.0, 200.0, 200.0));
        tree.set_root(root);
        let clipper = child(&mut tree, root, rect(10.0, 10.0, 100.0, 100.0));
        edit(&mut tree, clipper).set_clips_overflow(true);
        let transformed = child(&mut tree, clipper, rect(0.0, 0.0, 40.0, 0.0));
        tree.set_transform(
            transformed,
            Some([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]),
            [0.5, 0.5],
        );
        for _ in 0..7 {
            child(&mut tree, clipper, rect(0.0, 0.0, 40.0, 0.0));
        }
        let plan = build_stacking_plan(&tree, &ScrollState::default(), viewport());
        assert_eq!(ids(&plan), vec![root, clipper, transformed]);
        assert_eq!(plan.culled_count, 7);
    }

    #[test]
    fn pseudo_contexts_paint_their_children_over_own_background() {
        let mut tree = FragmentTree::new();
        let root = add(&mut tree, rect(0.0, 0.0, 200.0, 200.0));
        tree.set_root(root);
        let positioned = child(&mut tree, root, rect(10.0, 10.0, 80.0, 80.0));
        edit(&mut tree, positioned).set_positioned(true);
        let positioned_child = child(&mut tree, positioned, rect(2.0, 3.0, 20.0, 20.0));
        let float = child(&mut tree, root, rect(100.0, 10.0, 60.0, 60.0));
        edit(&mut tree, float).set_float(true);
        let float_child = child(&mut tree, float, rect(1.0, 2.0, 10.0, 10.0));
        let later = child(&mut tree, root, rect(0.0, 120.0, 100.0, 20.0));
        let plan = build_stacking_plan(&tree, &ScrollState::default(), viewport());
        assert_eq!(
            ids(&plan),
            vec![
                root,
                later,
                float,
                float_child,
                positioned,
                positioned_child
            ]
        );
    }

    #[test]
    fn block_lines_split_background_and_foreground_phases() {
        let mut tree = FragmentTree::new();
        let root = add(&mut tree, rect(0.0, 0.0, 200.0, 200.0));
        tree.set_root(root);
        let block = child(&mut tree, root, rect(0.0, 0.0, 100.0, 40.0));
        let (start, len) = tree.push_lines(std::iter::empty());
        edit(&mut tree, block).set_payload(wave_layout::fragment::FragmentPayload::LineRange {
            start,
            len: len + 1,
        });
        let later = child(&mut tree, root, rect(0.0, 40.0, 100.0, 40.0));
        let plan = build_stacking_plan(&tree, &ScrollState::default(), viewport());
        let entries: Vec<_> = plan
            .entries
            .iter()
            .map(|entry| (FragmentId::from(entry.piece), entry.phase))
            .collect();
        assert_eq!(
            entries,
            vec![
                (root, PaintPhase::BackgroundAndBorders),
                (block, PaintPhase::BackgroundAndBorders),
                (later, PaintPhase::BackgroundAndBorders),
                (block, PaintPhase::ForegroundAndLines),
            ]
        );
    }

    #[test]
    fn root_scroll_applies_even_without_overflow_clip() {
        let mut tree = FragmentTree::new();
        let root = add(&mut tree, rect(0.0, 0.0, 200.0, 200.0));
        tree.set_root(root);
        let child_id = child(&mut tree, root, rect(0.0, 50.0, 40.0, 40.0));
        let mut scroll = ScrollState::default();
        scroll.set(
            root,
            wave_layout::geometry::PhysicalPoint { x: 0.0, y: 20.0 },
        );
        let plan = build_stacking_plan(&tree, &scroll, viewport());
        let entry = plan
            .entries
            .iter()
            .find(|entry| FragmentId::from(entry.piece) == child_id)
            .expect("child entry");
        assert_eq!(entry.abs_origin.y, 30.0);
    }

    #[test]
    fn fixed_child_ignores_root_scroll() {
        let mut tree = FragmentTree::new();
        let root = add(&mut tree, rect(0.0, 0.0, 200.0, 200.0));
        tree.set_root(root);
        let fixed = child(&mut tree, root, rect(0.0, 20.0, 40.0, 40.0));
        edit(&mut tree, fixed).set_fixed_position(true);
        edit(&mut tree, fixed).set_positioned(true);
        edit(&mut tree, fixed).set_stacking_context(true);
        let normal = child(&mut tree, root, rect(0.0, 50.0, 40.0, 40.0));
        let mut scroll = ScrollState::default();
        scroll.set(
            root,
            wave_layout::geometry::PhysicalPoint { x: 0.0, y: 20.0 },
        );
        let plan = build_stacking_plan(&tree, &scroll, viewport());
        let fixed_entry = plan
            .entries
            .iter()
            .find(|entry| FragmentId::from(entry.piece) == fixed)
            .expect("fixed entry");
        let normal_entry = plan
            .entries
            .iter()
            .find(|entry| FragmentId::from(entry.piece) == normal)
            .expect("normal entry");
        assert_eq!(fixed_entry.abs_origin.y, 20.0);
        assert_eq!(normal_entry.abs_origin.y, 30.0);
    }

    #[test]
    fn transformed_child_clip_opens_before_effect_scope() {
        let mut tree = FragmentTree::new();
        let root = add(&mut tree, rect(0.0, 0.0, 400.0, 400.0));
        tree.set_root(root);
        let clipper = child(&mut tree, root, rect(20.0, 30.0, 100.0, 80.0));
        edit(&mut tree, clipper).set_clips_overflow(true);
        let transformed = stacking_child(&mut tree, clipper, rect(5.0, 5.0, 50.0, 50.0), 2);
        tree.set_transform(
            transformed,
            Some([2.0, 0.0, 0.0, 2.0, 0.0, 0.0]),
            [0.5, 0.5],
        );
        let plan = build_stacking_plan(&tree, &ScrollState::default(), viewport());
        let markers: Vec<_> = plan
            .scope_markers
            .iter()
            .map(|marker| marker.kind)
            .collect();
        let begin_clip = markers
            .iter()
            .position(|kind| matches!(kind, ScopeMarkerKind::BeginClip { piece, .. } if FragmentId::from(*piece) == clipper))
            .expect("clip begin");
        let begin_effect = markers
            .iter()
            .position(|kind| matches!(kind, ScopeMarkerKind::BeginEffectScope { piece, .. } if FragmentId::from(*piece) == transformed))
            .expect("effect begin");
        let end_effect = markers
            .iter()
            .position(|kind| matches!(kind, ScopeMarkerKind::EndEffectScope { piece } if FragmentId::from(*piece) == transformed))
            .expect("effect end");
        let end_clip = markers
            .iter()
            .position(|kind| matches!(kind, ScopeMarkerKind::EndClip { piece } if FragmentId::from(*piece) == clipper))
            .expect("clip end");
        assert!(begin_clip < begin_effect);
        assert!(end_effect < end_clip);
    }

    #[test]
    fn static_z_index_does_not_hoist_above_positioned_z_index() {
        let mut tree = FragmentTree::new();
        let root = add(&mut tree, rect(0.0, 0.0, 400.0, 400.0));
        tree.set_root(root);
        let static_high = child(&mut tree, root, rect(0.0, 0.0, 50.0, 50.0));
        tree.set_z_index(static_high, Some(999));
        let positioned = child(&mut tree, root, rect(10.0, 10.0, 50.0, 50.0));
        edit(&mut tree, positioned).set_positioned(true);
        edit(&mut tree, positioned).set_stacking_context(true);
        tree.set_z_index(positioned, Some(1));
        let plan = build_stacking_plan(&tree, &ScrollState::default(), viewport());
        assert_eq!(ids(&plan), vec![root, static_high, positioned]);
        let static_entry = plan
            .entries
            .iter()
            .find(|entry| FragmentId::from(entry.piece) == static_high)
            .expect("static entry");
        assert_eq!(static_entry.z_index, 0);
    }

    #[test]
    fn inline_level_paints_after_floats() {
        let mut tree = FragmentTree::new();
        let root = add(&mut tree, rect(0.0, 0.0, 400.0, 400.0));
        tree.set_root(root);
        let inline = child(&mut tree, root, rect(0.0, 0.0, 50.0, 50.0));
        edit(&mut tree, inline).set_inline_level(true);
        let float = child(&mut tree, root, rect(60.0, 0.0, 50.0, 50.0));
        edit(&mut tree, float).set_float(true);
        let plan = build_stacking_plan(&tree, &ScrollState::default(), viewport());
        assert_eq!(ids(&plan), vec![root, float, inline]);
    }

    #[test]
    fn transformed_offscreen_fragment_is_not_culled() {
        let mut tree = FragmentTree::new();
        let root = add(&mut tree, rect(0.0, 0.0, 200.0, 200.0));
        tree.set_root(root);
        let transformed = child(&mut tree, root, rect(1000.0, 1000.0, 40.0, 40.0));
        tree.set_transform(
            transformed,
            Some([1.0, 0.0, 0.0, 1.0, -1000.0, -1000.0]),
            [0.5, 0.5],
        );
        let nested = child(&mut tree, transformed, rect(0.0, 0.0, 10.0, 10.0));
        let plan = build_stacking_plan(&tree, &ScrollState::default(), viewport());
        assert_eq!(plan.culled_count, 0);
        assert_eq!(ids(&plan), vec![root, transformed, nested]);
    }

    #[test]
    fn elliptical_overflow_clip_radii_survive_into_entries_and_markers() {
        let mut tree = FragmentTree::new();
        let root = add(&mut tree, rect(0.0, 0.0, 200.0, 200.0));
        tree.set_root(root);
        let clipper = child(&mut tree, root, rect(10.0, 10.0, 100.0, 50.0));
        edit(&mut tree, clipper).set_clips_overflow(true);
        let inside = child(&mut tree, clipper, rect(5.0, 5.0, 20.0, 20.0));
        let radii = [CornerRadius::new(18.0, 8.0); 4];
        let callback = |id: FragmentId| {
            if id == clipper {
                radii
            } else {
                [CornerRadius::ZERO; 4]
            }
        };
        let plan = build_stacking_plan_with_elliptical_radii(
            &tree,
            &ScrollState::default(),
            viewport(),
            None,
            &callback,
        );
        let entry = plan
            .entries
            .iter()
            .find(|entry| FragmentId::from(entry.piece) == inside)
            .expect("inside entry");
        assert_eq!(entry.clip_radii, radii);
        assert!(plan.scope_markers.iter().any(|marker| matches!(
            marker.kind,
            ScopeMarkerKind::BeginClip { piece, radii: marker_radii, .. }
                if FragmentId::from(piece) == clipper && marker_radii == radii
        )));
    }

    #[test]
    fn nested_rounded_clips_intersect_corner_radii() {
        let outer = ClipInfo {
            rect: rect(0.0, 0.0, 100.0, 100.0),
            radii: [CornerRadius::new(10.0, 6.0); 4],
        };
        let inner = ClipInfo {
            rect: rect(0.0, 0.0, 100.0, 100.0),
            radii: [CornerRadius::new(4.0, 12.0); 4],
        };
        let both = outer.intersect(inner);
        assert_eq!(both.radii, [CornerRadius::new(10.0, 12.0); 4]);
        let contained = ClipInfo {
            rect: rect(10.0, 10.0, 50.0, 50.0),
            radii: [CornerRadius::new(5.0, 3.0); 4],
        };
        let nested = outer.intersect(contained);
        assert_eq!(nested.rect, contained.rect);
        assert_eq!(nested.radii, contained.radii);
    }

    #[test]
    fn own_overflow_clips_foreground_line_entry() {
        let mut tree = FragmentTree::new();
        let root = add(&mut tree, rect(0.0, 0.0, 200.0, 200.0));
        tree.set_root(root);
        let block = child(&mut tree, root, rect(10.0, 10.0, 60.0, 30.0));
        edit(&mut tree, block).set_clips_overflow(true);
        let (start, len) = tree.push_lines(std::iter::empty());
        edit(&mut tree, block).set_payload(wave_layout::fragment::FragmentPayload::LineRange {
            start,
            len: len + 1,
        });
        let radii = [CornerRadius::new(6.0, 3.0); 4];
        let callback = |id: FragmentId| {
            if id == block {
                radii
            } else {
                [CornerRadius::ZERO; 4]
            }
        };
        let plan = build_stacking_plan_with_elliptical_radii(
            &tree,
            &ScrollState::default(),
            viewport(),
            None,
            &callback,
        );
        let foreground = plan
            .entries
            .iter()
            .find(|entry| {
                FragmentId::from(entry.piece) == block
                    && entry.phase == PaintPhase::ForegroundAndLines
            })
            .expect("foreground entry");
        assert_eq!(foreground.clip_rect, Some(rect(10.0, 10.0, 60.0, 30.0)));
        assert_eq!(foreground.clip_radii, radii);
    }

    #[test]
    fn culled_opacity_context_opens_scope_for_visible_child() {
        let (doc, layout) = layout_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='width:0;height:0;opacity:0.5'>\
               <div style='width:20px;height:20px;background:rgb(255,0,0)'></div>\
             </div></body></html>",
        );
        let plan = build_stacking_plan_with_elliptical_radii(
            layout.fragments(),
            layout.scroll(),
            viewport(),
            Some(BoxStyles::new(&doc, None)),
            &|_| [CornerRadius::ZERO; 4],
        );
        let opacity_scope = plan
            .scope_markers
            .iter()
            .position(|marker| matches!(marker.kind, ScopeMarkerKind::BeginEffectScope { .. }))
            .expect("opacity scope begin");
        let child_entry = plan
            .entries
            .iter()
            .position(|entry| FragmentId::from(entry.piece) != layout.fragments().root().unwrap())
            .expect("child entry");
        let end_scope = plan
            .scope_markers
            .iter()
            .position(|marker| matches!(marker.kind, ScopeMarkerKind::EndEffectScope { .. }))
            .expect("opacity scope end");
        assert!(opacity_scope <= child_entry);
        assert!(child_entry <= end_scope);
    }

    #[test]
    fn oof_child_inherits_dom_opacity_scope() {
        let (doc, layout) = layout_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div style='position:relative;width:100px;height:100px'>\
               <div style='opacity:0.5;width:40px;height:40px'>\
                 <div id='abs' style='position:absolute;left:10px;top:10px;width:20px;height:20px;background:rgb(255,0,0)'></div>\
               </div>\
             </div></body></html>",
        );
        let abs_node = doc.query_selector(doc.root(), "#abs").unwrap().unwrap();
        let abs_fragment = layout.fragments().fragments_for_node(abs_node)[0];
        let plan = build_stacking_plan_with_elliptical_radii(
            layout.fragments(),
            layout.scroll(),
            viewport(),
            Some(BoxStyles::new(&doc, None)),
            &|_| [CornerRadius::ZERO; 4],
        );
        let abs_index = plan
            .entries
            .iter()
            .position(|entry| FragmentId::from(entry.piece) == abs_fragment)
            .expect("abs entry");
        let opacity_begin = plan
            .scope_markers
            .iter()
            .position(|marker| {
                matches!(marker.kind, ScopeMarkerKind::BeginEffectScope { piece, .. }
                    if FragmentId::from(piece) != abs_fragment)
            })
            .expect("opacity scope begin");
        let opacity_fragment = match plan.scope_markers[opacity_begin].kind {
            ScopeMarkerKind::BeginEffectScope { piece, .. } => FragmentId::from(piece),
            _ => unreachable!(),
        };
        let opacity_end = plan
            .scope_markers
            .iter()
            .position(|marker| {
                matches!(marker.kind, ScopeMarkerKind::EndEffectScope { piece }
                    if FragmentId::from(piece) == opacity_fragment)
            })
            .expect("opacity scope end");
        let begin_index = plan.scope_markers[opacity_begin].entry_index as usize;
        let end_index = plan.scope_markers[opacity_end].entry_index as usize;
        assert!(begin_index <= abs_index);
        assert!(abs_index < end_index, "opacity scope must wrap OOF entry");
    }

    #[test]
    fn clipping_parent_radii_computed_once_for_many_children() {
        let mut tree = FragmentTree::new();
        let root = add(&mut tree, rect(0.0, 0.0, 200.0, 200.0));
        tree.set_root(root);
        let clipper = child(&mut tree, root, rect(10.0, 10.0, 100.0, 100.0));
        edit(&mut tree, clipper).set_clips_overflow(true);
        for index in 0..4 {
            child(&mut tree, clipper, rect(index as f32 * 10.0, 0.0, 8.0, 8.0));
        }
        let calls = std::cell::Cell::new(0u32);
        let callback = |id: FragmentId| {
            if id == clipper {
                calls.set(calls.get() + 1);
            }
            [CornerRadius::ZERO; 4]
        };
        let _ = build_stacking_plan_with_elliptical_radii(
            &tree,
            &ScrollState::default(),
            viewport(),
            None,
            &callback,
        );
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn offscreen_box_shadow_element_is_not_culled() {
        let (doc, layout) = layout_html(
            "<!doctype html><html><head><style>body{margin:0}</style></head><body>\
             <div id='shadow' style='position:absolute;left:-20px;top:0;width:10px;height:10px;\
             box-shadow:25px 0 0 rgb(255,0,0)'></div>\
             <div id='plain' style='position:absolute;left:-20px;top:30px;width:10px;height:10px'></div>\
             </body></html>",
        );
        let shadow_node = doc
            .query_selector(doc.root(), "#shadow")
            .expect("selector")
            .expect("shadow node");
        let plain_node = doc
            .query_selector(doc.root(), "#plain")
            .expect("selector")
            .expect("plain node");
        let shadow_fragment = layout.fragments().fragments_for_node(shadow_node)[0];
        let plain_fragment = layout.fragments().fragments_for_node(plain_node)[0];
        let plan = build_stacking_plan_with_elliptical_radii(
            layout.fragments(),
            layout.scroll(),
            viewport(),
            Some(BoxStyles::new(&doc, None)),
            &|_| [CornerRadius::ZERO; 4],
        );
        assert!(
            plan.entries
                .iter()
                .any(|entry| FragmentId::from(entry.piece) == shadow_fragment),
            "offscreen shadow reaching viewport must not be culled"
        );
        assert!(
            !plan
                .entries
                .iter()
                .any(|entry| FragmentId::from(entry.piece) == plain_fragment),
            "plain offscreen fragment is still culled"
        );
    }
}
