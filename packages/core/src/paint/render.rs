// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Scene rendering, paint damage tracking, ink rects, and the RBI image cache.

use std::collections::HashMap;
use std::panic;
use std::rc::Rc;

use html5ever::local_name;
use kurbo::Affine;
use wasm_bindgen::prelude::*;
use wave_dom::{Damage, NodeId, BOX_PSEUDOS};
use wave_layout::fragment::{Fragment, FragmentPayload, FragmentTree};
use wave_layout::geometry::{PhysicalPoint, PhysicalRect};
use wave_layout::FragmentId;

use crate::paint::canvas::raster_hash;
use crate::paint::damage::{damage_area, spread, DamageArea};
use crate::paint::scene_record::{RecordingScene, IMAGE_FORMAT_ENGINE_REF};
use crate::wave_doc::{count_visits, WaveDoc};
use crate::{DomHandle, LayoutMode};

// Mirrors the damage-summary cap: past it a list reads as overflow,
// which the screencast's partial-frame gate already turns into a full frame.
const SCREENCAST_DAMAGE_CAP: usize = 64;

/// True when an iframe's already-resolved box (CSS px) matches the pushed OOPIF bitmap
/// dimensions (border box or content box, within 1px for `Math.floor` rounding), so storing
/// the bitmap only needs paint damage and can skip a full-document relayout.
fn iframe_layout_matches_bitmap(doc: &WaveDoc, node_id: NodeId, width: u32, height: u32) -> bool {
    let tree = doc.layout.fragments();
    let Some(&frag_id) = tree.fragments_for_node(node_id).first() else {
        return false;
    };
    let Some(fragment) = tree.get(frag_id) else {
        return false;
    };
    let border_w = fragment.border_rect.width;
    let border_h = fragment.border_rect.height;
    if border_w <= 0.0 || border_h <= 0.0 {
        return false;
    }
    let target_w = width as f32;
    let target_h = height as f32;
    let matches = |w: f32, h: f32| (w - target_w).abs() <= 1.0 && (h - target_h).abs() <= 1.0;
    if matches(border_w, border_h) {
        return true;
    }
    let padding = fragment.padding(tree);
    let border = fragment.border(tree);
    let content_w = (border_w - padding.left - padding.right - border.left - border.right).max(0.0);
    let content_h = (border_h - padding.top - padding.bottom - border.top - border.bottom).max(0.0);
    matches(content_w, content_h)
}
// Enough to tell a page that reacted to an input from one that did not; past it the
// read reports overflow, which callers treat as "changed".
const MARKED_DAMAGE_CAP: usize = 256;

#[derive(Clone, Copy)]
struct SceneClip {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
}

/// Per-node damage summary shaped like the screencast's partial-frame contract.
#[derive(Default, Clone)]
struct DamageSummary {
    layout_nodes: Vec<NodeId>,
    paint_nodes: Vec<NodeId>,
    ink_nodes: Vec<NodeId>,
    layout_overflow: bool,
    paint_overflow: bool,
    ink_overflow: bool,
    area: DamageArea,
}

// One damage summary is drained per read, so a second reader would starve the
// screencast; a marked read hands what it took on to the next screencast take.
#[derive(Default)]
pub(crate) struct DamageFanout {
    owed: Option<DamageSummary>,
    marked: Option<(Vec<NodeId>, bool)>,
}

fn merge_damage_ids(into: &mut Vec<NodeId>, overflow: &mut bool, from: &[NodeId], cap: usize) {
    for &id in from {
        if into.contains(&id) {
            continue;
        }
        if into.len() >= cap {
            *overflow = true;
        } else {
            into.push(id);
        }
    }
}

fn merge_damage(into: &mut DamageSummary, from: &DamageSummary) {
    merge_damage_ids(
        &mut into.layout_nodes,
        &mut into.layout_overflow,
        &from.layout_nodes,
        SCREENCAST_DAMAGE_CAP,
    );
    merge_damage_ids(
        &mut into.paint_nodes,
        &mut into.paint_overflow,
        &from.paint_nodes,
        SCREENCAST_DAMAGE_CAP,
    );
    merge_damage_ids(
        &mut into.ink_nodes,
        &mut into.ink_overflow,
        &from.ink_nodes,
        SCREENCAST_DAMAGE_CAP,
    );
    into.layout_overflow |= from.layout_overflow;
    into.paint_overflow |= from.paint_overflow;
    into.ink_overflow |= from.ink_overflow;
    into.area.add(from.area);
}

impl DamageFanout {
    fn owe(&mut self, s: &DamageSummary) {
        merge_damage(self.owed.get_or_insert_with(Default::default), s);
    }

    fn feed_marked(&mut self, s: &DamageSummary) {
        if let Some((ids, overflow)) = self.marked.as_mut() {
            for list in [&s.layout_nodes, &s.paint_nodes, &s.ink_nodes] {
                merge_damage_ids(ids, overflow, list, MARKED_DAMAGE_CAP);
            }
            *overflow |= s.layout_overflow || s.paint_overflow || s.ink_overflow;
        }
    }
}

pub(crate) fn cache_recorded_resources(
    scene: &mut RecordingScene,
    fonts: &mut HashMap<u64, (peniko::Blob<u8>, u32)>,
    images: &mut HashMap<u64, crate::paint::scene_record::ImageInfo>,
) {
    for (key, blob, index) in scene.drain_font_bytes() {
        fonts.entry(key).or_insert((blob, index));
    }
    let needed = scene.drain_image_needed();
    for (hash, info) in scene.drain_rbi_images() {
        images.entry(hash).or_insert(info);
    }
    for (hash, width, height) in needed {
        if let Some(info) = images.get_mut(&hash) {
            info.needed_w = info.needed_w.max(width);
            info.needed_h = info.needed_h.max(height);
        }
    }
}

pub(crate) const RBI_ENCODED_IMAGE_BUDGET_BYTES: usize = 16 * 1024 * 1024;

pub(crate) const RBI_IMAGE_KEEP_RECORDS: u64 = 8;

#[derive(Default)]
pub(crate) struct RbiImageRecency {
    record: u64,
    last_seen: HashMap<u64, u64>,
}

impl RbiImageRecency {
    pub(crate) fn note(&mut self, hashes: impl IntoIterator<Item = u64>) {
        self.record += 1;
        for h in hashes {
            self.last_seen.insert(h, self.record);
        }
    }

    fn evict_stale(
        &mut self,
        cache: &mut HashMap<u64, crate::paint::scene_record::ImageInfo>,
        scene: &RecordingScene,
    ) {
        self.note(scene.image_hashes());
        self.last_seen.retain(|h, _| cache.contains_key(h));
        // The document still has the bytes of most images as they were loaded, and those cost
        // nothing here. The rest is only for a renderer that asks for it after the frame.
        let is_shared = |i: &crate::paint::scene_record::ImageInfo| i.wire_bytes.strong_count() > 1;
        let held: usize = cache
            .values()
            .filter(|i| !is_shared(i))
            .map(|i| i.wire_bytes.data().len())
            .sum();
        if held <= RBI_ENCODED_IMAGE_BUDGET_BYTES {
            return;
        }
        let oldest_kept = self.record.saturating_sub(RBI_IMAGE_KEEP_RECORDS - 1);
        let last_seen = &self.last_seen;
        cache.retain(|h, i| is_shared(i) || last_seen.get(h).is_some_and(|&r| r >= oldest_kept));
        self.last_seen.retain(|h, _| cache.contains_key(h));
    }
}

fn unpack_u64_set(bytes: &[u8]) -> std::collections::HashSet<u64> {
    bytes
        .as_chunks::<8>()
        .0
        .iter()
        .map(|chunk| u64::from_le_bytes(*chunk))
        .collect()
}

fn ink_rect_for_node(doc: &WaveDoc, node_id: NodeId) -> Option<kurbo::Rect> {
    use ::style::properties::generated::longhands::visibility::computed_value::T as Visibility;
    let visible = doc.dom.with_computed_style(node_id, |styles| {
        styles.get_inherited_box().visibility == Visibility::Visible
    })?;
    if !visible {
        return None;
    }
    let bounds = ink_bounds(doc, node_id)?;
    let reach = paint_outset(doc, node_id).unwrap_or(0.0);
    Some(bounds.inflate(reach, reach))
}

const SHADOW_BLUR_REACH: f64 = 2.5;

