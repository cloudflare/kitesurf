// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS 2.2 Appendix E stacking plan construction for fragment trees.

use std::cmp::Ordering;

use rustc_hash::FxHashMap;
use style::properties::ComputedValues;
use style::values::computed::{LengthOrAuto, Overflow};
use style::values::generics::ClipRectOrAuto;
use wave_dom::{Document, NodeId};
use wave_layout::fragment::{Fragment, FragmentPayload, FragmentTree, LineItem};
use wave_layout::geometry::{snap_to_pixel, PhysicalPoint, PhysicalRect};
use wave_layout::query::{compute_sticky_offset, ScrollState};
use wave_layout::{BoxId, FragmentId};

use crate::borders_shadows::CornerRadius;
use crate::box_styles::BoxStyles;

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

/// One fragment scheduled in a stacking plan.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PaintEntry {
    pub fragment_id: FragmentId,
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
        fragment_id: FragmentId,
        abs_origin: PhysicalPoint,
        node_id: Option<NodeId>,
        border_rect: Option<PhysicalRect>,
    },
    EndEffectScope {
        fragment_id: FragmentId,
    },
    BeginClip {
        fragment_id: FragmentId,
        rect: PhysicalRect,
        radii: [CornerRadius; 4],
    },
    EndClip {
        fragment_id: FragmentId,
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

/// Build a stacking plan for `tree` clipped to `viewport_clip`.
pub fn build_stacking_plan(
    tree: &FragmentTree,
    scroll: &ScrollState,
    viewport_clip: PhysicalRect,
) -> StackingPlan {
    let no_radii = |_: FragmentId| [CornerRadius::ZERO; 4];
    build_stacking_plan_with_context(tree, scroll, viewport_clip, None, &no_radii, None)
}

/// Build a stacking plan with per-fragment circular padding-box radii for clips.
pub fn build_stacking_plan_with_radii(
    tree: &FragmentTree,
    scroll: &ScrollState,
    viewport_clip: PhysicalRect,
    clip_radii: &dyn Fn(FragmentId) -> [f32; 4],
) -> StackingPlan {
    let elliptical = |id: FragmentId| clip_radii(id).map(CornerRadius::circular);
    build_stacking_plan_with_context(tree, scroll, viewport_clip, None, &elliptical, None)
}

/// Build a stacking plan preserving elliptical padding-box clip radii.
pub fn build_stacking_plan_with_elliptical_radii(
    tree: &FragmentTree,
    scroll: &ScrollState,
    viewport_clip: PhysicalRect,
    styles: Option<BoxStyles<'_>>,
    clip_radii: &dyn Fn(FragmentId) -> [CornerRadius; 4],
) -> StackingPlan {
    build_stacking_plan_with_context(tree, scroll, viewport_clip, styles, clip_radii, None)
}

/// What style facts depend on: the computed style, the fragment flags, and for a pseudo
/// its box and origin. A reused fragment id with another key recomputes its facts.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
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

const INDEX_CHILD_THRESHOLD: usize = 4;

#[derive(Clone, Copy)]
struct ChildSpan {
    id: FragmentId,
    top: f32,
    bottom: f32,
}

/// Children of one parent with prefix max bottom and suffix min top for a band range.
struct ParentIndex {
    spans: Vec<ChildSpan>,
    prefix_max_bottom: Vec<f32>,
    suffix_min_top: Vec<f32>,
}

impl ParentIndex {
    fn range(&self, top: f32, bottom: f32) -> Option<(usize, usize)> {
        let n = self.spans.len();
        let lo = self.prefix_max_bottom.partition_point(|&value| value < top);
        if lo >= n {
            return None;
        }
        let hi = self
            .suffix_min_top
            .partition_point(|&value| value <= bottom);
        (lo < hi).then_some((lo, hi - 1))
    }
}

#[derive(Default)]
struct ChildIndex {
    parents: FxHashMap<FragmentId, ParentIndex>,
}

#[derive(Clone, Copy)]
struct SubtreeBound {
    top: f32,
    bottom: f32,
    unbounded: bool,
}

impl Default for SubtreeBound {
    fn default() -> Self {
        Self {
            top: f32::INFINITY,
            bottom: f32::NEG_INFINITY,
            unbounded: false,
        }
    }
}

fn style_reaches_out(
    styles: Option<BoxStyles<'_>>,
    tree: &FragmentTree,
    fragment: &Fragment,
) -> bool {
    let Some(styles) = styles else {
        return false;
    };
    styles
        .with_style(tree, fragment, |cv| {
            compute_style_facts(cv, fragment.is_positioned(), fragment.clips_overflow())
                & FACT_REACHES_OUT
                != 0
        })
        .unwrap_or(false)
}

fn build_child_index(
    tree: &FragmentTree,
    styles: Option<BoxStyles<'_>>,
    scroll: &ScrollState,
) -> ChildIndex {
    let mut index = ChildIndex::default();
    let Some(root) = tree.root() else {
        return index;
    };
    let mut order = Vec::new();
    let mut bounds: Vec<SubtreeBound> = Vec::new();
    let mut abs_y: Vec<f32> = Vec::new();
    let mut stack = vec![(root, tree.get(root).map_or(0.0, |f| f.border_rect.y), false)];
    while let Some((id, y, ancestor_transformed)) = stack.pop() {
        let Some(fragment) = tree.get(id) else {
            continue;
        };
        let transformed = tree.transform(id).is_some();
        let moving = transformed
            || fragment.is_fixed_position()
            || matches!(fragment.payload(), FragmentPayload::Sticky(_));
        let reach = style_reaches_out(styles, tree, fragment);
        let ink = fragment.ink_overflow(tree);
        let (dx, dy, width, height) = if ink.width <= 0.0 || ink.height <= 0.0 {
            (
                0.0,
                0.0,
                fragment.border_rect.width,
                fragment.border_rect.height,
            )
        } else if ink == fragment.border_rect {
            (0.0, 0.0, ink.width, ink.height)
        } else {
            (ink.x, ink.y, ink.width, ink.height)
        };
        let finite = dx.is_finite() && dy.is_finite() && width.is_finite() && height.is_finite();
        let bound = if ancestor_transformed || moving || reach || !finite {
            SubtreeBound {
                top: f32::NEG_INFINITY,
                bottom: f32::INFINITY,
                unbounded: true,
            }
        } else {
            SubtreeBound {
                top: y + dy,
                bottom: y + dy + height,
                unbounded: false,
            }
        };
        *dense_slot(&mut bounds, id.index() as usize) = bound;
        *dense_slot(&mut abs_y, id.index() as usize) = y;
        order.push(id);
        let child_transformed = ancestor_transformed || transformed;
        for child in tree.children(id) {
            let child_y = y + tree.get(child).map_or(0.0, |f| f.border_rect.y);
            stack.push((child, child_y, child_transformed));
        }
    }
    for &id in order.iter().rev() {
        let Some(parent) = tree.get(id).and_then(|f| f.parent) else {
            continue;
        };
        let child = bounds[id.index() as usize];
        let slot = dense_slot(&mut bounds, parent.index() as usize);
        if child.unbounded {
            slot.unbounded = true;
            slot.top = f32::NEG_INFINITY;
            slot.bottom = f32::INFINITY;
        } else if !slot.unbounded {
            slot.top = slot.top.min(child.top);
            slot.bottom = slot.bottom.max(child.bottom);
        }
    }
    for &parent in &order {
        let Some(parent_fragment) = tree.get(parent) else {
            continue;
        };
        if parent_fragment.first_child.is_none() {
            continue;
        }
        let spans: Vec<FragmentId> = tree.children(parent).collect();
        if spans.len() < INDEX_CHILD_THRESHOLD {
            continue;
        }
        let parent_y = abs_y[parent.index() as usize];
        let parent_scroll = if parent_fragment.clips_overflow() && Some(parent) != tree.root() {
            scroll.get(parent).y
        } else {
            0.0
        };
        let spans: Vec<ChildSpan> = spans
            .into_iter()
            .map(|child| {
                let bound = bounds[child.index() as usize];
                if bound.unbounded {
                    ChildSpan {
                        id: child,
                        top: f32::NEG_INFINITY,
                        bottom: f32::INFINITY,
                    }
                } else {
                    ChildSpan {
                        id: child,
                        top: bound.top - parent_y - parent_scroll,
                        bottom: bound.bottom - parent_y - parent_scroll,
                    }
                }
            })
            .collect();
        let mut prefix_max_bottom = Vec::with_capacity(spans.len());
        let mut max_bottom = f32::NEG_INFINITY;
        for span in &spans {
            max_bottom = max_bottom.max(span.bottom);
            prefix_max_bottom.push(max_bottom);
        }
        let mut suffix_min_top = vec![f32::INFINITY; spans.len()];
        let mut min_top = f32::INFINITY;
        for (slot, span) in spans.iter().enumerate().rev() {
            min_top = min_top.min(span.top);
            suffix_min_top[slot] = min_top;
        }
        index.parents.insert(
            parent,
            ParentIndex {
                spans,
                prefix_max_bottom,
                suffix_min_top,
            },
        );
    }
    index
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
    build_stacking_plan_with_context(tree, scroll, viewport_clip, styles, clip_radii, Some(cache))
}

#[cfg_attr(hotpath_wasm, hotpath::measure)]
fn build_stacking_plan_with_context(
    tree: &FragmentTree,
    scroll: &ScrollState,
    viewport_clip: PhysicalRect,
    styles: Option<BoxStyles<'_>>,
    clip_radii: &dyn Fn(FragmentId) -> [CornerRadius; 4],
    cache: Option<&mut PlanStyleCache>,
) -> StackingPlan {
    let Some(root) = tree.root() else {
        return StackingPlan::default();
    };
    let Some(root_fragment) = tree.get(root).copied() else {
        return StackingPlan::default();
    };
    let sticky = sticky_offset_for(tree, root, &root_fragment, scroll);
    let root_scroll = scroll.get(root);
    let root_origin = PhysicalPoint {
        x: root_fragment.border_rect.x - root_scroll.x + sticky.x,
        y: root_fragment.border_rect.y - root_scroll.y + sticky.y,
    };
    let mut cache = cache;
    if let Some(cache) = &mut cache {
        if cache.index.is_none() {
            cache.index = Some(build_child_index(tree, styles, scroll));
        }
    }
    let mut builder = PlanBuilder::new(
        tree,
        scroll,
        viewport_clip,
        styles,
        clip_radii,
        root,
        root_origin,
        root_scroll,
        cache,
    );
    let mut plan = StackingPlan::default();
    let mut scratch = PlanScratch::default();
    scratch.state.clear();
    scratch.state.reserve(tree.len());
    builder.prepare_root(root, &root_fragment, &mut scratch);
    builder.emit_context(
        root,
        root_origin,
        None,
        PaintPhase::BackgroundAndBorders,
        &mut plan,
        &mut scratch,
    );
    builder.finish_scopes(&mut plan);
    plan
}

const NO_PSEUDO_GROUP: u32 = u32::MAX;
const MAX_STACKING_SCRATCH_DEPTH: usize = 16;
const CORNER_EPSILON: f32 = 1e-4;
/// Far enough past any viewport that an unclipped axis never clips.
const UNCLIPPED_REACH: f32 = 1.0e6;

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
        clip.radii[corner]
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
    id: FragmentId,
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
    fn clear(&mut self) {
        self.negative.clear();
        self.blocks.clear();
        self.floats.clear();
        self.foreground.clear();
        self.zero.clear();
        self.positive.clear();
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
}

#[derive(Clone, Copy)]
struct ScheduledOutline {
    entry: PaintEntry,
    base_head: Option<u32>,
}

impl PlanScratch {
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
            self.groups[index].clear();
            index
        } else {
            let index = self.groups.len();
            self.groups.push(ContextBuckets::default());
            index
        }
    }

    fn take_group(&mut self, index: usize) -> ContextBuckets {
        std::mem::take(&mut self.groups[index])
    }

    fn return_group(&mut self, index: usize, mut buckets: ContextBuckets) {
        buckets.clear();
        self.groups[index] = buckets;
        self.free_groups.push(index);
    }
}

