// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Anchor lookup for out-of-flow boxes: `anchor()`, `anchor-size()`, `position-area` and
//! `anchor-center`.

use std::collections::VecDeque;

use rustc_hash::FxHashMap;
use style::Atom;
use wave_dom::{Document, NodeId};

use crate::box_tree::BoxTree;
use crate::fc::LayoutCtx;
use crate::fragment::FragmentTree;
use crate::geometry::{Direction, PhysicalRect, PhysicalSize, WritingMode};
use crate::style_extract::{
    layout_length, AlignValue, AnchorArea, AnchorFn, AnchorFnKind, AnchorRare, AnchorSide,
    AnchorSizeKind, AreaTrack, BoxStyle, LengthPctAuto,
};
use crate::{BoxId, DenseBits, FragmentId};

pub(crate) const MAX_ANCHORS_PER_NAME: usize = 4096;

/// One box that names an anchor.
#[derive(Clone, Copy)]
struct AnchorEntry {
    box_id: BoxId,
    node_id: NodeId,
    /// The box whose padding box is this anchor's containing block.
    cb_box: BoxId,
    /// The nearest element whose `anchor-scope` covers this name.
    scope_box: Option<BoxId>,
}

/// Anchor names of one box tree, in tree order. Built once per layout.
#[derive(Default)]
pub(crate) struct AnchorMap {
    by_name: FxHashMap<Atom, FxHashMap<Option<NodeId>, VecDeque<AnchorEntry>>>,
    times: Vec<(u32, u32)>, // Preorder entry and exit stamps, by box index.
    around: DenseBits,      // The anchors, and all boxes with one in them.
    is_cut: bool,           // A name has more anchors than are in here.
}

impl AnchorMap {
    /// Whether anchors were left out. Which ones those are depends on the whole page, so the layout
    /// of any part of it can change with something elsewhere.
    pub(crate) fn is_cut(&self) -> bool {
        self.is_cut
    }

    pub(super) fn is_around_anchor(&self, id: BoxId) -> bool {
        self.around.contains(id.index())
    }

    fn note_around(&mut self, boxes: &BoxTree, id: BoxId) {
        let mut current = Some(id);
        while let Some(id) = current.filter(|&id| self.around.insert(id.index())) {
            current = boxes.get(id).and_then(|node| node.parent);
        }
    }

    /// Walk the box tree once, in pre-order, recording every anchor and the scope around it.
    pub(crate) fn build(doc: Option<&Document>, boxes: &BoxTree) -> Self {
        let mut map = Self::default();
        let Some(root) = boxes.root() else {
            return map;
        };
        let mut cbs: Vec<BoxId> = Vec::new();
        let mut scopes: Vec<(BoxId, bool, &[Atom])> = Vec::new();
        let mut stack: Vec<(BoxId, bool)> = vec![(root, false)];
        let mut kids: Vec<BoxId> = Vec::new();
        let mut timer = 0u32;
        while let Some((box_id, leaving)) = stack.pop() {
            if leaving {
                let index = box_id.index() as usize;
                if map.times.len() <= index {
                    map.times.resize(index + 1, (0, 0));
                }
                map.times[index].1 = timer;
                timer = timer.saturating_add(1);
                if boxes.style(box_id).is_some_and(|style| style.is_abs_cb()) {
                    cbs.pop();
                }
                if scopes.last().is_some_and(|(id, _, _)| *id == box_id) {
                    scopes.pop();
                }
                continue;
            }
            let Some(node) = boxes.get(box_id) else {
                continue;
            };
            let index = box_id.index() as usize;
            if map.times.len() <= index {
                map.times.resize(index + 1, (0, 0));
            }
            map.times[index].0 = timer;
            timer = timer.saturating_add(1);
            let style = boxes.style_by_id(node.style_id);
            if let Some(anchor) = style.anchor_rare() {
                if anchor.scope_all || !anchor.scope.is_empty() {
                    scopes.push((box_id, anchor.scope_all, &anchor.scope));
                }
                if let Some(node_id) = node.node_id {
                    let cb_box = cbs.last().copied().unwrap_or(root);
                    let tree_scope = doc.and_then(|doc| doc.containing_shadow_root_id(node_id));
                    for name in anchor.names.iter() {
                        let entry = AnchorEntry {
                            box_id,
                            node_id,
                            cb_box,
                            scope_box: scope_of(&scopes, name),
                        };
                        push_anchor(&mut map, tree_scope, name, entry);
                        map.note_around(boxes, box_id);
                    }
                }
            }
            stack.push((box_id, true));
            if style.is_abs_cb() {
                cbs.push(box_id);
            }
            kids.clear();
            kids.extend(boxes.children(box_id));
            kids.reverse();
            stack.extend(kids.iter().map(|&id| (id, false)));
        }
        map
    }
}