/// How far from its box or text an element draws, or `None` if a filter carries that further. One
/// that only recolors does not.
pub(super) fn outset_reach(styles: &::style::properties::ComputedValues) -> Option<f64> {
    use ::style::computed_values::border_collapse::T as BorderCollapse;
    let effects = styles.get_effects();
    if spread(&effects.filter.0) > 0.0 {
        return None;
    }
    let shadow = |dx: f32, dy: f32, blur: f32, spread: f32| {
        (dx.hypot(dy) + spread.max(0.0)) as f64 + SHADOW_BLUR_REACH * blur as f64
    };
    let mut own: f64 = 0.0;
    for s in effects.box_shadow.0.iter().filter(|s| !s.inset) {
        let b = &s.base;
        own = own.max(shadow(
            b.horizontal.px(),
            b.vertical.px(),
            b.blur.px(),
            s.spread.px(),
        ));
    }
    for b in styles.get_inherited_text().text_shadow.0.iter() {
        own = own.max(shadow(b.horizontal.px(), b.vertical.px(), b.blur.px(), 0.0));
    }
    let outline = styles.get_outline();
    if !outline.outline_style.none_or_hidden() {
        let width = outline.outline_width.0.to_f64_px();
        let offset = match outline.outline_offset {
            ::style::values::computed::BorderSideOffset::Length(offset) => offset.to_f64_px(),
            // `inset` draws the outline inside the border box.
            ::style::values::computed::BorderSideOffset::Inset => 0.0,
        };
        own = own.max(width + offset);
    }
    if styles.get_inherited_table().border_collapse == BorderCollapse::Collapse {
        // Collapsed borders lie half in the cells beside them.
        // The side that wins is as wide as it was declared.
        let border = wave_paint::style_extract::computed_border_widths(styles);
        let sides = [border.top, border.right, border.bottom, border.left];
        own = own.max(sides.into_iter().fold(0.0, f32::max).into());
    }
    Some(own)
}

fn pseudo_outset_reach(
    doc: &WaveDoc,
    node_id: NodeId,
    pseudo: ::style::selector_parser::PseudoElement,
) -> Option<Option<f64>> {
    let element = doc.dom.element(node_id)?;
    let data = element.stylo_data.borrow();
    let style = data.styles.pseudos.get(&pseudo)?;
    Some(outset_reach(style))
}

fn paint_outset(doc: &WaveDoc, node_id: NodeId) -> Option<f64> {
    let mut reach: f64 = 0.0;
    let mut stack = vec![node_id];
    while let Some(id) = stack.pop() {
        count_visits(1);
        stack.extend(doc.dom.children(id));
        let Some(computed) = doc.dom.with_computed_style(id, outset_reach) else {
            continue;
        };
        let mut own = computed?;
        for pseudo in BOX_PSEUDOS {
            if let Some(pseudo_reach) = pseudo_outset_reach(doc, id, pseudo) {
                own = own.max(pseudo_reach?);
            }
        }
        if own > 0.0 {
            let scale = node_affine(doc, id).map_or(1.0, max_linear_scale);
            reach = reach.max(own * scale);
        }
    }
    Some(reach)
}

fn max_linear_scale(t: Affine) -> f64 {
    let [a, b, c, d, _, _] = t.as_coeffs();
    let sum = a * a + b * b + c * c + d * d;
    let det = a * d - b * c;
    ((sum + (sum * sum - 4.0 * det * det).max(0.0).sqrt()) / 2.0).sqrt()
}

fn walk_fragment_subtree(
    tree: &FragmentTree,
    root: FragmentId,
    visit: &mut impl FnMut(FragmentId, &Fragment),
) {
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        let Some(fragment) = tree.get(id) else {
            continue;
        };
        count_visits(1);
        visit(id, fragment);
        let mut child = fragment.first_child;
        while let Some(child_id) = child {
            stack.push(child_id);
            child = tree.get(child_id).and_then(|node| node.next_sibling);
        }
    }
}

pub(super) fn fragment_document_affine(
    tree: &FragmentTree,
    frag_id: FragmentId,
    scroll: &wave_layout::query::ScrollState,
) -> Affine {
    let root = tree.root();
    let root_offset = root.map_or(PhysicalPoint::default(), |id| scroll.get(id));
    let mut affine = Affine::IDENTITY;
    let mut current = Some(frag_id);
    let mut fixed_below = false;
    while let Some(id) = current {
        let Some(fragment) = tree.get(id) else {
            break;
        };
        if fragment.is_fixed_position() {
            fixed_below = true;
        }
        if let Some(t) = tree.transform(id) {
            let origin = tree.transform_origin_pct(id);
            let ox = f64::from(fragment.border_rect.width * origin[0]);
            let oy = f64::from(fragment.border_rect.height * origin[1]);
            let matrix = Affine::new(t.map(f64::from));
            let about = Affine::translate((ox, oy)) * matrix * Affine::translate((-ox, -oy));
            affine = about * affine;
        }
        affine = Affine::translate((
            f64::from(fragment.border_rect.x),
            f64::from(fragment.border_rect.y),
        )) * affine;
        if id == frag_id && root == Some(id) && !fixed_below {
            let offset = scroll.get(id);
            affine = Affine::translate((-f64::from(offset.x), -f64::from(offset.y))) * affine;
        }
        current = fragment.parent;
        if let Some(parent_id) = current {
            if let Some(parent) = tree.get(parent_id) {
                if (parent.clips_overflow() || root == Some(parent_id)) && !fixed_below {
                    let offset = scroll.get(parent_id);
                    affine =
                        Affine::translate((-f64::from(offset.x), -f64::from(offset.y))) * affine;
                }
            }
        }
    }
    let sticky = wave_layout::query::sticky_chain(tree, frag_id, scroll);
    for (_, shift) in sticky.into_iter().rev() {
        if shift.x != 0.0 || shift.y != 0.0 {
            affine = Affine::translate((f64::from(shift.x), f64::from(shift.y))) * affine;
        }
    }
    Affine::translate((f64::from(root_offset.x), f64::from(root_offset.y))) * affine
}

fn node_affine(doc: &WaveDoc, node_id: NodeId) -> Option<Affine> {
    let tree = doc.layout.fragments();
    let frag_id = tree
        .fragments_for_node(node_id)
        .first()
        .copied()
        .or_else(|| tree.inline_fragment_for_node(node_id))?;
    Some(fragment_document_affine(tree, frag_id, doc.layout.scroll()))
}

pub(super) fn transform_local_rect(affine: Affine, local: PhysicalRect) -> kurbo::Rect {
    let rect = kurbo::Rect::new(
        f64::from(local.x),
        f64::from(local.y),
        f64::from(local.x + local.width),
        f64::from(local.y + local.height),
    );
    affine.transform_rect_bbox(rect)
}

pub(super) fn fragment_local_ink(fragment: &Fragment, tree: &FragmentTree) -> PhysicalRect {
    let ink = fragment.ink_overflow(tree);
    let border_local = PhysicalRect {
        x: 0.0,
        y: 0.0,
        width: fragment.border_rect.width,
        height: fragment.border_rect.height,
    };
    // Out-of-flow fragments may carry their parent-relative box as ink;
    // treat that as the border box so the fragment affine does not add it twice.
    if ink == fragment.border_rect {
        border_local
    } else {
        ink
    }
}

pub(super) fn clamped_root_scroll(
    doc: &WaveDoc,
    tree: &FragmentTree,
) -> wave_layout::query::ScrollState {
    let mut scroll = doc.layout.scroll().clone();
    let Some(root) = tree.root() else {
        return scroll;
    };
    let Some(root_fragment) = tree.get(root) else {
        return scroll;
    };
    let raw = scroll.get(root);
    let viewport = doc.dom.viewport();
    let overflow = root_fragment.scroll_overflow(tree);
    let max_x = (overflow.width - viewport.width).max(0.0);
    let max_y = (overflow.height - viewport.height).max(0.0);
    scroll.set(
        root,
        PhysicalPoint {
            x: raw.x.clamp(0.0, max_x),
            y: raw.y.clamp(0.0, max_y),
        },
    );
    scroll
}