#[derive(Clone, Copy)]
struct PendingFragment {
    id: FragmentId,
    parent_id: FragmentId,
    parent_is_flex_or_grid: bool,
    parent_origin: PhysicalPoint,
    parent_scroll: PhysicalPoint,
    /// Clip that every child of the parent receives, already intersected with the parent's own.
    parent_clip: Option<ClipInfo>,
    clip_ancestor: Option<FragmentId>,
    ancestor_in_fixed: bool,
    ancestor_transformed: bool,
    group: Option<usize>,
    siblings_pushed: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FrameSpec {
    Effect(FragmentId),
    DomEffect {
        fragment: FragmentId,
        node: NodeId,
        fallback: FragmentId,
    },
    Clip(FragmentId),
    LegacyClip(FragmentId),
}

const LEGACY_UNRESOLVED: u8 = 0;
const LEGACY_ABSENT: u8 = 1;
const LEGACY_PRESENT: u8 = 2;
const NO_PARENT: u32 = u32::MAX;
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

#[derive(Default)]
struct FragmentState {
    origins: Vec<PhysicalPoint>,
    origin_set: Vec<u64>,
    clip_info: Vec<u32>,
    clip_infos: Vec<ClipInfo>,
    legacy_states: Vec<u8>,
    legacy_rects: FxHashMap<FragmentId, PhysicalRect>,
    clip_parent: Vec<u32>,
    flags: Vec<u8>,
    style_facts: Vec<u16>,
    pseudo_origins: Vec<u32>,
    /// `None` until an entry of the fragment, or of one inside it, is painted.
    base_head: Vec<u32>,
    frame_nodes: Vec<FrameNode>,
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
    fn clear(&mut self) {
        self.origins.clear();
        self.origin_set.clear();
        self.clip_info.clear();
        self.clip_infos.clear();
        self.legacy_states.clear();
        self.legacy_rects.clear();
        self.clip_parent.clear();
        self.flags.clear();
        self.style_facts.clear();
        self.pseudo_origins.clear();
        self.base_head.clear();
        self.frame_nodes.clear();
    }

    fn reserve(&mut self, fragments: usize) {
        self.origins.reserve(fragments);
        self.origin_set.reserve(fragments.div_ceil(64));
        self.clip_info.reserve(fragments);
        self.legacy_states.reserve(fragments);
        self.clip_parent.reserve(fragments);
        self.flags.reserve(fragments);
        self.style_facts.reserve(fragments);
        self.pseudo_origins.reserve(fragments);
        self.base_head.reserve(fragments);
    }