fn push_anchor(map: &mut AnchorMap, tree_scope: Option<NodeId>, name: &Atom, entry: AnchorEntry) {
    let list = map
        .by_name
        .entry(name.clone())
        .or_default()
        .entry(tree_scope)
        .or_default();
    let full = list.len() == MAX_ANCHORS_PER_NAME;
    if full {
        list.pop_front();
    }
    list.push_back(entry);
    if full {
        map.is_cut = true;
    }
}

fn scope_of(scopes: &[(BoxId, bool, &[Atom])], name: &Atom) -> Option<BoxId> {
    scopes
        .iter()
        .rev()
        .find_map(|(box_id, all, names)| (*all || names.contains(name)).then_some(*box_id))
}

/// One anchor's border box, relative to the containing block's padding box.
#[derive(Clone, Copy)]
struct AnchorBox {
    rect: PhysicalRect,
    mode: WritingMode,
    fragment: FragmentId,
}

/// An out-of-flow box's anchor functions, resolved against the anchors laid out so far.
pub(crate) struct Anchors {
    insets: [Option<LengthPctAuto>; 4],
    margins: [Option<LengthPctAuto>; 4],
    width: Option<LengthPctAuto>,
    height: Option<LengthPctAuto>,
    area: Option<AreaPlacement>,
    center: [Option<f32>; 2],
    fallback_center: [bool; 2],
    /// The default anchor's fragment and the axes it placed the box in: bit 0 horizontal.
    anchor: Option<FragmentId>,
    axes: u8,
}

impl Anchors {
    /// The style's own values, for a box that names no anchor or matches none.
    fn none() -> Self {
        Self {
            insets: [None; 4],
            margins: [None; 4],
            width: None,
            height: None,
            area: None,
            center: [None; 2],
            fallback_center: [false; 2],
            anchor: None,
            axes: 0,
        }
    }