pub(super) fn ink_bounds(doc: &WaveDoc, node_id: NodeId) -> Option<kurbo::Rect> {
    use ::style::values::computed::Overflow;
    let tree = doc.layout.fragments();
    let scroll = clamped_root_scroll(doc, tree);
    let mut roots: Vec<FragmentId> = tree.fragments_for_node(node_id).to_vec();
    if roots.is_empty() {
        if let Some(id) = tree.inline_fragment_for_node(node_id) {
            roots.push(id);
        }
    }
    if roots.is_empty() {
        return None;
    }
    let mut bounds: Option<kurbo::Rect> = None;
    let mut add_rect = |rect: kurbo::Rect| {
        bounds = Some(match bounds {
            Some(existing) => existing.union(rect),
            None => rect,
        });
    };
    for root in &roots {
        walk_fragment_subtree(tree, *root, &mut |id, fragment| {
            let affine = fragment_document_affine(tree, id, &scroll);
            add_rect(transform_local_rect(
                affine,
                fragment_local_ink(fragment, tree),
            ));
            for line in tree.lines_for(fragment) {
                add_rect(transform_local_rect(affine, line.rect));
                for item in tree.line_items(line) {
                    if let wave_layout::fragment::LineItem::TextRun {
                        x,
                        y,
                        width,
                        is_vertical,
                        ..
                    } = item
                    {
                        let (x, y, width, is_vertical) = (*x, *y, *width, *is_vertical);
                        let run = if is_vertical {
                            PhysicalRect {
                                x,
                                y,
                                width: line.rect.width,
                                height: width,
                            }
                        } else {
                            PhysicalRect {
                                x,
                                y,
                                width,
                                height: line.rect.height,
                            }
                        };
                        add_rect(transform_local_rect(affine, run));
                    } else if let wave_layout::fragment::LineItem::InlineBoxDecoration {
                        rect,
                        margin_offset_x,
                        ..
                    } = item
                    {
                        let local = PhysicalRect {
                            x: rect.x + margin_offset_x,
                            y: rect.y,
                            width: rect.width,
                            height: rect.height,
                        };
                        add_rect(transform_local_rect(affine, local));
                    }
                }
            }
        });
    }
    let mut local = bounds?;
    let (clip_x, clip_y) = doc
        .dom
        .with_computed_style(node_id, |styles| {
            let box_style = styles.get_box();
            (
                box_style.overflow_x != Overflow::Visible,
                box_style.overflow_y != Overflow::Visible,
            )
        })
        .unwrap_or((false, false));
    if clip_x || clip_y {
        let first = roots[0];
        if let Some(fragment) = tree.get(first) {
            let border = transform_local_rect(
                fragment_document_affine(tree, first, &scroll),
                PhysicalRect {
                    x: 0.0,
                    y: 0.0,
                    width: fragment.border_rect.width,
                    height: fragment.border_rect.height,
                },
            );
            if clip_x {
                local.x0 = local.x0.max(border.x0);
                local.x1 = local.x1.min(border.x1);
            }
            if clip_y {
                local.y0 = local.y0.max(border.y0);
                local.y1 = local.y1.min(border.y1);
            }
        }
    }
    (local.width() > 0.0 && local.height() > 0.0).then_some(local)
}

/// Pinned candidates in tree order, valid until the next layout epoch. `None` when any
/// node has a fixed background, so a scroll cannot be shifted at all.
fn pinned_candidates(doc: &WaveDoc) -> Option<Rc<[NodeId]>> {
    use ::style::properties::generated::longhands::background_attachment::single_value::computed_value::T as Attachment;
    use ::style::properties::generated::longhands::position::computed_value::T as Position;
    let mut ids = Vec::new();
    count_visits(doc.dom.node_count());
    for (id, _) in doc.dom.iter_nodes() {
        let Some(check) = doc.dom.with_computed_style(id, |styles| {
            if styles
                .get_background()
                .background_attachment
                .0
                .contains(&Attachment::Fixed)
            {
                return None;
            }
            Some(matches!(
                *styles.get_box().get_position(),
                Position::Fixed | Position::Sticky
            ))
        }) else {
            continue;
        };
        let pinned = check?;
        if pinned {
            ids.push(id);
        }
        if has_pinned_pseudo(doc, id) {
            return None;
        }
    }
    Some(Rc::from(ids))
}

/// Whether a pseudo-element box of `id` stays put while the page scrolls. A pinned rect
/// names a node and measures its box, which a pseudo-element lacks, so its page cannot shift.
fn has_pinned_pseudo(doc: &WaveDoc, id: NodeId) -> bool {
    use ::style::properties::generated::longhands::background_attachment::single_value::computed_value::T as Attachment;
    use ::style::properties::generated::longhands::position::computed_value::T as Position;
    let Some(element) = doc.dom.element(id) else {
        return false;
    };
    let data = element.stylo_data.borrow();
    BOX_PSEUDOS
        .iter()
        .filter_map(|pseudo| data.styles.pseudos.get(pseudo))
        .any(|styles| {
            let attachments = &styles.get_background().background_attachment.0;
            let position = *styles.get_box().get_position();
            attachments.contains(&Attachment::Fixed)
                || matches!(position, Position::Fixed | Position::Sticky)
        })
}

// PageScript keeps at most this many pinned scroll rects and drops the whole set past it
// (`MAX_PINNED_SCROLL_RECTS` in page-script/src/index.ts), so a longer list is never read.
const MAX_PINNED_SCROLL_RECTS: usize = 8;

/// `[external id, x, y, width, height]` per pinned node. `None` when a filter hides its
/// reach, which makes the scroll take a full frame, or when more than
/// `MAX_PINNED_SCROLL_RECTS` nodes pin, which PageScript discards whole.
fn pinned_rects_for(
    doc: &WaveDoc,
    ids: &[NodeId],
    external_id: &dyn Fn(NodeId) -> u32,
) -> Option<Vec<f64>> {
    let mut out = Vec::new();
    let mut pinned = 0usize;
    for &id in ids {
        let Some(r) = ink_bounds(doc, id) else {
            continue;
        };
        // Check after `ink_bounds` so hidden/empty candidates do not count toward the cap,
        // and bail before `paint_outset` and all later candidates once a ninth pins.
        if pinned >= MAX_PINNED_SCROLL_RECTS {
            return None;
        }
        let reach = paint_outset(doc, id)?;
        let r = r.inflate(reach, reach);
        out.extend([external_id(id) as f64, r.x0, r.y0, r.x1 - r.x0, r.y1 - r.y0]);
        pinned += 1;
    }
    Some(out)
}

pub(crate) fn root_scroll(doc: &WaveDoc) -> PhysicalPoint {
    doc.layout
        .fragments()
        .root()
        .map_or(PhysicalPoint::default(), |root| {
            doc.layout.scroll().get(root)
        })
}

/// Scroll the page to the first of the document `rows` that a frame paints, and shape their text.
/// A capture can have more rows than layout and scrolling keep shaped below the screen.
fn scroll_to_rows(doc: &mut WaveDoc, x: f32, rows: (f32, f32)) {
    let WaveDoc {
        dom, layout, text, ..
    } = doc;
    // This comes before the page moves, because a capture moves it back. A hit test then reads the
    // lines that are on screen, and shapes none.
    layout.evict_far_text();
    layout.set_page_scroll(x, rows.0);
    let keep = layout.inline_keep_extent();
    let extent = keep.map_or(rows, |keep| (keep.0.min(rows.0), keep.1.max(rows.1)));
    layout.set_inline_keep_extent(Some(extent));
    if layout.auto_visibility_changed() {
        layout.layout_document_incremental(dom, text);
    }
    layout.ensure_visible_inline_shaped(dom, text);
    layout.set_inline_keep_extent(keep);
}

/// Shape the text in the document `rows` of a clip that starts at `x`. One on the screen takes what
/// a frame of the whole screen has, so that a small repaint does not look for text around itself.
fn scroll_to_clip(doc: &mut WaveDoc, x: f32, rows: (f32, f32)) {
    let scroll = root_scroll(doc);
    let screen = (scroll.y, scroll.y + doc.dom.viewport().height);
    // Clips start on whole pixels, and the page can be scrolled by less than one.
    // Text is shaped far enough around the screen to cover the difference.
    if rows.0 > screen.0 - 1.0 && rows.1 < screen.1 + 1.0 {
        scroll_to_rows(doc, scroll.x, screen);
    } else {
        scroll_to_rows(doc, x, rows);
    }
}

pub(crate) fn has_evicted_inline(tree: &FragmentTree) -> bool {
    let Some(root) = tree.root() else {
        return false;
    };
    let mut found = false;
    walk_fragment_subtree(tree, root, &mut |_, fragment| {
        if matches!(fragment.payload(), FragmentPayload::EvictedInline { .. }) {
            found = true;
        }
    });
    found
}

fn push_damage_nodes(
    dom: &wave_dom::Document,
    ids: &[NodeId],
    out: &mut Vec<NodeId>,
    overflow: &mut bool,
) {
    for &id in ids {
        if dom.element(id).is_none() || !dom.is_in_document(id) {
            continue;
        }
        if out.contains(&id) {
            continue;
        }
        if out.len() >= SCREENCAST_DAMAGE_CAP {
            *overflow = true;
            break;
        }
        out.push(id);
    }
}

/// Drops damage a full frame already painted so a later partial summary cannot replay it.
fn clear_full_frame_damage(doc: &mut WaveDoc) {
    doc.pending_summary_damage = Damage::NONE;
    doc.last_resolve_damage = Damage::NONE;
    clear_damaged_nodes(doc);
    // The layout for the frame left this flag in the document. The next reader would take it for
    // damage that no list names, which is the whole page.
    if doc.dom.damage() == Damage::PAINT {
        let _ = doc.dom.take_damage();
    }
}