    fn origin(&self, id: FragmentId) -> Option<PhysicalPoint> {
        let index = id.index() as usize;
        let word = self.origin_set.get(index >> 6).copied().unwrap_or(0);
        if word & (1u64 << (index & 63)) == 0 {
            return None;
        }
        self.origins.get(index).copied()
    }

    fn record_origin(&mut self, id: FragmentId, origin: PhysicalPoint) {
        if self.origin(id).is_none() {
            self.set_origin(id, origin);
        }
    }

    fn set_origin(&mut self, id: FragmentId, origin: PhysicalPoint) {
        let index = id.index() as usize;
        *dense_slot(&mut self.origins, index) = origin;
        let word_index = index >> 6;
        if self.origin_set.len() <= word_index {
            self.origin_set.resize(word_index + 1, 0);
        }
        self.origin_set[word_index] |= 1u64 << (index & 63);
    }

    fn clip_info(&self, id: FragmentId) -> Option<ClipInfo> {
        let slot = self
            .clip_info
            .get(id.index() as usize)
            .copied()
            .unwrap_or(0);
        if slot == 0 {
            return None;
        }
        self.clip_infos.get((slot - 1) as usize).copied()
    }

    fn set_clip_info(&mut self, id: FragmentId, info: ClipInfo) {
        let index = id.index() as usize;
        if self.clip_info.get(index).copied().unwrap_or(0) != 0 {
            return;
        }
        self.clip_infos.push(info);
        let slot = self.clip_infos.len() as u32;
        *dense_slot(&mut self.clip_info, index) = slot;
    }

    fn legacy_clip_state(&self, id: FragmentId) -> u8 {
        self.legacy_states
            .get(id.index() as usize)
            .copied()
            .unwrap_or(LEGACY_UNRESOLVED)
    }

    fn legacy_clip_rect(&self, id: FragmentId) -> Option<PhysicalRect> {
        self.legacy_rects.get(&id).copied()
    }

    fn set_legacy_clip(&mut self, id: FragmentId, rect: Option<PhysicalRect>) {
        let index = id.index() as usize;
        match rect {
            Some(rect) => {
                *dense_slot(&mut self.legacy_states, index) = LEGACY_PRESENT;
                self.legacy_rects.insert(id, rect);
            }
            None => *dense_slot(&mut self.legacy_states, index) = LEGACY_ABSENT,
        }
    }

    fn clip_parent(&self, id: FragmentId) -> Option<FragmentId> {
        let raw = self
            .clip_parent
            .get(id.index() as usize)
            .copied()
            .unwrap_or(NO_PARENT);
        if raw == NO_PARENT {
            None
        } else {
            FragmentId::from_index(raw)
        }
    }

    fn set_clip_parent(&mut self, id: FragmentId, parent: Option<FragmentId>) {
        let raw = parent.map_or(NO_PARENT, FragmentId::index);
        *dense_slot(&mut self.clip_parent, id.index() as usize) = raw;
    }

    fn flags(&self, id: FragmentId) -> Option<(bool, bool)> {
        let raw = self.flags.get(id.index() as usize).copied().unwrap_or(0);
        if raw & FLAG_RECORDED == 0 {
            return None;
        }
        Some((raw & 1 != 0, raw & 2 != 0))
    }

    fn set_flags(&mut self, id: FragmentId, flags: (bool, bool)) {
        let raw = FLAG_RECORDED | u8::from(flags.0) | (u8::from(flags.1) << 1);
        *dense_slot(&mut self.flags, id.index() as usize) = raw;
    }

    fn style_facts(&self, id: FragmentId) -> Option<u16> {
        let raw = self
            .style_facts
            .get(id.index() as usize)
            .copied()
            .unwrap_or(0);
        (raw != 0).then_some(raw)
    }

    fn set_style_facts(&mut self, id: FragmentId, facts: u16) {
        *dense_slot(&mut self.style_facts, id.index() as usize) = facts;
    }

    fn pseudo_origin(&self, id: FragmentId) -> Option<Option<NodeId>> {
        let raw = self
            .pseudo_origins
            .get(id.index() as usize)
            .copied()
            .unwrap_or(PSEUDO_UNKNOWN);
        match raw {
            PSEUDO_UNKNOWN => None,
            PSEUDO_NONE => Some(None),
            raw => Some(NodeId::from_raw(raw)),
        }
    }

    fn set_pseudo_origin(&mut self, id: FragmentId, origin: Option<NodeId>) {
        let raw = match origin {
            Some(node) => node.raw(),
            None => PSEUDO_NONE,
        };
        *dense_slot(&mut self.pseudo_origins, id.index() as usize) = raw;
    }

    fn base_head(&self, id: FragmentId) -> Option<FrameHead> {
        let raw = self
            .base_head
            .get(id.index() as usize)
            .copied()
            .unwrap_or(BASE_UNKNOWN);
        match raw {
            BASE_UNKNOWN => None,
            BASE_NONE => Some(None),
            index => Some(Some(index - BASE_FIRST)),
        }
    }

    fn set_base_head(&mut self, id: FragmentId, head: Option<u32>) {
        let raw = match head {
            None => BASE_NONE,
            Some(index) => index.saturating_add(BASE_FIRST),
        };
        *dense_slot(&mut self.base_head, id.index() as usize) = raw;
    }

    fn head_without_own_effect(&self, head: Option<u32>, id: FragmentId) -> Option<u32> {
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

    fn chain_has_effect(&self, head: Option<u32>, ancestor: FragmentId) -> bool {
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
    fragment: FragmentId,
    node: Option<NodeId>,
}

struct PlanBuilder<'a> {
    tree: &'a FragmentTree,
    scroll: &'a ScrollState,
    viewport_clip: PhysicalRect,
    styles: Option<BoxStyles<'a>>,
    clip_radii: &'a dyn Fn(FragmentId) -> [CornerRadius; 4],
    root: FragmentId,
    root_origin: PhysicalPoint,
    root_scroll: PhysicalPoint,
    dom_scope_cache: FxHashMap<NodeId, Option<DomScope>>,
    dom_own_cache: FxHashMap<NodeId, Option<DomScope>>,
    dom_path_scratch: Vec<NodeId>,
    dom_chain_scratch: Vec<DomScope>,
    active_frames: Vec<FrameSpec>,
    head_path_scratch: Vec<FragmentId>,
    cache: Option<&'a mut PlanStyleCache>,
}

impl<'a> PlanBuilder<'a> {
    #[allow(clippy::too_many_arguments)]
    fn new(
        tree: &'a FragmentTree,
        scroll: &'a ScrollState,
        viewport_clip: PhysicalRect,
        styles: Option<BoxStyles<'a>>,
        clip_radii: &'a dyn Fn(FragmentId) -> [CornerRadius; 4],
        root: FragmentId,
        root_origin: PhysicalPoint,
        root_scroll: PhysicalPoint,
        cache: Option<&'a mut PlanStyleCache>,
    ) -> Self {
        Self {
            tree,
            scroll,
            viewport_clip,
            styles,
            clip_radii,
            root,
            root_origin,
            root_scroll,
            dom_scope_cache: FxHashMap::default(),
            dom_own_cache: FxHashMap::default(),
            dom_path_scratch: Vec::new(),
            dom_chain_scratch: Vec::new(),
            active_frames: Vec::new(),
            head_path_scratch: Vec::new(),
            cache,
        }
    }