    /// Resolve `style`'s anchor functions against the anchors laid out before `positioned`.
    pub(crate) fn resolve(
        ctx: &LayoutCtx<'_>,
        positioned: BoxId,
        cb_box: BoxId,
        cb_fragment: FragmentId,
        cb_padding: PhysicalRect,
        cb_size: PhysicalSize,
        style: &BoxStyle,
    ) -> Self {
        let mut out = Self::none();
        let Some(rare) = style.anchor_rare() else {
            return out;
        };
        let map = ctx
            .anchors
            .get_or_init(|| AnchorMap::build(ctx.doc, ctx.boxes));
        let cb_dir = ctx
            .boxes
            .style(cb_box)
            .map_or(Direction::Ltr, |style| style.direction);
        let positioned_scope = tree_scope(ctx.doc, ctx.boxes, positioned);
        let find = |name: &Atom| {
            find_anchor(
                ctx,
                map,
                cb_box,
                cb_fragment,
                cb_padding,
                name,
                positioned,
                positioned_scope,
            )
        };
        let default = rare.default_anchor.as_ref().and_then(&find);
        let default_frag = default.map(|anchor| anchor.fragment);
        let anchor_for = |f: &AnchorFn| match f.name.as_ref() {
            Some(name) => find(name),
            None => default,
        };
        for index in 0..4 {
            if let Some(f) = rare.insets[index].as_ref() {
                let anchor = anchor_for(f);
                if default_frag.is_some() && anchor.map(|a| a.fragment) == default_frag {
                    out.axes |= if index == 1 || index == 3 { 1 } else { 2 };
                }
                out.insets[index] = Some(inset_value(&anchor, f, index, cb_size, cb_dir));
            }
        }
        for index in 0..4 {
            if let Some(f) = rare.margins[index].as_ref() {
                let anchor = anchor_for(f);
                let initial = LengthPctAuto::Px(0.0);
                let horizontal = index == 1 || index == 3;
                let value = size_value(&anchor, f, horizontal, initial, style.writing_mode);
                out.margins[index] = Some(value);
            }
        }
        for (index, f) in rare.sizes.iter().enumerate() {
            let Some(f) = f.as_ref() else {
                continue;
            };
            let anchor = anchor_for(f);
            let value = size_value(
                &anchor,
                f,
                index == 0,
                LengthPctAuto::Auto,
                style.writing_mode,
            );
            if index == 0 {
                out.width = Some(value);
            } else {
                out.height = Some(value);
            }
        }
        if let Some(anchor) = default {
            let center = [
                anchor.rect.x + anchor.rect.width * 0.5,
                anchor.rect.y + anchor.rect.height * 0.5,
            ];
            if rare.justify_anchor_center {
                out.center[0] = Some(center[0]);
                out.axes |= 1;
            }
            if rare.align_anchor_center {
                out.center[1] = Some(center[1]);
                out.axes |= 2;
            }
            if let Some(area) = rare.area {
                out.area = Some(area_placement(area, &anchor, cb_size, style, rare, center));
                out.axes |= 3;
            }
            out.anchor = Some(anchor.fragment);
        } else {
            out.fallback_center = [rare.justify_anchor_center, rare.align_anchor_center];
        }
        out.finish();
        out
    }

    /// Force the anchored axes to zero insets and margins, so only the anchor places the box.
    fn finish(&mut self) {
        if self.area.is_some() {
            self.insets = [Some(LengthPctAuto::Px(0.0)); 4];
            self.margins = [Some(LengthPctAuto::Px(0.0)); 4];
        }
        for axis in 0..2 {
            if self.center[axis].is_none() {
                continue;
            }
            let (start, end) = if axis == 0 { (3, 1) } else { (0, 2) };
            self.insets[start] = Some(LengthPctAuto::Px(0.0));
            self.insets[end] = Some(LengthPctAuto::Px(0.0));
            self.margins[start] = Some(LengthPctAuto::Px(0.0));
            self.margins[end] = Some(LengthPctAuto::Px(0.0));
        }
    }

    /// The insets to lay out with: the style's own, with resolved anchor functions.
    pub(crate) fn insets(&self, style: [LengthPctAuto; 4]) -> [LengthPctAuto; 4] {
        let mut out = style;
        for (slot, value) in out.iter_mut().zip(self.insets) {
            if let Some(value) = value {
                *slot = value;
            }
        }
        out
    }

    /// The margins to lay out with: the style's own, with resolved anchor functions.
    pub(crate) fn margins(&self, style: [LengthPctAuto; 4]) -> [LengthPctAuto; 4] {
        let mut out = style;
        for (slot, value) in out.iter_mut().zip(self.margins) {
            if let Some(value) = value {
                *slot = value;
            }
        }
        out
    }

    pub(crate) fn width(&self, style: LengthPctAuto) -> LengthPctAuto {
        self.width.unwrap_or(style)
    }

    pub(crate) fn height(&self, style: LengthPctAuto) -> LengthPctAuto {
        self.height.unwrap_or(style)
    }