fn clear_damaged_nodes(doc: &mut WaveDoc) {
    doc.last_resolve_changed_nodes.clear();
    doc.last_resolve_paint_nodes.clear();
    doc.last_resolve_ink_nodes.clear();
    doc.repainted_nodes.clear();
    doc.moved_ink = DamageArea::Nothing;
}

/// Where the page changed, if all that did is a restyle or repaint of nodes that are listed. Their
/// lists have no limit, because one rect takes the place of any number of nodes.
fn changed_area(doc: &mut WaveDoc, flags: Damage, is_list_complete: bool) -> DamageArea {
    let restyled = doc.last_resolve_paint_nodes.iter();
    let nodes: Vec<NodeId> = restyled.chain(&doc.repainted_nodes).copied().collect();
    // The ticks of an animation leave no flags, whatever they change.
    // Only the lists tell that there were any.
    if flags.is_empty() && is_list_complete && nodes.is_empty() {
        return DamageArea::Nothing;
    }
    if flags | Damage::PAINT != Damage::PAINT || !is_list_complete || nodes.is_empty() {
        return DamageArea::WholePage;
    }
    let tree = doc.layout.fragments();
    let are_fields = nodes.iter().all(|&node| tree.field_of(node).is_some());
    if tree.has_evicted() && !are_fields {
        // A layout far down the page leaves its text without lines until a frame needs them.
        // Without lines, nothing tells where the text is. The box of a field needs none.
        let (scroll, height) = (root_scroll(doc), doc.dom.viewport().height);
        scroll_to_rows(doc, scroll.x, (scroll.y, scroll.y + height));
    }
    let mut area = doc.moved_ink;
    area.add(damage_area(doc, &nodes, &[]));
    area
}

fn wave_damage_summary(doc: &mut WaveDoc, _fan: &mut DamageFanout) -> DamageSummary {
    let resolved = doc.pending_summary_damage | doc.last_resolve_damage;
    let flags = resolved | doc.dom.take_damage();
    doc.pending_summary_damage = Damage::NONE;
    doc.last_resolve_damage = Damage::NONE;
    // A restyled pseudo-element is only a changed node, since its box may lie outside its
    // element. The paint list alone would then leave its old pixels in a partial frame.
    let paint_list_is_complete =
        doc.last_resolve_paint_nodes.len() == doc.last_resolve_changed_nodes.len();
    let mut summary = DamageSummary {
        area: changed_area(doc, flags, paint_list_is_complete),
        ..Default::default()
    };
    if flags.is_empty() {
        clear_damaged_nodes(doc);
        return summary;
    }
    let layout = flags.contains(Damage::CONSTRUCT_BOX)
        || flags.contains(Damage::LAYOUT)
        || flags.contains(Damage::STYLE)
        || flags.contains(Damage::COUNTERS)
        || flags.contains(Damage::SLOTS);
    let resolved_nodes = !resolved.is_empty();
    if layout {
        if resolved_nodes && !doc.last_resolve_changed_nodes.is_empty() {
            push_damage_nodes(
                &doc.dom,
                &doc.last_resolve_changed_nodes,
                &mut summary.layout_nodes,
                &mut summary.layout_overflow,
            );
        } else {
            for (id, _) in doc.dom.iter_nodes() {
                if doc.dom.element(id).is_none() {
                    continue;
                }
                if summary.layout_nodes.len() >= SCREENCAST_DAMAGE_CAP {
                    summary.layout_overflow = true;
                    break;
                }
                summary.layout_nodes.push(id);
            }
        }
    } else if flags.contains(Damage::PAINT) {
        let is_named = !(doc.last_resolve_paint_nodes.is_empty() && doc.repainted_nodes.is_empty());
        if paint_list_is_complete && is_named {
            push_damage_nodes(
                &doc.dom,
                &doc.repainted_nodes,
                &mut summary.paint_nodes,
                &mut summary.paint_overflow,
            );
            push_damage_nodes(
                &doc.dom,
                &doc.last_resolve_paint_nodes,
                &mut summary.paint_nodes,
                &mut summary.paint_overflow,
            );
            push_damage_nodes(
                &doc.dom,
                &doc.last_resolve_ink_nodes,
                &mut summary.ink_nodes,
                &mut summary.ink_overflow,
            );
        } else {
            for (id, _) in doc.dom.iter_nodes() {
                if doc.dom.element(id).is_none() {
                    continue;
                }
                if summary.paint_nodes.len() >= SCREENCAST_DAMAGE_CAP {
                    summary.paint_overflow = true;
                    break;
                }
                summary.paint_nodes.push(id);
            }
        }
    }
    clear_damaged_nodes(doc);
    summary
}