    fn prepare_root(&mut self, root: FragmentId, fragment: &Fragment, scratch: &mut PlanScratch) {
        let transformed = self.tree.transform(root).is_some();
        let in_fixed = fragment.is_fixed_position();
        self.record_fragment(root, self.root_origin, None, in_fixed, transformed, scratch);
        let mut head = None;
        if self
            .legacy_clip_for(root, fragment, self.root_origin, scratch)
            .is_some()
        {
            head = Some(scratch.state.push_frame(FrameSpec::LegacyClip(root), head));
        }
        if fragment.is_stacking_context() {
            head = Some(scratch.state.push_frame(FrameSpec::Effect(root), head));
        }
        scratch.state.set_base_head(root, head);
    }

    fn record_fragment(
        &mut self,
        id: FragmentId,
        origin: PhysicalPoint,
        clip_ancestor: Option<FragmentId>,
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
    fn frame_head(&mut self, id: FragmentId, scratch: &mut PlanScratch) -> FrameHead {
        let mut pending = std::mem::take(&mut self.head_path_scratch);
        let mut current = Some(id);
        while let Some(id) = current {
            if scratch.state.base_head(id).is_some() {
                break;
            }
            pending.push(id);
            current = self.tree.get(id).and_then(|fragment| fragment.parent);
        }
        for id in pending.drain(..).rev() {
            self.build_base_frames(id, scratch);
        }
        self.head_path_scratch = pending;
        scratch.state.base_head(id).flatten()
    }

    fn build_base_frames(&mut self, child_id: FragmentId, scratch: &mut PlanScratch) {
        let Some(child) = self.tree.get(child_id) else {
            return;
        };
        let mut head = None;
        if let Some(parent_id) = child.parent {
            head = scratch.state.base_head(parent_id).flatten();
            let parent = self.tree.get(parent_id);
            if parent.is_some_and(|parent| parent.clips_overflow()) {
                head = Some(scratch.state.push_frame(FrameSpec::Clip(parent_id), head));
            }
        }
        head = self.append_missing_dom_effects(child_id, head, scratch);
        let origin = scratch.state.origin(child_id).unwrap_or_default();
        if self
            .legacy_clip_for(child_id, child, origin, scratch)
            .is_some()
        {
            head = Some(
                scratch
                    .state
                    .push_frame(FrameSpec::LegacyClip(child_id), head),
            );
        }
        if child.is_stacking_context() {
            head = Some(scratch.state.push_frame(FrameSpec::Effect(child_id), head));
        }
        scratch.state.set_base_head(child_id, head);
    }

    fn append_missing_dom_effects(
        &mut self,
        child_id: FragmentId,
        mut head: Option<u32>,
        scratch: &mut PlanScratch,
    ) -> Option<u32> {
        let Some(fragment) = self.styles.and_then(|_| self.tree.get(child_id)) else {
            return head;
        };
        // A pseudo-element's box is a child of its element, whose own effects reach it even
        // when its containing block, and so its parent fragment, is further out.
        let nearest = match fragment.node_id {
            Some(node) => self.nearest_dom_scope_ancestor(node),
            None => self
                .pseudo_origin_for(child_id, fragment, &mut scratch.state)
                .and_then(|origin| {
                    self.dom_scope_for_node(origin)
                        .or_else(|| self.nearest_dom_scope_ancestor(origin))
                }),
        };
        self.dom_chain_scratch.clear();
        let mut current = nearest;
        while let Some(scope) = current {
            if scope.node.is_none() && scope.fragment == child_id {
                break;
            }
            self.dom_chain_scratch.push(scope);
            let scope_node = match scope.node {
                Some(node) => Some(node),
                None => self
                    .tree
                    .get(scope.fragment)
                    .and_then(|fragment| fragment.node_id),
            };
            current = scope_node.and_then(|node| self.nearest_dom_scope_ancestor(node));
        }
        let chain = std::mem::take(&mut self.dom_chain_scratch);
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
        self.dom_chain_scratch = chain;
        head
    }

    fn nearest_dom_scope_ancestor(&mut self, node: NodeId) -> Option<DomScope> {
        if let Some(cached) = self.dom_scope_cache.get(&node) {
            return *cached;
        }
        let doc = self.styles?.doc;
        let mut path = std::mem::take(&mut self.dom_path_scratch);
        path.clear();
        let mut current = node;
        let result = loop {
            if let Some(cached) = self.dom_scope_cache.get(&current) {
                break *cached;
            }
            path.push(current);
            let Some(parent) = doc.links(current).and_then(|links| links.parent) else {
                break None;
            };
            if let Some(own) = self.dom_own_cache.get(&parent).copied() {
                if let Some(scope) = own {
                    break Some(scope);
                }
                if let Some(cached) = self.dom_scope_cache.get(&parent) {
                    break *cached;
                }
            }
            if let Some(scope) = self.dom_scope_for_node(parent) {
                break Some(scope);
            }
            current = parent;
        };
        for visited in path.drain(..) {
            self.dom_scope_cache.insert(visited, result);
        }
        self.dom_path_scratch = path;
        result
    }

    fn dom_scope_for_node(&mut self, node: NodeId) -> Option<DomScope> {
        if let Some(cached) = self.dom_own_cache.get(&node) {
            return *cached;
        }
        let scope = self.compute_dom_scope_for_node(node);
        self.dom_own_cache.insert(node, scope);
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
            .tree
            .inline_fragment_for_node(node)
            .or_else(|| self.tree.fragments_for_node(node).first().copied())
            .or_else(|| self.tree.root())?;
        Some(DomScope {
            fragment: anchor,
            node: Some(node),
        })
    }

    fn stacking_fragment_for_node(&self, node: NodeId) -> Option<FragmentId> {
        self.tree
            .fragments_for_node(node)
            .iter()
            .copied()
            .find(|id| self.tree.get(*id).is_some_and(|f| f.is_stacking_context()))
    }

    fn origin_for(&mut self, id: FragmentId, scratch: &mut PlanScratch) -> PhysicalPoint {
        if let Some(origin) = scratch.state.origin(id) {
            return origin;
        }
        let origin = self.compute_origin_uncached(id, &scratch.state);
        scratch.state.set_origin(id, origin);
        origin
    }

    fn compute_origin_uncached(&self, id: FragmentId, state: &FragmentState) -> PhysicalPoint {
        let Some(fragment) = self.tree.get(id).copied() else {
            return PhysicalPoint::default();
        };
        if id == self.root {
            return self.root_origin;
        }
        let Some(parent_id) = fragment.parent else {
            return PhysicalPoint {
                x: fragment.border_rect.x,
                y: fragment.border_rect.y,
            };
        };
        let parent_origin = state
            .origin(parent_id)
            .unwrap_or_else(|| self.compute_origin_uncached(parent_id, state));
        let parent_clips = self
            .tree
            .get(parent_id)
            .is_some_and(|parent| parent.clips_overflow());
        let scroll_offset = if parent_clips && parent_id != self.root {
            self.scroll.get(parent_id)
        } else {
            PhysicalPoint::default()
        };
        let sticky = sticky_offset_for(self.tree, id, &fragment, self.scroll);
        let mut origin = PhysicalPoint {
            x: parent_origin.x + fragment.border_rect.x - scroll_offset.x + sticky.x,
            y: parent_origin.y + fragment.border_rect.y - scroll_offset.y + sticky.y,
        };
        if fragment.is_fixed_position() && parent_id == self.root {
            origin.x += self.root_scroll.x;
            origin.y += self.root_scroll.y;
        }
        self.transform_paint_origin(id, origin)
    }

    // A transform that is not a pure translation cannot carry a subpixel paint offset.
    fn transform_paint_origin(&self, id: FragmentId, origin: PhysicalPoint) -> PhysicalPoint {
        match self.tree.transform(id) {
            Some([a, b, c, d, _, _]) if [a, b, c, d] != [1.0, 0.0, 0.0, 1.0] => PhysicalPoint {
                x: snap_to_pixel(origin.x),
                y: snap_to_pixel(origin.y),
            },
            _ => origin,
        }
    }

    fn cached_facts(
        &mut self,
        id: FragmentId,
        key: StyleKey,
        state: &mut FragmentState,
        compute: impl FnOnce() -> u16,
    ) -> u16 {
        if let Some(cache) = self.cache.as_deref_mut() {
            let slot = dense_slot(&mut cache.entries, id.index() as usize);
            if slot.key == key && key != StyleKey::default() {
                state.set_style_facts(id, slot.facts);
                return slot.facts;
            }
            let facts = compute();
            *slot = StyleCacheEntry { key, facts };
            state.set_style_facts(id, facts);
            return facts;
        }
        let facts = compute();
        state.set_style_facts(id, facts);
        facts
    }

    fn style_facts(
        &mut self,
        id: FragmentId,
        fragment: &Fragment,
        state: &mut FragmentState,
    ) -> u16 {
        if let Some(facts) = state.style_facts(id) {
            return facts;
        }
        let positioned = fragment.is_positioned();
        let clips_overflow = fragment.clips_overflow();
        let facts = match (fragment.node_id, self.styles) {
            (Some(node), Some(styles)) => styles.doc.with_computed_style(node, |cv| {
                let key = StyleKey::element(cv, positioned, clips_overflow);
                self.cached_facts(id, key, state, || {
                    compute_style_facts(cv, positioned, clips_overflow)
                })
            }),
            (None, Some(styles)) => match styles.pseudo(self.tree, fragment) {
                Some(pseudo) => {
                    state.set_pseudo_origin(id, Some(pseudo.origin));
                    let key = StyleKey::pseudo(
                        fragment.box_id,
                        pseudo.origin,
                        positioned,
                        clips_overflow,
                    );
                    Some(self.cached_facts(id, key, state, || {
                        compute_style_facts(&pseudo.style, positioned, clips_overflow)
                    }))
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
        state.set_style_facts(id, facts);
        facts
    }

    fn pseudo_origin_for(
        &mut self,
        id: FragmentId,
        fragment: &Fragment,
        state: &mut FragmentState,
    ) -> Option<NodeId> {
        if let Some(cached) = state.pseudo_origin(id) {
            return cached;
        }
        self.style_facts(id, fragment, state);
        state.pseudo_origin(id).flatten()
    }

    fn resolve_legacy_clip(
        &mut self,
        id: FragmentId,
        fragment: &Fragment,
        origin: PhysicalPoint,
        state: &mut FragmentState,
    ) -> Option<PhysicalRect> {
        if self.style_facts(id, fragment, state) & FACT_ABS_CLIP == 0 {
            return None;
        }
        let clip = self.styles?.with_style(self.tree, fragment, |cv| {
            let ClipRectOrAuto::Rect(rect) = &cv.get_effects().clip else {
                return None;
            };
            let resolve = |component: &LengthOrAuto, fallback: f32| match component {
                LengthOrAuto::Auto => fallback,
                LengthOrAuto::LengthPercentage(length) => length.px(),
            };
            let width = fragment.border_rect.width;
            let height = fragment.border_rect.height;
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
        id: FragmentId,
        fragment: &Fragment,
        origin: PhysicalPoint,
        scratch: &mut PlanScratch,
    ) -> Option<PhysicalRect> {
        if !fragment.is_positioned() {
            return None;
        }
        match scratch.state.legacy_clip_state(id) {
            LEGACY_PRESENT => return scratch.state.legacy_clip_rect(id),
            LEGACY_ABSENT => return None,
            _ => {}
        }
        let rect = self.resolve_legacy_clip(id, fragment, origin, &mut scratch.state);
        scratch.state.set_legacy_clip(id, rect);
        rect
    }

    fn overflow_clip_axes(
        &mut self,
        id: FragmentId,
        fragment: &Fragment,
        state: &mut FragmentState,
    ) -> (bool, bool) {
        if !fragment.clips_overflow() {
            return (false, false);
        }
        let facts = self.style_facts(id, fragment, state);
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

    fn clips_both_axes(
        &mut self,
        id: FragmentId,
        fragment: &Fragment,
        state: &mut FragmentState,
    ) -> bool {
        let (clip_x, clip_y) = self.overflow_clip_axes(id, fragment, state);
        clip_x && clip_y
    }

    fn clip_info_for(
        &mut self,
        id: FragmentId,
        origin: PhysicalPoint,
        scratch: &mut PlanScratch,
    ) -> ClipInfo {
        if let Some(info) = scratch.state.clip_info(id) {
            return info;
        }
        let Some(fragment) = self.tree.get(id).copied() else {
            let info = ClipInfo {
                rect: PhysicalRect::default(),
                radii: (self.clip_radii)(id),
            };
            scratch.state.set_clip_info(id, info);
            return info;
        };
        let overflow = if fragment.clips_overflow() {
            let rect = open_unclipped_axes(
                absolute_padding_rect(self.tree, &fragment, origin),
                self.overflow_clip_axes(id, &fragment, &mut scratch.state),
            );
            Some(ClipInfo {
                rect,
                radii: (self.clip_radii)(id),
            })
        } else {
            None
        };
        let legacy = self
            .legacy_clip_for(id, &fragment, origin, scratch)
            .map(legacy_clip_info);
        let info = match (overflow, legacy) {
            (Some(overflow), Some(legacy)) => overflow.intersect(legacy),
            (Some(overflow), None) => overflow,
            (None, Some(legacy)) => legacy,
            (None, None) => ClipInfo {
                rect: absolute_padding_rect(self.tree, &fragment, origin),
                radii: (self.clip_radii)(id),
            },
        };
        scratch.state.set_clip_info(id, info);
        info
    }

    fn foreground_clip(
        &mut self,
        clip: Option<ClipInfo>,
        id: FragmentId,
        origin: PhysicalPoint,
        scratch: &mut PlanScratch,
    ) -> Option<ClipInfo> {
        let Some(fragment) = self.tree.get(id).copied() else {
            return clip;
        };
        let clips_overflow = fragment.clips_overflow();
        let legacy = self.legacy_clip_for(id, &fragment, origin, scratch);
        if !clips_overflow && legacy.is_none() {
            return clip;
        }
        let own = self.clip_info_for(id, origin, scratch);
        Some(match clip {
            Some(outer) => outer.intersect(own),
            None => own,
        })
    }

    fn has_lines(&self, fragment: &Fragment) -> bool {
        !self.tree.lines_for(fragment).is_empty()
            || matches!(fragment.payload(), FragmentPayload::LineRange { .. })
    }

    fn emit_context(
        &mut self,
        id: FragmentId,
        origin: PhysicalPoint,
        clip: Option<ClipInfo>,
        root_phase: PaintPhase,
        plan: &mut StackingPlan,
        scratch: &mut PlanScratch,
    ) {
        let Some(fragment) = self.tree.get(id).copied() else {
            return;
        };
        let (in_fixed, transformed) = scratch.state.flags(id).unwrap_or((
            fragment.is_fixed_position(),
            self.tree.transform(id).is_some(),
        ));
        let legacy_clip = self.legacy_clip_for(id, &fragment, origin, scratch);
        if legacy_clip.is_some_and(rect_is_empty) {
            plan.culled_count += 1;
            return;
        }
        let entry_clip = with_legacy_clip(clip, legacy_clip);
        let visible = transformed || self.is_visible(id, &fragment, origin, &mut scratch.state);
        let z_index = fragment.z_index(self.tree).unwrap_or(0);
        let outline_base = scratch.outline_entries.len();
        if visible {
            let entry = PaintEntry {
                fragment_id: id,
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
            if self.clips_both_axes(id, &fragment, &mut scratch.state) {
                return;
            }
        }
        let mut buckets = scratch.take_buckets();
        let skips_contents = fragment.skips_contents();
        if !skips_contents && self.has_lines(&fragment) {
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
        if let Some(first) = fragment.first_child.filter(|_| !skips_contents) {
            let clip_ancestor = if fragment.clips_overflow() {
                Some(id)
            } else {
                scratch.state.clip_parent(id)
            };
            let parent_clip = self.children_clip(id, &fragment, origin, clip, legacy_clip, scratch);
            let parent_scroll = self.child_scroll_offset(id, fragment.clips_overflow());
            let parent_is_flex_or_grid = self.is_flex_or_grid(id, &fragment, &mut scratch.state);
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
            self.push_children(&mut scratch.pending, id, origin, template);
            self.collect_scope(&mut buckets, plan, scratch);
        }
        self.emit_buckets(buckets, plan, scratch, outline_base);
        self.flush_outlines(plan, scratch, outline_base);
    }

    fn push_children(
        &self,
        pending: &mut Vec<PendingFragment>,
        parent_id: FragmentId,
        parent_origin: PhysicalPoint,
        template: PendingFragment,
    ) {
        let Some(first) = self
            .tree
            .get(parent_id)
            .and_then(|fragment| fragment.first_child)
        else {
            return;
        };
        let index = self
            .cache
            .as_ref()
            .and_then(|cache| cache.index.as_ref())
            .and_then(|index| index.parents.get(&parent_id));
        if let Some(index) = index {
            let top = self.viewport_clip.y - parent_origin.y;
            let bottom = top + self.viewport_clip.height;
            if let Some((lo, hi)) = index.range(top, bottom) {
                for slot in (lo..=hi).rev() {
                    let mut item = template;
                    item.id = index.spans[slot].id;
                    item.siblings_pushed = true;
                    pending.push(item);
                }
            }
            return;
        }
        let mut item = template;
        item.id = first;
        item.siblings_pushed = false;
        pending.push(item);
    }

    fn collect_scope(
        &mut self,
        main: &mut ContextBuckets,
        plan: &mut StackingPlan,
        scratch: &mut PlanScratch,
    ) {
        while let Some(pending) = scratch.pending.pop() {
            let Some(child) = self.tree.get(pending.id).copied() else {
                continue;
            };
            if !pending.siblings_pushed {
                if let Some(sibling) = child.next_sibling {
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
            let (origin, clip, own_transformed) = self.child_state(&pending, &child);
            let transformed = pending.ancestor_transformed || own_transformed;
            let in_fixed = pending.ancestor_in_fixed || child.is_fixed_position();
            let skips_contents = child.skips_contents();
            let has_children = !skips_contents && child.first_child.is_some();
            if child.is_stacking_context() {
                let legacy_clip = self.legacy_clip_for(pending.id, &child, origin, scratch);
                if legacy_clip.is_some_and(rect_is_empty) {
                    plan.culled_count += 1;
                    continue;
                }
                self.record_fragment(
                    pending.id,
                    origin,
                    pending.clip_ancestor,
                    in_fixed,
                    transformed,
                    scratch,
                );
                let clip = with_legacy_clip(clip, legacy_clip);
                let z_index = child.z_index(self.tree);
                let z = z_index.unwrap_or(0);
                let phase = if child.is_positioned() || z_index.is_some() {
                    PaintPhase::Positioned
                } else {
                    PaintPhase::BackgroundAndBorders
                };
                let item = ContextItem {
                    id: pending.id,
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
            let visible =
                transformed || self.is_visible(pending.id, &child, origin, &mut scratch.state);
            if !visible {
                if !has_children || self.clips_both_axes(pending.id, &child, &mut scratch.state) {
                    plan.culled_count += 1;
                    continue;
                }
            }
            let legacy_clip = self.legacy_clip_for(pending.id, &child, origin, scratch);
            if legacy_clip.is_some_and(rect_is_empty) {
                plan.culled_count += 1;
                continue;
            }
            self.record_fragment(
                pending.id,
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
            let child_clip_ancestor = if child.clips_overflow() {
                Some(pending.id)
            } else {
                pending.clip_ancestor
            };
            if child.is_positioned() || child.is_float() {
                self.collect_pseudo_child(
                    pending.id,
                    &child,
                    origin,
                    clip,
                    legacy_clip,
                    visible,
                    in_fixed,
                    transformed,
                    pending.group,
                    child_clip_ancestor,
                    main,
                    scratch,
                );
                continue;
            }
            let parent_is_flex_or_grid = pending.parent_is_flex_or_grid;
            let inline_like = child.is_inline_level() || parent_is_flex_or_grid;
            let atomic = inline_like
                && (parent_is_flex_or_grid
                    || self.style_facts(pending.id, &child, &mut scratch.state)
                        & FACT_ATOMIC_INLINE
                        != 0);
            let background = ContextItem {
                id: pending.id,
                origin,
                clip,
                z_index: 0,
                phase: PaintPhase::BackgroundAndBorders,
                is_stacking_context: false,
                pseudo_group: NO_PSEUDO_GROUP,
                visible,
                transformed,
            };
            let lines = if visible && !skips_contents && self.has_lines(&child) {
                let fg_clip = self.foreground_clip(clip, pending.id, origin, scratch);
                Some(ContextItem {
                    id: pending.id,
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
                    match pending.group {
                        Some(index) => scratch.groups[index].foreground.push(item),
                        None => main.foreground.push(item),
                    }
                }
                if let (Some(index), Some(lines)) = (group_index, lines) {
                    scratch.groups[index].foreground.push(lines);
                }
                group_index.or(pending.group)
            } else {
                if visible {
                    self.push_local_item(
                        main,
                        scratch,
                        pending.group,
                        child.is_inline_level(),
                        background,
                        lines,
                    );
                }
                pending.group
            };
            if let Some(first_child) = child.first_child.filter(|_| !skips_contents) {
                let child_clip =
                    self.children_clip(pending.id, &child, origin, clip, legacy_clip, scratch);
                let child_scroll = self.child_scroll_offset(pending.id, child.clips_overflow());
                let child_is_flex_or_grid =
                    self.is_flex_or_grid(pending.id, &child, &mut scratch.state);
                let template = PendingFragment {
                    id: first_child,
                    parent_id: pending.id,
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
                self.push_children(&mut scratch.pending, pending.id, origin, template);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn collect_pseudo_child(
        &mut self,
        id: FragmentId,
        child: &Fragment,
        origin: PhysicalPoint,
        clip: Option<ClipInfo>,
        legacy_clip: Option<PhysicalRect>,
        visible: bool,
        in_fixed: bool,
        transformed: bool,
        parent_group: Option<usize>,
        clip_ancestor: Option<FragmentId>,
        main: &mut ContextBuckets,
        scratch: &mut PlanScratch,
    ) {
        let skips_contents = child.skips_contents();
        let has_children = !skips_contents && child.first_child.is_some();
        let needs_group = has_children || (visible && !skips_contents && self.has_lines(child));
        let group_index = if needs_group {
            Some(scratch.alloc_group())
        } else {
            None
        };
        if visible || group_index.is_some() {
            let phase = if child.is_positioned() {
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
            if child.is_positioned() {
                main.zero.push(item);
            } else if let Some(group) = parent_group {
                scratch.groups[group].floats.push(item);
            } else {
                main.floats.push(item);
            }
        }
        let Some(group_index) = group_index else {
            return;
        };
        if visible && !skips_contents && self.has_lines(child) {
            let fg_clip = self.foreground_clip(clip, id, origin, scratch);
            scratch.groups[group_index].foreground.push(ContextItem {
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
        if let Some(first_child) = child.first_child.filter(|_| !skips_contents) {
            let child_clip = self.children_clip(id, child, origin, clip, legacy_clip, scratch);
            let child_scroll = self.child_scroll_offset(id, child.clips_overflow());
            let child_is_flex_or_grid = self.is_flex_or_grid(id, child, &mut scratch.state);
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
            self.push_children(&mut scratch.pending, id, origin, template);
        }
    }

    fn children_clip(
        &mut self,
        id: FragmentId,
        fragment: &Fragment,
        origin: PhysicalPoint,
        clip: Option<ClipInfo>,
        legacy_clip: Option<PhysicalRect>,
        scratch: &mut PlanScratch,
    ) -> Option<ClipInfo> {
        if !fragment.clips_overflow() && legacy_clip.is_none() {
            return clip;
        }
        let own = self.clip_info_for(id, origin, scratch);
        Some(match clip {
            Some(outer) => outer.intersect(own),
            None => own,
        })
    }

    fn child_scroll_offset(&self, parent_id: FragmentId, clips_overflow: bool) -> PhysicalPoint {
        if clips_overflow && parent_id != self.root {
            self.scroll.get(parent_id)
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
        let bucket = match group {
            Some(index) => &mut scratch.groups[index],
            None => main,
        };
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
        buckets.negative.sort_by_key(|item| item.z_index);
        self.emit_items(&mut buckets.negative, plan, scratch, outline_base);
        self.emit_items(&mut buckets.blocks, plan, scratch, outline_base);
        self.emit_items(&mut buckets.floats, plan, scratch, outline_base);
        self.emit_items(&mut buckets.foreground, plan, scratch, outline_base);
        self.emit_items(&mut buckets.zero, plan, scratch, outline_base);
        buckets.positive.sort_by_key(|item| item.z_index);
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
        let id = entry.fragment_id;
        let head = self.frame_head(id, scratch);
        let extra_clip = entry.phase == PaintPhase::ForegroundAndLines
            && self
                .tree
                .get(id)
                .is_some_and(|fragment| fragment.clips_overflow());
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
        let id = entry.fragment_id;
        scratch.state.materialize(head, &mut scratch.frames_scratch);
        let desired_len = scratch.frames_scratch.len() + usize::from(extra_clip);
        let common = self.common_frame_prefix(&scratch.frames_scratch, id, extra_clip, desired_len);
        while self.active_frames.len() > common {
            let frame = self.active_frames.pop().expect("active frame");
            self.emit_end_marker(plan, frame);
        }
        for index in common..desired_len {
            let frame = if index < scratch.frames_scratch.len() {
                scratch.frames_scratch[index]
            } else {
                FrameSpec::Clip(id)
            };
            self.emit_begin_marker(plan, frame, scratch);
            self.active_frames.push(frame);
        }
        plan.entries.push(entry);
    }

    fn is_flex_or_grid(
        &mut self,
        id: FragmentId,
        fragment: &Fragment,
        state: &mut FragmentState,
    ) -> bool {
        self.style_facts(id, fragment, state) & FACT_FLEX_OR_GRID != 0
    }

    fn is_visible(
        &mut self,
        id: FragmentId,
        fragment: &Fragment,
        origin: PhysicalPoint,
        state: &mut FragmentState,
    ) -> bool {
        let ink = absolute_ink_rect(self.tree, fragment, origin);
        rects_intersect(ink, self.viewport_clip)
            || self.style_facts(id, fragment, state) & FACT_REACHES_OUT != 0
    }

    fn has_outline(
        &mut self,
        id: FragmentId,
        fragment: &Fragment,
        state: &mut FragmentState,
    ) -> bool {
        self.style_facts(id, fragment, state) & FACT_HAS_OUTLINE != 0
    }

    fn has_clip_path(&self, fragment: &Fragment) -> bool {
        use style::values::computed::basic_shape::ClipPath;
        self.styles
            .and_then(|styles| {
                styles.with_style(self.tree, fragment, |cv| {
                    !matches!(cv.get_svg().clip_path, ClipPath::None)
                })
            })
            .unwrap_or(false)
    }

    fn schedule_outline(&mut self, entry: &PaintEntry, scratch: &mut PlanScratch) {
        if entry.phase == PaintPhase::ForegroundAndLines {
            return;
        }
        let Some(fragment) = self.tree.get(entry.fragment_id).copied() else {
            return;
        };
        if !self.has_outline(entry.fragment_id, &fragment, &mut scratch.state) {
            return;
        }
        let mut outline = *entry;
        outline.phase = PaintPhase::Outline;
        let head = self.frame_head(entry.fragment_id, scratch);
        let base_head = if self.has_clip_path(&fragment) {
            scratch
                .state
                .head_without_own_effect(head, entry.fragment_id)
        } else {
            head
        };
        scratch.outline_entries.push(ScheduledOutline {
            entry: outline,
            base_head,
        });
    }

    fn flush_outlines(&mut self, plan: &mut StackingPlan, scratch: &mut PlanScratch, base: usize) {
        let scheduled: Vec<ScheduledOutline> = scratch.outline_entries.drain(base..).collect();
        for outline in scheduled {
            self.push_paint_entry_with_head(plan, outline.entry, outline.base_head, false, scratch);
        }
    }

    fn inline_decoration_bounds(
        &self,
        fragment_id: FragmentId,
        origin: PhysicalPoint,
        node: NodeId,
    ) -> Option<PhysicalRect> {
        let fragment = self.tree.get(fragment_id)?;
        let mut bounds: Option<PhysicalRect> = None;
        for line in self.tree.lines_for(fragment) {
            for item in self.tree.line_items(line) {
                let LineItem::InlineBoxDecoration {
                    node_id: Some(id),
                    rect: local,
                    margin_offset_x,
                    ..
                } = item
                else {
                    continue;
                };
                if *id != node {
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
        id: FragmentId,
        extra_clip: bool,
        desired_len: usize,
    ) -> usize {
        let mut common = 0;
        while common < self.active_frames.len() && common < desired_len {
            let desired = if common < base.len() {
                base[common]
            } else if extra_clip {
                FrameSpec::Clip(id)
            } else {
                break;
            };
            if self.active_frames[common] != desired {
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
                    fragment_id,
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
                        self.tree.get(fallback).map(|frag| PhysicalRect {
                            x: fallback_origin.x,
                            y: fallback_origin.y,
                            width: frag.border_rect.width,
                            height: frag.border_rect.height,
                        })
                    })
                    .map(PhysicalRect::pixel_snapped);
                ScopeMarkerKind::BeginEffectScope {
                    fragment_id: fragment,
                    abs_origin,
                    node_id: Some(node),
                    border_rect,
                }
            }
            FrameSpec::Clip(fragment_id) => {
                let origin = self.origin_for(fragment_id, scratch);
                let info = self.clip_info_for(fragment_id, origin, scratch);
                ScopeMarkerKind::BeginClip {
                    fragment_id,
                    rect: info.rect,
                    radii: info.radii,
                }
            }
            FrameSpec::LegacyClip(fragment_id) => {
                let origin = self.origin_for(fragment_id, scratch);
                let fragment = self.tree.get(fragment_id).copied();
                let legacy = fragment.and_then(|fragment| {
                    self.legacy_clip_for(fragment_id, &fragment, origin, scratch)
                });
                let rect = match legacy {
                    Some(rect) => rect,
                    None => self.clip_info_for(fragment_id, origin, scratch).rect,
                };
                ScopeMarkerKind::BeginClip {
                    fragment_id,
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
            } => ScopeMarkerKind::EndEffectScope { fragment_id },
            FrameSpec::Clip(fragment_id) | FrameSpec::LegacyClip(fragment_id) => {
                ScopeMarkerKind::EndClip { fragment_id }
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
        child: &Fragment,
    ) -> (PhysicalPoint, Option<ClipInfo>, bool) {
        let sticky = sticky_offset_for(self.tree, pending.id, child, self.scroll);
        let mut origin = PhysicalPoint {
            x: pending.parent_origin.x + child.border_rect.x - pending.parent_scroll.x + sticky.x,
            y: pending.parent_origin.y + child.border_rect.y - pending.parent_scroll.y + sticky.y,
        };
        if child.is_fixed_position() && pending.parent_id == self.root {
            origin.x += self.root_scroll.x;
            origin.y += self.root_scroll.y;
        }
        let transform = self.tree.transform(pending.id);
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
        fragment_id: item.id,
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

fn sticky_offset_for(
    tree: &FragmentTree,
    id: FragmentId,
    fragment: &Fragment,
    scroll: &ScrollState,
) -> PhysicalPoint {
    if matches!(fragment.payload(), FragmentPayload::Sticky(_)) {
        compute_sticky_offset(tree, id, scroll)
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

fn absolute_ink_rect(
    tree: &FragmentTree,
    fragment: &Fragment,
    origin: PhysicalPoint,
) -> PhysicalRect {
    let ink = fragment.ink_overflow(tree);
    if ink.width <= 0.0 || ink.height <= 0.0 {
        return PhysicalRect {
            x: origin.x,
            y: origin.y,
            width: fragment.border_rect.width,
            height: fragment.border_rect.height,
        };
    }
    let (dx, dy) = if ink == fragment.border_rect {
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

fn absolute_padding_rect(
    tree: &FragmentTree,
    fragment: &Fragment,
    origin: PhysicalPoint,
) -> PhysicalRect {
    let padding = fragment.padding_rect(tree);
    PhysicalRect {
        x: origin.x + padding.x - fragment.border_rect.x,
        y: origin.y + padding.y - fragment.border_rect.y,
        width: padding.width,
        height: padding.height,
    }
    .pixel_snapped()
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

fn union_rect(a: PhysicalRect, b: PhysicalRect) -> PhysicalRect {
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

fn intersect_rect(a: PhysicalRect, b: PhysicalRect) -> PhysicalRect {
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

pub(crate) fn rects_intersect(a: PhysicalRect, b: PhysicalRect) -> bool {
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
        plan.entries.iter().map(|entry| entry.fragment_id).collect()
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
            .find(|entry| entry.fragment_id == hoisted)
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
            .map(|entry| (entry.fragment_id, entry.phase))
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
            .find(|entry| entry.fragment_id == child_id)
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
            .find(|entry| entry.fragment_id == fixed)
            .expect("fixed entry");
        let normal_entry = plan
            .entries
            .iter()
            .find(|entry| entry.fragment_id == normal)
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
            .position(|kind| matches!(kind, ScopeMarkerKind::BeginClip { fragment_id, .. } if *fragment_id == clipper))
            .expect("clip begin");
        let begin_effect = markers
            .iter()
            .position(|kind| matches!(kind, ScopeMarkerKind::BeginEffectScope { fragment_id, .. } if *fragment_id == transformed))
            .expect("effect begin");
        let end_effect = markers
            .iter()
            .position(|kind| matches!(kind, ScopeMarkerKind::EndEffectScope { fragment_id } if *fragment_id == transformed))
            .expect("effect end");
        let end_clip = markers
            .iter()
            .position(|kind| matches!(kind, ScopeMarkerKind::EndClip { fragment_id } if *fragment_id == clipper))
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
            .find(|entry| entry.fragment_id == static_high)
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
            .find(|entry| entry.fragment_id == inside)
            .expect("inside entry");
        assert_eq!(entry.clip_radii, radii);
        assert!(plan.scope_markers.iter().any(|marker| matches!(
            marker.kind,
            ScopeMarkerKind::BeginClip { fragment_id, radii: marker_radii, .. }
                if fragment_id == clipper && marker_radii == radii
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
                entry.fragment_id == block && entry.phase == PaintPhase::ForegroundAndLines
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
            .position(|entry| entry.fragment_id != layout.fragments().root().unwrap())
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
            .position(|entry| entry.fragment_id == abs_fragment)
            .expect("abs entry");
        let opacity_begin = plan
            .scope_markers
            .iter()
            .position(|marker| {
                matches!(marker.kind, ScopeMarkerKind::BeginEffectScope { fragment_id, .. }
                    if fragment_id != abs_fragment)
            })
            .expect("opacity scope begin");
        let opacity_fragment = match plan.scope_markers[opacity_begin].kind {
            ScopeMarkerKind::BeginEffectScope { fragment_id, .. } => fragment_id,
            _ => unreachable!(),
        };
        let opacity_end = plan
            .scope_markers
            .iter()
            .position(|marker| {
                matches!(marker.kind, ScopeMarkerKind::EndEffectScope { fragment_id }
                    if fragment_id == opacity_fragment)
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
                .any(|entry| entry.fragment_id == shadow_fragment),
            "offscreen shadow reaching viewport must not be culled"
        );
        assert!(
            !plan
                .entries
                .iter()
                .any(|entry| entry.fragment_id == plain_fragment),
            "plain offscreen fragment is still culled"
        );
    }
}