    /// Whether the axis may stretch between its insets.
    pub(crate) fn stretches(&self, horizontal: bool) -> bool {
        let axis = usize::from(!horizontal);
        self.area.is_none() && self.center[axis].is_none()
    }

    pub(crate) fn area(&self) -> Option<&AreaPlacement> {
        self.area.as_ref()
    }

    /// The anchor's center on one axis, when `anchor-center` places the box there.
    pub(crate) fn center(&self, horizontal: bool) -> Option<f32> {
        self.center[usize::from(!horizontal)]
    }

    /// Whether `anchor-center` fell back to centering because no anchor matched.
    pub(crate) fn fallback_center(&self, horizontal: bool) -> bool {
        self.fallback_center[usize::from(!horizontal)]
    }

    /// Axes whose auto insets and margins resolve to zero: bit 0 horizontal, bit 1 vertical.
    pub(crate) fn zero_axes(&self) -> u8 {
        let mut axes = 0u8;
        if self.area.is_some() {
            axes |= 0b11;
        }
        if self.center[0].is_some() {
            axes |= 0b01;
        }
        if self.center[1].is_some() {
            axes |= 0b10;
        }
        axes
    }

    /// The default anchor's fragment and the axes it placed the box in, when any.
    pub(crate) fn link(&self) -> Option<(FragmentId, u8)> {
        self.anchor
            .filter(|_| self.axes != 0)
            .map(|a| (a, self.axes))
    }
}

/// The `position-area` region, relative to the containing block's padding box.
pub(crate) struct AreaPlacement {
    container: [(f32, f32); 2],
    align: [AreaAlign; 2],
    center: [f32; 2],
    cb: [f32; 2],
}

impl AreaPlacement {
    /// The offset of a box of `size` from the containing block's padding box edge.
    pub(crate) fn x(&self, size: f32) -> f32 {
        clamp_into(
            place(self.container[0], size, self.align[0], self.center[0]),
            size,
            self.cb[0],
        )
    }

    pub(crate) fn y(&self, size: f32) -> f32 {
        clamp_into(
            place(self.container[1], size, self.align[1], self.center[1]),
            size,
            self.cb[1],
        )
    }
}

/// How the box aligns inside its `position-area` on one axis.
#[derive(Clone, Copy)]
enum AreaAlign {
    Start,
    Center,
    End,
    AnchorCenter,
}

fn place(container: (f32, f32), size: f32, align: AreaAlign, center: f32) -> f32 {
    match align {
        AreaAlign::Start => container.0,
        AreaAlign::Center => container.0 + (container.1 - size) * 0.5,
        AreaAlign::End => container.0 + container.1 - size,
        AreaAlign::AnchorCenter => center - size * 0.5,
    }
}

/// Shift an aligned box the smallest amount that keeps it inside the containing block.
/// The limit is the containing block, not the area, so a box that overflows its area stays put.
fn clamp_into(offset: f32, size: f32, extent: f32) -> f32 {
    offset.max(0.0).min((extent - size).max(0.0))
}

fn find_anchor(
    ctx: &LayoutCtx<'_>,
    map: &AnchorMap,
    cb_box: BoxId,
    cb_fragment: FragmentId,
    cb_padding: PhysicalRect,
    name: &Atom,
    positioned: BoxId,
    positioned_scope: Option<NodeId>,
) -> Option<AnchorBox> {
    for entry in map.by_name.get(name)?.get(&positioned_scope)?.iter().rev() {
        if !map.is_descendant_or_self(ctx.boxes, cb_box, entry.cb_box) {
            continue;
        }
        if let Some(scope) = entry.scope_box {
            if !map.is_descendant_or_self(ctx.boxes, scope, positioned) {
                continue;
            }
        }
        let Some(frag) = laid_out_fragment(ctx.fragments, entry.node_id) else {
            continue;
        };
        let Some(rect) = ctx.fragments.get(frag).map(|f| f.border_rect) else {
            continue;
        };
        let (x, y) = crate::fc::replaced_oof::fragment_origin_to(ctx, frag, cb_fragment);
        let mode = ctx
            .boxes
            .style(entry.box_id)
            .map_or(WritingMode::HorizontalTb, |style| style.writing_mode);
        return Some(AnchorBox {
            rect: PhysicalRect {
                x: x - cb_padding.x,
                y: y - cb_padding.y,
                width: rect.width,
                height: rect.height,
            },
            mode,
            fragment: frag,
        });
    }
    None
}