fn store_iframe_image(
    doc: &mut WaveDoc,
    node: NodeId,
    width: u32,
    height: u32,
    rgba: Vec<u8>,
) -> i32 {
    let is_iframe = doc
        .element(node)
        .is_some_and(|el| el.local_name == local_name!("iframe"));
    if !is_iframe {
        return -1;
    }
    let size_changed = doc
        .iframe_images
        .get(&node)
        .is_none_or(|image| image.width != width || image.height != height);
    let hash = raster_hash(width, height, &rgba);
    doc.set_iframe_image(node, hash, width, height, rgba);
    if size_changed {
        doc.mark_damage(Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
        1
    } else {
        doc.mark_repainted(node);
        0
    }
}

#[wasm_bindgen]
impl DomHandle {
    #[wasm_bindgen(js_name = "renderSceneClip")]
    #[allow(
        clippy::too_many_arguments,
        reason = "wasm-bindgen exports take the clip and its flags as flat scalars."
    )]
    pub fn render_scene_clip(
        &self,
        clip_x: i32,
        clip_y: i32,
        clip_w: u32,
        clip_h: u32,
        omit_background: bool,
        client_wire: bool,
        document_crop: bool,
    ) -> Vec<u8> {
        self.render_scene_clip_inner(
            SceneClip {
                x: clip_x,
                y: clip_y,
                width: clip_w,
                height: clip_h,
            },
            omit_background,
            client_wire,
            false,
            document_crop,
        )
    }

    #[wasm_bindgen(js_name = "renderSceneClipRaw")]
    #[allow(
        clippy::too_many_arguments,
        reason = "wasm-bindgen exports take the clip and its flags as flat scalars."
    )]
    pub fn render_scene_clip_raw(
        &self,
        clip_x: i32,
        clip_y: i32,
        clip_w: u32,
        clip_h: u32,
        omit_background: bool,
        client_wire: bool,
        document_crop: bool,
    ) -> Vec<u8> {
        self.render_scene_clip_inner(
            SceneClip {
                x: clip_x,
                y: clip_y,
                width: clip_w,
                height: clip_h,
            },
            omit_background,
            client_wire,
            true,
            document_crop,
        )
    }

    fn render_scene_clip_inner(
        &self,
        clip: SceneClip,
        omit_background: bool,
        client_wire: bool,
        raw_images: bool,
        document_crop: bool,
    ) -> Vec<u8> {
        let SceneClip {
            x: clip_x,
            y: clip_y,
            width: clip_w,
            height: clip_h,
        } = clip;
        if self.layout_mode.get() == LayoutMode::Off {
            return Vec::new();
        }
        if clip_w == 0 || clip_h == 0 {
            return Vec::new();
        }
        self.resolve_until_images_settle();
        let mut doc = match self.doc.try_borrow_mut() {
            Ok(d) => d,
            Err(_) => return Vec::new(),
        };
        // Raster coordinates are u16.
        const MAX_CLIP_DIM: u32 = u16::MAX as u32;
        let overhang_x = (-clip_x).max(0) as u32;
        let overhang_y = (-clip_y).max(0) as u32;
        let sx = clip_x.max(0) as u32;
        let sy = clip_y.max(0) as u32;
        let w = clip_w.saturating_sub(overhang_x).min(MAX_CLIP_DIM);
        let h = clip_h.saturating_sub(overhang_y).min(MAX_CLIP_DIM);
        if w == 0 || h == 0 {
            return Vec::new();
        }
        let mut cache_ref = match self.rbi_glyph_cache.try_borrow_mut() {
            Ok(c) => c,
            Err(_) => return Vec::new(),
        };
        let mut fonts_ref = match self.rbi_font_bytes.try_borrow_mut() {
            Ok(f) => f,
            Err(_) => return Vec::new(),
        };
        let mut images_ref = match self.rbi_image_cache.try_borrow_mut() {
            Ok(i) => i,
            Err(_) => return Vec::new(),
        };
        let entry_scroll = root_scroll(&doc);
        scroll_to_clip(&mut doc, sx as f32, (sy as f32, (sy + h) as f32));
        // A document crop paints at scroll 0 so fixed boxes stay at the clip origin;
        // a viewport fragment keeps the entry scroll so fixed boxes stay pinned.
        if document_crop {
            doc.layout.set_page_scroll(0.0, 0.0);
        } else {
            doc.layout.set_page_scroll(entry_scroll.x, entry_scroll.y);
        }
        let result = panic::catch_unwind(panic::AssertUnwindSafe(|| {
            let mut scene = if client_wire {
                RecordingScene::new()
            } else {
                RecordingScene::for_replay()
            };
            scene.raw_images = raw_images;
            scene.set_render_region(sy, h);
            let (clip_x, clip_y) = if document_crop {
                (sx as f32, sy as f32)
            } else {
                (sx as f32 - entry_scroll.x, sy as f32 - entry_scroll.y)
            };
            let clip_rect = PhysicalRect {
                x: clip_x,
                y: clip_y,
                width: w as f32,
                height: h as f32,
            };
            doc.paint_into_recording_scene(&mut scene, clip_rect, omit_background);
            scene.set_viewport(w, h, sx, sy);
            for (hash, path_bytes) in scene.drain_glyph_outlines() {
                cache_ref.entry(hash).or_insert(path_bytes);
            }
            cache_recorded_resources(&mut scene, &mut fonts_ref, &mut images_ref);
            if let Ok(mut recency) = self.rbi_image_recency.try_borrow_mut() {
                recency.evict_stale(&mut images_ref, &scene);
            }
            scene.finish_framed()
        }));
        let auto_changed = doc.layout.set_page_scroll(entry_scroll.x, entry_scroll.y);
        if auto_changed {
            doc.mark_damage(Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
            self.layout_dirty.set(true);
        }
        result.unwrap_or_default()
    }

    #[wasm_bindgen(js_name = "setIframeImage")]
    pub fn set_iframe_image(&self, node_id: u32, width: u32, height: u32, rgba: &[u8]) -> i32 {
        const MAX_IFRAME_DIM: u32 = 4096;
        if width == 0 || height == 0 || width > MAX_IFRAME_DIM || height > MAX_IFRAME_DIM {
            return -1;
        }
        let expected = (width as usize) * (height as usize) * 4;
        if rgba.len() != expected {
            return -1;
        }
        let Some(internal_id) = self.resolve_node_id(node_id) else {
            return -1;
        };
        let mut doc = match self.doc.try_borrow_mut() {
            Ok(d) => d,
            Err(_) => return -2,
        };
        let layout_matches = !self.layout_dirty.get()
            && iframe_layout_matches_bitmap(&doc, internal_id, width, height);
        let rc = store_iframe_image(&mut doc, internal_id, width, height, rgba.to_vec());
        drop(doc);
        if rc == 1 {
            if layout_matches {
                let mut summary = DamageSummary {
                    area: DamageArea::WholePage,
                    ..Default::default()
                };
                summary.paint_nodes.push(internal_id);
                let mut fan = self.damage_fanout.borrow_mut();
                fan.owe(&summary);
                fan.feed_marked(&summary);
                drop(fan);
            } else {
                self.layout_dirty.set(true);
            }
        }
        rc
    }

    #[wasm_bindgen(js_name = "clearIframeImage")]
    pub fn clear_iframe_image(&self, node_id: u32) {
        let Some(node_id) = self.resolve_node_id(node_id) else {
            return;
        };
        if let Ok(mut d) = self.doc.try_borrow_mut() {
            let is_iframe = d
                .element(node_id)
                .is_some_and(|el| el.local_name == local_name!("iframe"));
            if is_iframe {
                d.clear_iframe_image(node_id);
                d.mark_damage(Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
                drop(d);
                self.layout_dirty.set(true);
            }
        }
    }

    #[wasm_bindgen(js_name = "takeDamageSummary")]
    pub fn take_damage_summary(&self) -> String {
        let mut doc = match self.doc.try_borrow_mut() {
            Ok(d) => d,
            Err(_) => return String::new(),
        };
        let mut fan = self.damage_fanout.borrow_mut();
        let mut s = wave_damage_summary(&mut doc, &mut fan);
        fan.feed_marked(&s);
        if let Some(mut owed) = fan.owed.take() {
            merge_damage(&mut owed, &s);
            s = owed;
        }
        drop(fan);
        let area = s.area.to_json(root_scroll(&doc));
        let mut node_handles = self.node_handles.borrow_mut();
        let mut ids = |v: &[NodeId]| {
            let mut out = String::from("[");
            for (i, id) in v.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&node_handles.external_for(*id).to_string());
            }
            out.push(']');
            out
        };
        format!(
            "{{\"layout\":{},\"paint\":{},\"ink\":{},\"layoutOverflow\":{},\"paintOverflow\":{},\
             \"area\":{area}}}",
            ids(&s.layout_nodes),
            ids(&s.paint_nodes),
            ids(&s.ink_nodes),
            s.layout_overflow || s.ink_overflow,
            s.paint_overflow,
        )
    }

    /// Start counting the damage a caller attributes to its next input; what was
    /// already pending goes to the screencast, so it is never read as the input's.
    #[wasm_bindgen(js_name = "paintDamageMark")]
    pub fn paint_damage_mark(&self) {
        self.ensure_layout();
        let mut doc = match self.doc.try_borrow_mut() {
            Ok(d) => d,
            Err(_) => return,
        };
        let mut fan = self.damage_fanout.borrow_mut();
        let s = wave_damage_summary(&mut doc, &mut fan);
        drop(doc);
        fan.owe(&s);
        fan.marked = Some((Vec::new(), false));
    }

    /// Nodes damaged since the last mark or read, as JSON `{ids, overflow}`, leaving out
    /// `exclude`, its subtree and its ancestors: a control's own hover and focus restyle.
    #[wasm_bindgen(js_name = "paintDamageSince")]
    pub fn paint_damage_since(&self, exclude: u32) -> String {
        self.ensure_layout();
        let mut doc = match self.doc.try_borrow_mut() {
            Ok(d) => d,
            Err(_) => return String::new(),
        };
        let mut fan = self.damage_fanout.borrow_mut();
        let s = wave_damage_summary(&mut doc, &mut fan);
        fan.owe(&s);
        fan.feed_marked(&s);
        let Some((ids, overflow)) = fan.marked.replace((Vec::new(), false)) else {
            return String::new();
        };
        drop(fan);
        let target = self.resolve_node_id(exclude);
        let parent = |id: NodeId| doc.dom.links(id).and_then(|links| links.parent);
        let mut lineage = std::collections::HashSet::new();
        let mut cur = target;
        while let Some(id) = cur {
            lineage.insert(id);
            cur = parent(id);
        }
        let inside = |id: NodeId| {
            let mut cur = Some(id);
            while let Some(c) = cur {
                if Some(c) == target {
                    return true;
                }
                cur = parent(c);
            }
            false
        };
        let kept: Vec<NodeId> = ids
            .into_iter()
            .filter(|&id| doc.dom.links(id).is_some() && !lineage.contains(&id) && !inside(id))
            .collect();
        drop(doc);
        let external: Vec<u32> = kept.iter().map(|&id| self.external_node_id(id)).collect();
        format!("{{\"ids\":{:?},\"overflow\":{}}}", external, overflow)
    }

    /// Document-space ink bounds for the transformed border box and descendants.
    /// Null means no box. Partial frames use it for transform-only damage.
    #[wasm_bindgen(js_name = "inkRect")]
    pub fn ink_rect(&self, node_id: u32) -> Option<Vec<f64>> {
        if self.layout_mode.get() == LayoutMode::Off {
            return None;
        }
        self.ensure_layout_for_read();
        let internal_id = self.resolve_node_id(node_id)?;
        let doc = self.doc.try_borrow().ok()?;
        panic::catch_unwind(panic::AssertUnwindSafe(|| {
            ink_rect_for_node(&doc, internal_id)
        }))
        .ok()
        .flatten()
        .map(|r| vec![r.x0, r.y0, r.x1 - r.x0, r.y1 - r.y0])
    }

    #[wasm_bindgen(js_name = "pinnedRects")]
    pub fn pinned_rects(&self) -> Option<Vec<f64>> {
        if self.layout_mode.get() == LayoutMode::Off {
            return None;
        }
        self.ensure_layout_for_read();
        let scroll = self.page_scroll.get();
        let epoch = self.layout_epoch.get();
        let cache_key = (epoch, scroll.x.to_bits(), scroll.y.to_bits());
        if let Ok(cache) = self.pinned_rects_cache.try_borrow() {
            if let Some(entry) = cache.as_ref() {
                if entry.key == cache_key {
                    let result = entry.rects.clone();
                    drop(cache);
                    return result;
                }
            }
            drop(cache);
        }
        let doc = self.doc.try_borrow().ok()?;
        // Candidates outlive scroll offsets and transform/relayout ticks: only box construction
        // (`position`) or `background-attachment: fixed` changes advance `pinned_candidates_epoch`.
        let candidates_epoch = self.pinned_candidates_epoch.get();
        let cached = if let Ok(cache) = self.pinned_candidates_cache.try_borrow() {
            let hit = cache
                .as_ref()
                .filter(|(key, _)| *key == candidates_epoch)
                .map(|(_, candidates)| candidates.clone());
            drop(cache);
            hit
        } else {
            None
        };
        let candidates = cached.or_else(|| self.scan_pinned_candidates(candidates_epoch, &doc));
        let computed = match candidates {
            None | Some(None) => None,
            Some(Some(ids)) if ids.is_empty() => Some(Vec::new()),
            Some(Some(ids)) => self.compute_pinned_rects(&doc, &ids),
        };
        drop(doc);
        if let Ok(mut cache) = self.pinned_rects_cache.try_borrow_mut() {
            *cache = Some(crate::PinnedRectsCacheEntry {
                key: cache_key,
                rects: computed.clone(),
            });
            drop(cache);
        }
        computed
    }

    /// Scan the tree once per epoch and cache the result; a panicked scan stays uncached.
    fn scan_pinned_candidates(&self, epoch: u32, doc: &WaveDoc) -> Option<Option<Rc<[NodeId]>>> {
        let scanned = panic::catch_unwind(panic::AssertUnwindSafe(|| pinned_candidates(doc))).ok();
        if let Some(found) = scanned.as_ref() {
            if let Ok(mut cache) = self.pinned_candidates_cache.try_borrow_mut() {
                *cache = Some((epoch, found.clone()));
                drop(cache);
            }
        }
        scanned
    }

    fn compute_pinned_rects(&self, doc: &WaveDoc, ids: &[NodeId]) -> Option<Vec<f64>> {
        panic::catch_unwind(panic::AssertUnwindSafe(|| {
            pinned_rects_for(doc, ids, &|id| self.external_node_id(id))
        }))
        .ok()
        .flatten()
    }

    #[wasm_bindgen(js_name = "renderSceneStats")]
    pub fn render_scene_stats(&self, scroll_x: i32, scroll_y: i32) -> String {
        if self.layout_mode.get() == LayoutMode::Off {
            return String::new();
        }
        self.resolve_until_images_settle();
        let mut doc = match self.doc.try_borrow_mut() {
            Ok(d) => d,
            Err(_) => return String::new(),
        };
        let viewport = doc.dom.viewport();
        let w = viewport.width as u32;
        let h = viewport.height as u32;

        let top = scroll_y.max(0) as f32;
        scroll_to_rows(&mut doc, scroll_x.max(0) as f32, (top, top + h as f32));

        let result = panic::catch_unwind(panic::AssertUnwindSafe(|| {
            let mut scene = RecordingScene::new();
            let clip = PhysicalRect {
                x: 0.0,
                y: 0.0,
                width: w as f32,
                height: h as f32,
            };
            doc.paint_into_recording_scene(&mut scene, clip, false);
            scene.stats_json()
        }));
        result.unwrap_or_default()
    }

    #[wasm_bindgen(js_name = "renderScene")]
    pub fn render_scene(
        &self,
        scroll_x: i32,
        scroll_y: i32,
        overdraw_top: u32,
        overdraw_bottom: u32,
        omit_background: bool,
        client_wire: bool,
    ) -> Vec<u8> {
        self.render_scene_inner(
            (scroll_x, scroll_y),
            overdraw_top,
            overdraw_bottom,
            omit_background,
            client_wire,
            false,
        )
    }

    #[wasm_bindgen(js_name = "renderSceneRaw")]
    pub fn render_scene_raw(
        &self,
        scroll_x: i32,
        scroll_y: i32,
        overdraw_top: u32,
        overdraw_bottom: u32,
        omit_background: bool,
        client_wire: bool,
    ) -> Vec<u8> {
        self.render_scene_inner(
            (scroll_x, scroll_y),
            overdraw_top,
            overdraw_bottom,
            omit_background,
            client_wire,
            true,
        )
    }

    /// Keeps the raw scene in linear memory; `stagedScenePtr` locates its
    /// bytes until the next call. JS can copy them into a pooled ArrayBuffer
    /// instead of allocating one for every canvas frame.
    #[wasm_bindgen(js_name = "renderSceneRawStaged")]
    pub fn render_scene_raw_staged(
        &self,
        scroll_x: i32,
        scroll_y: i32,
        overdraw_top: u32,
        overdraw_bottom: u32,
        omit_background: bool,
        client_wire: bool,
    ) -> u32 {
        let scene = self.render_scene_inner(
            (scroll_x, scroll_y),
            overdraw_top,
            overdraw_bottom,
            omit_background,
            client_wire,
            true,
        );
        let len = scene.len() as u32;
        *self.staged_scene.borrow_mut() = scene;
        len
    }

    /// Address of the last staged scene in linear memory.
    #[wasm_bindgen(js_name = "stagedScenePtr")]
    pub fn staged_scene_ptr(&self) -> u32 {
        self.staged_scene.borrow().as_ptr() as u32
    }

    /// Drops the staged scene once JS has its copy. It would lie beside the next one until that
    /// is recorded, and linear memory never gives back what both took.
    #[wasm_bindgen(js_name = "releaseStagedScene")]
    pub fn release_staged_scene(&self) {
        drop(self.staged_scene.take());
    }

    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    fn render_scene_inner(
        &self,
        scroll: (i32, i32),
        overdraw_top: u32,
        overdraw_bottom: u32,
        omit_background: bool,
        client_wire: bool,
        raw_images: bool,
    ) -> Vec<u8> {
        let (scroll_x, scroll_y) = scroll;
        let _ks_span = tracing::info_span!("wasm.record_scene").entered();

        if self.layout_mode.get() == LayoutMode::Off {
            return Vec::new();
        }
        {
            let _sp = tracing::info_span!("wasm.record_scene.layout").entered();
            self.resolve_until_images_settle();
        }
        let mut doc = match self.doc.try_borrow_mut() {
            Ok(d) => d,
            Err(_) => return Vec::new(),
        };
        let viewport = doc.dom.viewport();
        let w = viewport.width as u32;
        let h = viewport.height as u32;
        let sx = scroll_x.max(0) as u32;
        let sy = scroll_y.max(0) as u32;
        let effective_overdraw_top = overdraw_top.min(sy);
        let render_top_y = sy - effective_overdraw_top;
        let render_h = h
            .saturating_add(effective_overdraw_top)
            .saturating_add(overdraw_bottom);
        let rows = (render_top_y as f32, (render_top_y + render_h) as f32);
        scroll_to_rows(&mut doc, sx as f32, rows);

        let mut cache_ref = match self.rbi_glyph_cache.try_borrow_mut() {
            Ok(c) => c,
            Err(_) => return Vec::new(),
        };
        let mut fonts_ref = match self.rbi_font_bytes.try_borrow_mut() {
            Ok(f) => f,
            Err(_) => return Vec::new(),
        };
        let mut images_ref = match self.rbi_image_cache.try_borrow_mut() {
            Ok(i) => i,
            Err(_) => return Vec::new(),
        };

        let mut seen_ref = match self.rbi_glyph_seen.try_borrow_mut() {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };
        let mut tables_ref = match self.rbi_font_tables.try_borrow_mut() {
            Ok(t) => t,
            Err(_) => return Vec::new(),
        };

        let result = panic::catch_unwind(panic::AssertUnwindSafe(|| {
            let _sp = tracing::info_span!("wasm.record_scene.paint").entered();
            let mut scene = if client_wire {
                RecordingScene::new()
            } else {
                RecordingScene::for_replay()
            };
            scene.raw_images = raw_images;
            scene.set_render_region(render_top_y, render_h);
            fn harvest_glyphs(
                scene: &mut RecordingScene,
                cache: &mut HashMap<u64, Vec<u8>>,
                seen: &mut crate::paint::scene_record::GlyphSeen,
                tables: &mut crate::paint::scene_record::FontTableCache,
            ) {
                for (hash, path_bytes) in scene.drain_glyph_outlines() {
                    cache.entry(hash).or_insert(path_bytes);
                }
                *seen = scene.take_glyph_seen();
                *tables = scene.take_font_tables();
            }
            if let Err(panic) = panic::catch_unwind(panic::AssertUnwindSafe(|| {
                scene.set_glyph_seen(std::mem::take(&mut *seen_ref));
                scene.set_font_tables(std::mem::take(&mut *tables_ref));
                let clip = PhysicalRect {
                    x: 0.0,
                    y: 0.0,
                    width: w as f32,
                    height: render_h as f32,
                };
                doc.paint_into_recording_scene(&mut scene, clip, omit_background);
                scene.set_viewport(w, h, sx, sy);
            })) {
                harvest_glyphs(&mut scene, &mut cache_ref, &mut seen_ref, &mut tables_ref);
                panic::resume_unwind(panic);
            }
            harvest_glyphs(&mut scene, &mut cache_ref, &mut seen_ref, &mut tables_ref);
            cache_recorded_resources(&mut scene, &mut fonts_ref, &mut images_ref);
            if let Ok(mut recency) = self.rbi_image_recency.try_borrow_mut() {
                recency.evict_stale(&mut images_ref, &scene);
            }
            scene.finish_framed()
        }));
        let scene = result.unwrap_or_default();
        clear_full_frame_damage(&mut doc);
        scene
    }

    #[wasm_bindgen(js_name = "renderRbiResources")]
    pub fn render_rbi_resources(
        &self,
        glyph_hashes: &[u8],
        font_metric_hashes: &[u8],
        image_hashes: &[u8],
        font_data_hashes: &[u8],
    ) -> Vec<u8> {
        let glyph_cache = match self.rbi_glyph_cache.try_borrow() {
            Ok(c) => c,
            Err(_) => return Vec::new(),
        };
        let font_bytes = match self.rbi_font_bytes.try_borrow() {
            Ok(f) => f,
            Err(_) => return Vec::new(),
        };
        let image_cache = match self.rbi_image_cache.try_borrow() {
            Ok(i) => i,
            Err(_) => return Vec::new(),
        };

        fn parse_hashes(bytes: &[u8]) -> Vec<u64> {
            let end = bytes.len() - (bytes.len() % 8);
            let mut out = Vec::with_capacity(end / 8);
            let mut i = 0;
            while i + 8 <= end {
                let mut buf = [0u8; 8];
                buf.copy_from_slice(&bytes[i..i + 8]);
                out.push(u64::from_le_bytes(buf));
                i += 8;
            }
            out
        }
        let glyphs = parse_hashes(glyph_hashes);
        let fonts = parse_hashes(font_metric_hashes);
        let images = parse_hashes(image_hashes);
        let font_datas = parse_hashes(font_data_hashes);

        let mut resolved_glyphs: Vec<(u64, &[u8])> = Vec::with_capacity(glyphs.len());
        for h in &glyphs {
            if let Some(bytes) = glyph_cache.get(h) {
                resolved_glyphs.push((*h, bytes.as_slice()));
            }
        }
        let mut resolved_fonts: Vec<(u64, Vec<u8>)> = Vec::with_capacity(fonts.len());
        for h in &fonts {
            if let Some((blob, idx)) = font_bytes.get(h) {
                if let Some(metrics) =
                    crate::paint::scene_record::extract_font_metrics(blob.data(), *idx)
                {
                    resolved_fonts.push((*h, metrics));
                }
            }
        }
        enum FontDataRef<'a> {
            Asset(String),
            Blob(&'a [u8]),
        }
        struct ResolvedImage<'a> {
            hash: u64,
            width: u32,
            height: u32,
            format: u8,
            needed: (u32, u32),
            bytes: &'a [u8],
        }
        let mut resolved_font_datas: Vec<(u64, u32, FontDataRef)> =
            Vec::with_capacity(font_datas.len());
        for h in &font_datas {
            if let Some(name) = crate::resources::fonts::font_asset_name_for_hash(*h) {
                let idx = font_bytes.get(h).map(|(_, i)| *i).unwrap_or(0);
                resolved_font_datas.push((*h, idx, FontDataRef::Asset(name.to_string())));
            } else if let Some(key) = crate::resources::fonts::font_engine_key_for_hash(*h) {
                let idx = font_bytes.get(h).map(|(_, i)| *i).unwrap_or(0);
                resolved_font_datas.push((*h, idx, FontDataRef::Asset(key)));
            } else if let Some(url) = crate::resources::fonts::font_url_for_hash(*h) {
                let idx = font_bytes.get(h).map(|(_, i)| *i).unwrap_or(0);
                resolved_font_datas.push((*h, idx, FontDataRef::Asset(url)));
            } else if let Some((blob, idx)) = font_bytes.get(h) {
                resolved_font_datas.push((*h, *idx, FontDataRef::Blob(blob.data())));
            }
        }
        let mut resolved_images: Vec<ResolvedImage<'_>> = Vec::with_capacity(images.len());
        for h in &images {
            if image_cache.get(h).is_none() {
                crate::console_warn_str(&format!(
                    "[ks-rbi] image hash {h} not in rbi_image_cache ({} entries)",
                    image_cache.len()
                ));
            }
            if let Some(info) = image_cache.get(h) {
                let format = if *h & crate::paint::scene_record::ENGINE_KEY_MARKER != 0
                    && info.wire_bytes.data().is_empty()
                {
                    IMAGE_FORMAT_ENGINE_REF
                } else {
                    info.format
                };
                resolved_images.push(ResolvedImage {
                    hash: *h,
                    width: info.width,
                    height: info.height,
                    format,
                    needed: (info.needed_w, info.needed_h),
                    bytes: info.wire_bytes.data(),
                });
            }
        }

        let payload_total: usize = resolved_glyphs
            .iter()
            .map(|(_, p)| p.len() + 1)
            .sum::<usize>()
            + resolved_fonts.iter().map(|(_, p)| p.len()).sum::<usize>()
            + resolved_images
                .iter()
                .map(|image| {
                    if image.format == IMAGE_FORMAT_ENGINE_REF {
                        17
                    } else if image.format == 2 {
                        image.bytes.len() + 17
                    } else {
                        image.bytes.len() + 9
                    }
                })
                .sum::<usize>()
            + resolved_font_datas
                .iter()
                .map(|(_, _, r)| match r {
                    FontDataRef::Asset(n) => n.len() + 5,
                    FontDataRef::Blob(b) => b.len() + 5,
                })
                .sum::<usize>();
        let total = resolved_glyphs.len()
            + resolved_fonts.len()
            + resolved_images.len()
            + resolved_font_datas.len();
        let entry_headers = 13 * total;
        let mut out = Vec::with_capacity(4 + entry_headers + payload_total);
        out.extend_from_slice(&(total as u32).to_le_bytes());
        for (hash, path_bytes) in &resolved_glyphs {
            out.push(crate::paint::scene_record::RBI_RESOURCE_KIND_GLYPH);
            out.extend_from_slice(&hash.to_le_bytes());
            let len = path_bytes.len() as u32 + 1;
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(path_bytes);
            out.push(crate::paint::scene_record::PATH_END_TAG);
        }
        for (hash, metrics) in &resolved_fonts {
            out.push(crate::paint::scene_record::RBI_RESOURCE_KIND_FONT_METRICS);
            out.extend_from_slice(&hash.to_le_bytes());
            out.extend_from_slice(&(metrics.len() as u32).to_le_bytes());
            out.extend_from_slice(metrics);
        }
        for image in &resolved_images {
            out.push(crate::paint::scene_record::RBI_RESOURCE_KIND_IMAGE);
            out.extend_from_slice(&image.hash.to_le_bytes());
            let is_ref = image.format == IMAGE_FORMAT_ENGINE_REF;
            let prefix = if image.format == 2 || is_ref { 17 } else { 9 };
            let body_len = if is_ref { 0 } else { image.bytes.len() };
            out.extend_from_slice(&((body_len + prefix) as u32).to_le_bytes());
            out.extend_from_slice(&image.width.to_le_bytes());
            out.extend_from_slice(&image.height.to_le_bytes());
            out.push(image.format);
            if image.format == 2 || is_ref {
                out.extend_from_slice(&image.needed.0.to_le_bytes());
                out.extend_from_slice(&image.needed.1.to_le_bytes());
            }
            if !is_ref {
                out.extend_from_slice(image.bytes);
            }
        }
        for (hash, idx, r) in &resolved_font_datas {
            out.push(crate::paint::scene_record::RBI_RESOURCE_KIND_FONT_DATA);
            out.extend_from_slice(&hash.to_le_bytes());
            let (ref_type, body): (u8, &[u8]) = match r {
                FontDataRef::Asset(n) => (
                    crate::paint::scene_record::FONT_DATA_REF_ASSET,
                    n.as_bytes(),
                ),
                FontDataRef::Blob(b) => (crate::paint::scene_record::FONT_DATA_REF_BLOB, b),
            };
            out.extend_from_slice(&((body.len() + 5) as u32).to_le_bytes());
            out.push(ref_type);
            out.extend_from_slice(&idx.to_le_bytes());
            out.extend_from_slice(body);
        }
        out
    }

    #[wasm_bindgen(js_name = "renderSceneInlineResources")]
    pub fn render_scene_inline_resources(
        &self,
        scene: &[u8],
        have_images: &[u8],
        have_fonts: &[u8],
    ) -> Vec<u8> {
        let header = match crate::paint::scene_decode::parse_header(scene) {
            Ok(h) => h,
            Err(_) => return Vec::new(),
        };
        let resources = match crate::paint::scene_decode::parse_resources(scene, &header) {
            Ok(r) => r,
            Err(_) => return Vec::new(),
        };
        let have_img = unpack_u64_set(have_images);
        let have_fnt = unpack_u64_set(have_fonts);
        let mut image_hashes: Vec<u8> = Vec::new();
        for (hash, res) in &resources.by_hash {
            if res.format != 0 && !have_img.contains(hash) {
                image_hashes.extend_from_slice(&hash.to_le_bytes());
            }
        }
        let mut font_data_hashes: Vec<u8> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for meta in resources.font_meta.values() {
            if meta.blob_hash != 0 {
                let key =
                    crate::paint::scene_record::font_data_key(meta.blob_hash, meta.face_index);
                if seen.insert(key) && !have_fnt.contains(&key) {
                    font_data_hashes.extend_from_slice(&key.to_le_bytes());
                }
            }
        }
        if image_hashes.is_empty() && font_data_hashes.is_empty() {
            return Vec::new();
        }
        self.render_rbi_resources(&[], &[], &image_hashes, &font_data_hashes)
    }

    #[wasm_bindgen(js_name = "renderSceneRoundtrip")]
    pub fn render_scene_roundtrip(&self, scroll_x: i32, scroll_y: i32) -> String {
        if self.layout_mode.get() == LayoutMode::Off {
            return String::new();
        }
        self.resolve_until_images_settle();
        let mut doc = match self.doc.try_borrow_mut() {
            Ok(d) => d,
            Err(_) => return String::new(),
        };
        let viewport = doc.dom.viewport();
        let w = viewport.width as u32;
        let h = viewport.height as u32;
        let sx = scroll_x.max(0) as u32;
        let sy = scroll_y.max(0) as u32;
        scroll_to_rows(&mut doc, sx as f32, (sy as f32, (sy + h) as f32));

        let result = panic::catch_unwind(panic::AssertUnwindSafe(|| {
            let mut scene = RecordingScene::new();
            let clip = PhysicalRect {
                x: 0.0,
                y: 0.0,
                width: w as f32,
                height: h as f32,
            };
            doc.paint_into_recording_scene(&mut scene, clip, false);
            scene.set_viewport(w, h, sx, sy);

            let enc_fill = scene.fill_count();
            let enc_stroke = scene.stroke_count();
            let enc_push_layer = scene.push_layer_count();
            let enc_push_clip = scene.push_clip_layer_count();
            let enc_pop = scene.pop_layer_count();
            let enc_glyph_runs = scene.glyph_run_count();
            let enc_glyphs = scene.glyph_count();
            let enc_fonts = scene.font_count();
            let enc_images = scene.image_count();
            let enc_ops = scene.op_count();
            let op_stream_len = scene.op_stream().len();

            let framed = scene.finish_framed();
            let framed_len = framed.len();

            let mut vis = crate::paint::scene_decode::StatsVisitor::default();
            let header_res = crate::paint::scene_decode::parse_header(&framed);
            let (decode_ok, decode_err) =
                match crate::paint::scene_decode::decode(&framed, &mut vis) {
                    Ok(_h) => (true, String::new()),
                    Err(e) => (false, e.to_string()),
                };
            let (dec_res_count, dec_res_bytes, dec_glyph_outlines, dec_font_meta, resources_ok) =
                match header_res.as_ref() {
                    Ok(h) => match crate::paint::scene_decode::parse_resources(&framed, h) {
                        Ok(r) => {
                            let bytes_total: usize = r.by_hash.values().map(|e| e.data.len()).sum();
                            let all_op_hashes_resolved = vis
                                .distinct_image_hashes
                                .iter()
                                .all(|h| r.by_hash.contains_key(h));
                            let all_fonts_resolved = vis
                                .distinct_font_ids
                                .iter()
                                .all(|fid| r.font_meta.contains_key(fid));
                            let ok = r.by_hash.len() == enc_images
                                && all_op_hashes_resolved
                                && all_fonts_resolved;
                            (
                                r.by_hash.len(),
                                bytes_total,
                                r.glyph_outlines.len(),
                                r.font_meta.len(),
                                ok,
                            )
                        }
                        Err(_) => (0, 0, 0, 0, false),
                    },
                    Err(_) => (0, 0, 0, 0, false),
                };

            let round_trip_ok = decode_ok
                && resources_ok
                && vis.fill == enc_fill
                && vis.stroke == enc_stroke
                && vis.push_layer == enc_push_layer
                && vis.push_clip_layer == enc_push_clip
                && vis.pop_layer == enc_pop
                && (vis.glyph_run + vis.text_run) == enc_glyph_runs
                && vis.distinct_font_ids.len() == enc_fonts
                && vis.distinct_image_hashes.len() == enc_images;

            format!(
                concat!(
                    "{{",
                    "\"framedBytes\":{fb},",
                    "\"headerBytes\":{hb},",
                    "\"opStreamBytes\":{ob},",
                    "\"encoder\":{{\"opCount\":{eo},\"fill\":{ef},\"stroke\":{es},\"pushLayer\":{epl},\"pushClipLayer\":{epc},\"popLayer\":{epo},\"glyphRun\":{egr},\"glyphs\":{egs},\"fonts\":{efc},\"images\":{eic}}},",
                    "\"decoder\":{{\"fill\":{df},\"stroke\":{ds},\"pushLayer\":{dpl},\"pushClipLayer\":{dpc},\"popLayer\":{dpo},\"glyphRun\":{dgr},\"glyphs\":{dgs},\"fonts\":{dfc},\"images\":{dic}}},",
                    "\"paints\":{{\"solid\":{dps},\"gradient\":{dpg},\"image\":{dpi},\"gradientStops\":{dgst}}},",
                    "\"resources\":{{\"count\":{drc},\"totalBytes\":{drb},\"ok\":{ro},\"glyphOutlines\":{dgo},\"fontMeta\":{dfm}}},",
                    "\"roundTripOk\":{rt},",
                    "\"decodeOk\":{dk},",
                    "\"decodeError\":\"{de}\"",
                    "}}"
                ),
                fb = framed_len,
                hb = crate::paint::scene_record::HEADER_SIZE,
                ob = op_stream_len,
                eo = enc_ops,
                ef = enc_fill, es = enc_stroke,
                epl = enc_push_layer, epc = enc_push_clip, epo = enc_pop,
                egr = enc_glyph_runs, egs = enc_glyphs,
                efc = enc_fonts, eic = enc_images,
                df = vis.fill, ds = vis.stroke,
                dpl = vis.push_layer, dpc = vis.push_clip_layer, dpo = vis.pop_layer,
                dgr = vis.glyph_run, dgs = vis.glyph_total,
                dfc = vis.distinct_font_ids.len(), dic = vis.distinct_image_hashes.len(),
                dps = vis.solid_paints, dpg = vis.gradient_paints, dpi = vis.image_paints,
                dgst = vis.gradient_stops,
                drc = dec_res_count, drb = dec_res_bytes, ro = resources_ok,
                dgo = dec_glyph_outlines, dfm = dec_font_meta,
                rt = round_trip_ok,
                dk = decode_ok,
                de = decode_err.replace('"', "'"),
            )
        }));
        result.unwrap_or_default()
    }
}

#[cfg(test)]
mod rbi_have_keys {
    use super::unpack_u64_set;

    #[test]
    fn reads_little_endian_keys() {
        let mut b = Vec::new();
        b.extend_from_slice(&1u64.to_le_bytes());
        b.extend_from_slice(&0xDEAD_BEEF_1234_5678u64.to_le_bytes());
        let got = unpack_u64_set(&b);
        assert!(got.contains(&1));
        assert!(got.contains(&0xDEAD_BEEF_1234_5678));
        assert_eq!(got.len(), 2);
    }

    #[test]
    fn empty_means_nothing_delivered() {
        assert!(unpack_u64_set(&[]).is_empty());
    }

    #[test]
    fn a_truncated_tail_is_dropped_not_misread() {
        let mut b = 7u64.to_le_bytes().to_vec();
        b.extend_from_slice(&[9, 9, 9]);
        let got = unpack_u64_set(&b);
        assert_eq!(got.len(), 1);
        assert!(got.contains(&7));
    }
}