fn laid_out_fragment(fragments: &FragmentTree, node: NodeId) -> Option<FragmentId> {
    fragments
        .fragments_for_node(node)
        .first()
        .copied()
        .or_else(|| fragments.inline_fragment_for_node(node))
}

impl AnchorMap {
    /// Whether `box_id` is `ancestor` or inside it, from the preorder stamps.
    fn is_descendant_or_self(&self, boxes: &BoxTree, ancestor: BoxId, box_id: BoxId) -> bool {
        if ancestor == box_id {
            return true;
        }
        let (Some(&(a_in, a_out)), Some(&(b_in, b_out))) = (
            self.times.get(ancestor.index() as usize),
            self.times.get(box_id.index() as usize),
        ) else {
            return is_descendant_by_parent(boxes, ancestor, box_id);
        };
        if a_in == 0 || b_in == 0 {
            return is_descendant_by_parent(boxes, ancestor, box_id);
        }
        b_in > a_in && b_out <= a_out
    }
}

fn is_descendant_by_parent(boxes: &BoxTree, ancestor: BoxId, mut box_id: BoxId) -> bool {
    loop {
        if box_id == ancestor {
            return true;
        }
        let Some(parent) = boxes.get(box_id).and_then(|node| node.parent) else {
            return false;
        };
        box_id = parent;
    }
}

/// The shadow root holding `box_id`, or `None` for the document tree. With no document the two
/// scopes cannot be told apart, so every box shares one.
fn tree_scope(doc: Option<&Document>, boxes: &BoxTree, box_id: BoxId) -> Option<NodeId> {
    let node_id = boxes.get(box_id)?.node_id?;
    doc?.containing_shadow_root_id(node_id)
}

/// The used length of one inset: the resolved `anchor()`, or the property's fallback.
fn inset_value(
    anchor: &Option<AnchorBox>,
    f: &AnchorFn,
    index: usize,
    cb: PhysicalSize,
    dir: Direction,
) -> LengthPctAuto {
    let fallback = f.fallback.unwrap_or(LengthPctAuto::Auto);
    let (AnchorFnKind::Side(side), Some(anchor)) = (f.kind, anchor) else {
        return fallback;
    };
    match inset_offset(&anchor.rect, side, index, cb, dir) {
        Some(px) => LengthPctAuto::Px(px),
        None => fallback,
    }
}

/// The distance from the containing block edge of inset `index` (top, right, bottom, left)
/// to the anchor side `side`.
fn inset_offset(
    rect: &PhysicalRect,
    side: AnchorSide,
    index: usize,
    cb: PhysicalSize,
    dir: Direction,
) -> Option<f32> {
    let horizontal = matches!(index, 1 | 3);
    let lo = if horizontal { rect.x } else { rect.y };
    let hi = if horizontal {
        rect.x + rect.width
    } else {
        rect.y + rect.height
    };
    let coord = match side {
        AnchorSide::Top => {
            if horizontal {
                return None;
            }
            rect.y
        }
        AnchorSide::Bottom => {
            if horizontal {
                return None;
            }
            rect.y + rect.height
        }
        AnchorSide::Left => {
            if !horizontal {
                return None;
            }
            rect.x
        }
        AnchorSide::Right => {
            if !horizontal {
                return None;
            }
            rect.x + rect.width
        }
        AnchorSide::Inside => match index {
            0 => rect.y,
            1 => hi,
            2 => rect.y + rect.height,
            _ => rect.x,
        },
        AnchorSide::Outside => match index {
            0 => rect.y + rect.height,
            1 => rect.x,
            2 => rect.y,
            _ => rect.x + rect.width,
        },
        AnchorSide::Start | AnchorSide::SelfStart => {
            if horizontal && dir == Direction::Rtl {
                hi
            } else {
                lo
            }
        }
        AnchorSide::End | AnchorSide::SelfEnd => {
            if horizontal && dir == Direction::Rtl {
                lo
            } else {
                hi
            }
        }
        AnchorSide::Center => (lo + hi) * 0.5,
        AnchorSide::Percent(p) => lo + (hi - lo) * p,
    };
    Some(match index {
        0 => coord,
        1 => cb.width - coord,
        2 => cb.height - coord,
        _ => coord,
    })
}

/// The used length of one size or margin: the resolved `anchor-size()`, or the fallback.
fn size_value(
    anchor: &Option<AnchorBox>,
    f: &AnchorFn,
    horizontal: bool,
    initial: LengthPctAuto,
    mode: WritingMode,
) -> LengthPctAuto {
    let fallback = f.fallback.unwrap_or(initial);
    let (AnchorFnKind::Size(kind), Some(anchor)) = (f.kind, anchor) else {
        return fallback;
    };
    LengthPctAuto::Px(layout_length(anchor_size(anchor, kind, horizontal, mode)))
}

fn anchor_size(a: &AnchorBox, kind: AnchorSizeKind, horizontal: bool, mode: WritingMode) -> f32 {
    let vertical = a.mode.is_vertical();
    match kind {
        AnchorSizeKind::PropertyAxis => {
            if horizontal {
                a.rect.width
            } else {
                a.rect.height
            }
        }
        AnchorSizeKind::Width => a.rect.width,
        AnchorSizeKind::Height => a.rect.height,
        AnchorSizeKind::Block => {
            if vertical {
                a.rect.width
            } else {
                a.rect.height
            }
        }
        AnchorSizeKind::Inline => {
            if vertical {
                a.rect.height
            } else {
                a.rect.width
            }
        }
        AnchorSizeKind::SelfBlock => {
            if mode.is_vertical() {
                a.rect.width
            } else {
                a.rect.height
            }
        }
        AnchorSizeKind::SelfInline => {
            if mode.is_vertical() {
                a.rect.height
            } else {
                a.rect.width
            }
        }
    }
}

/// The `position-area` region of `anchor`, shrunk by the specified insets, and the box's
/// alignment inside it.
fn area_placement(
    area: AnchorArea,
    anchor: &AnchorBox,
    cb: PhysicalSize,
    style: &BoxStyle,
    rare: &AnchorRare,
    center: [f32; 2],
) -> AreaPlacement {
    let rect = anchor.rect;
    let (x0, x1) = track_range(area.inline_track, rect.x, rect.x + rect.width, cb.width);
    let (y0, y1) = track_range(area.block_track, rect.y, rect.y + rect.height, cb.height);
    let left = inset_px(style.inset()[3], cb.width);
    let right = inset_px(style.inset()[1], cb.width);
    let top = inset_px(style.inset()[0], cb.height);
    let bottom = inset_px(style.inset()[2], cb.height);
    let container = [
        (
            x0 + left.unwrap_or(0.0),
            (x1 - x0) - left.unwrap_or(0.0) - right.unwrap_or(0.0),
        ),
        (
            y0 + top.unwrap_or(0.0),
            (y1 - y0) - top.unwrap_or(0.0) - bottom.unwrap_or(0.0),
        ),
    ];
    let align = [
        area_align(
            style.justify_self(),
            rare.justify_anchor_center,
            area.inline_track,
            left.is_some(),
            right.is_some(),
        ),
        area_align(
            style.align_self(),
            rare.align_anchor_center,
            area.block_track,
            top.is_some(),
            bottom.is_some(),
        ),
    ];
    AreaPlacement {
        container,
        align,
        center,
        cb: [cb.width, cb.height],
    }
}

fn area_align(
    explicit: AlignValue,
    anchor_center: bool,
    track: AreaTrack,
    start_inset: bool,
    end_inset: bool,
) -> AreaAlign {
    if anchor_center {
        return AreaAlign::AnchorCenter;
    }
    match explicit {
        AlignValue::Center => return AreaAlign::Center,
        AlignValue::Start | AlignValue::Left | AlignValue::SelfStart => return AreaAlign::Start,
        AlignValue::End | AlignValue::Right | AlignValue::SelfEnd => return AreaAlign::End,
        _ => {}
    }
    // A single specified inset chooses the edge it is measured from.
    match (start_inset, end_inset) {
        (true, false) => return AreaAlign::Start,
        (false, true) => return AreaAlign::End,
        _ => {}
    }
    match track {
        AreaTrack::Center => AreaAlign::Center,
        AreaTrack::SpanAll => AreaAlign::AnchorCenter,
        AreaTrack::Start | AreaTrack::SpanStart => AreaAlign::End,
        AreaTrack::End | AreaTrack::SpanEnd => AreaAlign::Start,
    }
}

fn inset_px(value: LengthPctAuto, basis: f32) -> Option<f32> {
    value.resolve(Some(basis))
}

fn track_range(track: AreaTrack, lo: f32, hi: f32, extent: f32) -> (f32, f32) {
    match track {
        AreaTrack::Start => (0.0, lo),
        AreaTrack::SpanStart => (0.0, hi),
        AreaTrack::Center => (lo, hi),
        AreaTrack::End => (hi, extent),
        AreaTrack::SpanEnd => (lo, extent),
        AreaTrack::SpanAll => (0.0, extent),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::box_tree::{BoxKind, BoxTree};
    use crate::style_extract::BoxStyle;

    #[test]
    fn preorder_times_answer_descendant_queries() {
        let mut boxes = BoxTree::new();
        let root = boxes.alloc_box_with_style(BoxKind::Block, None, BoxStyle::default());
        let child = boxes.alloc_box_with_style(BoxKind::Block, None, BoxStyle::default());
        let grandchild = boxes.alloc_box_with_style(BoxKind::Block, None, BoxStyle::default());
        let sibling = boxes.alloc_box_with_style(BoxKind::Block, None, BoxStyle::default());
        boxes.append_child(root, child);
        boxes.append_child(child, grandchild);
        boxes.append_child(root, sibling);
        let map = AnchorMap::build(None, &boxes);
        assert!(map.is_descendant_or_self(&boxes, root, root));
        assert!(map.is_descendant_or_self(&boxes, root, grandchild));
        assert!(map.is_descendant_or_self(&boxes, child, grandchild));
        assert!(!map.is_descendant_or_self(&boxes, grandchild, root));
        assert!(!map.is_descendant_or_self(&boxes, child, sibling));
    }

    #[test]
    fn around_bits_track_insert_contains_and_clear() {
        let mut bits = DenseBits::default();
        let first = BoxId::from_index(0).expect("box id 0");
        let far = BoxId::from_index(200).expect("box id 200");
        let missing = BoxId::from_index(65).expect("box id 65");
        assert!(!bits.contains(first.index()));
        assert!(bits.insert(first.index()));
        assert!(!bits.insert(first.index()));
        assert!(bits.insert(far.index()));
        assert!(bits.contains(first.index()));
        assert!(bits.contains(far.index()));
        assert!(!bits.contains(missing.index()));
        assert!(!bits.contains(u32::MAX - 1));
        bits.clear();
        assert!(!bits.contains(first.index()));
        assert!(!bits.contains(far.index()));
    }
}
