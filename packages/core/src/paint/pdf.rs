// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Splits document content into printable vertical bands and records paint scenes for each page.

use std::collections::HashMap;

use rustc_hash::{FxHashMap, FxHashSet};

mod page_cut;
mod page_plan;

use wave_dom::NodeId;
use wave_layout::box_tree::BoxKind;
use wave_layout::geometry::PhysicalRect;
use wave_layout::sort::stable_by;
use wave_layout::style_extract::DisplayMode;
use wave_layout::view::{LayoutView, Piece, Rounded};
use wave_layout::{BoxId, FragmentId};

use crate::paint::render::root_scroll;
use crate::paint::scene_record::{ImageInfo, RecordingScene};
use crate::wave_doc::WaveDoc;

use page_plan::lay_out_for_width;
pub(crate) use page_plan::{plan_pages, BandPlanner, PageSize, PageSizes, PlannedPage};

const MAX_PAGES: u32 = 200;
/// Pages a print stream shapes or records before dropping text far from the next page.
pub(crate) const EVICT_PAGES: usize = 8;

/// The document rows a print of pages `page_height` tall can reach: a band is
/// at most a page tall, and there are at most [`MAX_PAGES`] of them.
pub(crate) fn max_printed_height(page_height: u32) -> f64 {
    MAX_PAGES as f64 * page_height as f64
}

pub(crate) fn record_doc_pdf_scenes(
    doc: &mut WaveDoc,
    content_w: u32,
    content_h: u32,
    fonts_ref: &mut HashMap<u64, (peniko::Blob<u8>, u32)>,
    images_ref: &mut HashMap<u64, ImageInfo>,
    seen_images: &mut Vec<u64>,
) -> Vec<u8> {
    let first = PageSize {
        width: content_w,
        height: content_h,
    };
    let sizes = PageSizes { first, later: None };
    let mut writer = PageWriter {
        fonts_ref,
        images_ref,
        seen_images,
        scene: RecordingScene::for_pdf(),
        style_cache: wave_paint::stacking::PlanStyleCache::default(),
        // The page count is patched in once the stream knows how many pages there are.
        out: vec![0u8; 4],
        pages: 0,
        max_page: 0,
        presized: false,
    };
    // Auto content keeps all rows shaped and plans at once; others shape one band at a time.
    if doc.layout.inline_keep_extent().is_some() {
        let pages = plan_pages(doc, &sizes);
        let total = pages.len() as f64;
        for page in &pages {
            writer.record(doc, page);
            writer.grow(writer.pages as f64, total);
        }
    } else {
        let mut planner = BandPlanner::new(doc, sizes);
        let total_height = planner.total_height().min(max_printed_height(content_h));
        while let Some(page) = planner.next_page(doc) {
            writer.record(doc, &page);
            let end = page.main.rows.1;
            if planner.has_next() {
                writer.grow(end, total_height);
            }
            planner.evict_if_due(doc, Some((end, end + f64::from(content_h))));
        }
    }
    writer.out[0..4].copy_from_slice(&(writer.pages as u32).to_le_bytes());
    writer.out
}

/// Writes each recorded page into the output envelope and keeps its capacity near the
/// document's projected size.
struct PageWriter<'a> {
    fonts_ref: &'a mut HashMap<u64, (peniko::Blob<u8>, u32)>,
    images_ref: &'a mut HashMap<u64, ImageInfo>,
    seen_images: &'a mut Vec<u64>,
    scene: RecordingScene,
    style_cache: wave_paint::stacking::PlanStyleCache,
    out: Vec<u8>,
    pages: usize,
    max_page: usize,
    presized: bool,
}

impl PageWriter<'_> {
    fn record(&mut self, doc: &mut WaveDoc, page: &PlannedPage) {
        let start = self.out.len();
        self.out.extend_from_slice(&0u32.to_le_bytes());
        record_doc_pdf_page(
            doc,
            page,
            self.fonts_ref,
            self.images_ref,
            self.seen_images,
            PdfPageBuffer {
                scene: &mut self.scene,
                out: &mut self.out,
                cache: Some(&mut self.style_cache),
            },
        );
        let len = self.out.len() - start - 4;
        self.out[start..start + 4].copy_from_slice(&(len as u32).to_le_bytes());
        self.pages += 1;
        self.max_page = self.max_page.max(len);
    }

    /// `done` and `total` are document rows, or pages.
    fn grow(&mut self, done: f64, total: f64) {
        if self.pages < 2 || total <= 0.0 || done >= total {
            return;
        }
        let needed = self.out.len().saturating_add(self.max_page);
        if self.presized {
            if self.out.capacity() >= needed {
                return;
            }
        } else if done < total * 0.05 {
            // Let the buffer grow geometrically until a few pages show the document's size.
            return;
        } else {
            self.presized = true;
        }
        let estimate = (self.out.len() as f64 * (total / done)) as usize;
        let wanted = estimate.saturating_add(estimate / 16).max(needed);
        if self.out.capacity() < wanted {
            self.out.reserve_exact(wanted - self.out.len());
        }
    }
}

/// Drops shaped rows far from the next page; eviction only runs over the text budget.
pub(crate) fn evict_outside_page(doc: &mut WaveDoc, rows: Option<(f64, f64)>) {
    let extent = rows.map(|(top, bottom)| (top as f32, bottom as f32));
    doc.layout.set_inline_keep_extent(extent);
    doc.layout.evict_far_text();
}

pub(crate) struct PdfPageBuffer<'a> {
    pub scene: &'a mut RecordingScene,
    pub out: &'a mut Vec<u8>,
    pub cache: Option<&'a mut wave_paint::stacking::PlanStyleCache>,
}

pub(crate) fn record_doc_pdf_page(
    doc: &mut WaveDoc,
    page: &PlannedPage,
    fonts_ref: &mut HashMap<u64, (peniko::Blob<u8>, u32)>,
    images_ref: &mut HashMap<u64, ImageInfo>,
    seen_images: &mut Vec<u64>,
    mut buffer: PdfPageBuffer<'_>,
) {
    let stripe_h = page.height().ceil().max(1.0) as u32;
    let y_top = page.main.rows.0;
    let (shown_top, shown_bottom) = page.shown_rows();
    // A page band moves the viewport scroll and the keep extent. Restore both before returning,
    // or the last band's scroll leaks into hit testing and geometry after the PDF stream ends.
    let entry_print = doc.dom.is_print_media();
    let entry_keep = doc.layout.inline_keep_extent();
    let entry_scroll = root_scroll(doc);
    doc.dom.set_media_type(true);
    doc.layout
        .set_inline_keep_extent(Some((shown_top as f32, shown_bottom as f32)));
    if lay_out_for_width(doc, page.width) {
        if let Some(cache) = buffer.cache.as_deref_mut() {
            *cache = wave_paint::stacking::PlanStyleCache::default();
        }
    }
    doc.layout.set_page_scroll(0.0, y_top as f32);
    {
        let WaveDoc {
            dom, layout, text, ..
        } = doc;
        layout.ensure_visible_inline_shaped(dom, text);
    }
    let PdfPageBuffer {
        scene,
        out,
        mut cache,
    } = buffer;
    scene.reset_page();
    scene.set_render_region(y_top as u32, stripe_h);
    // The replay paints the page's white background unless the caller omits it.
    if page.repeats_groups() {
        for part in page.parts() {
            doc.layout
                .set_page_scroll(0.0, (part.rows.0 - part.place) as f32);
            let clip = PhysicalRect {
                x: part.columns.0,
                y: part.place as f32,
                width: part.columns.1 - part.columns.0,
                height: (part.rows.1 - part.rows.0) as f32,
            };
            doc.paint_page_part(scene, clip, cache.as_deref_mut());
        }
    } else {
        let clip = PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: page.width as f32,
            height: page.height() as f32,
        };
        doc.paint_page(scene, clip, cache);
    }
    scene.set_viewport(page.width, stripe_h, 0, y_top as u32);
    seen_images.extend(scene.image_hashes());
    crate::paint::render::cache_recorded_resources(scene, fonts_ref, images_ref);
    scene.write_framed(out);
    evict_recorded_page_layouts(doc);
    doc.layout.set_inline_keep_extent(entry_keep);
    doc.layout.set_page_scroll(entry_scroll.x, entry_scroll.y);
    doc.dom.set_media_type(entry_print);
}

/// Release text shaped only for recorded pages. A layout pass here would build a second
/// fragment tree while the output envelope is still live.
pub(crate) fn evict_recorded_page_layouts(doc: &mut WaveDoc) {
    if doc.layout.inline_keep_extent().is_some() {
        return;
    }
    doc.layout.evict_far_text();
}

fn walk_fragments(view: LayoutView<'_>, visit: &mut impl FnMut(Piece)) {
    let Some(root) = view.root_piece() else {
        return;
    };
    let mut stack = vec![root];
    while let Some(piece) = stack.pop() {
        if view.border_box(piece).is_none() {
            continue;
        }
        visit(piece);
        let mut children = Vec::new();
        for child in view.children(piece) {
            children.push(child);
        }
        for child in children.into_iter().rev() {
            stack.push(child);
        }
    }
}

/// Boxes whose fragment subtree holds a clipping box, plus the unbounded children of each parent.
#[derive(Default)]
pub(crate) struct BandClips {
    boxes: FxHashSet<BoxId>,
    specials: FxHashMap<u32, Vec<u32>>,
}

impl BandClips {
    pub(crate) fn collect(doc: &WaveDoc) -> Self {
        let view = doc.layout.view();
        let mut boxes: FxHashSet<BoxId> = FxHashSet::default();
        walk_fragments(view, &mut |piece| {
            if !view.clips_overflow(piece) {
                return;
            }
            let mut child = piece;
            let mut child_box = view.box_id(child);
            loop {
                let Some(box_id) = child_box else { break };
                if !boxes.insert(box_id) {
                    break;
                }
                let Some(parent) = view.parent(child) else {
                    break;
                };
                child = parent;
                child_box = view.box_id(child);
            }
        });
        let mut specials: FxHashMap<u32, Vec<u32>> = FxHashMap::default();
        walk_fragments(view, &mut |piece| {
            if !view.box_id(piece).is_some_and(|id| boxes.contains(&id)) {
                return;
            }
            for child in view.children(piece) {
                if view.box_id(child).is_some_and(|id| boxes.contains(&id)) {
                    specials
                        .entry(piece.index())
                        .or_default()
                        .push(child.index());
                }
            }
        });
        Self { boxes, specials }
    }

    fn is_unbounded(&self, view: LayoutView<'_>, piece: Piece) -> bool {
        view.box_id(piece)
            .map_or(true, |box_id| self.boxes.contains(&box_id))
    }

    fn specials_for(&self, piece: Piece) -> Option<&[u32]> {
        self.specials.get(&piece.index()).map(Vec::as_slice)
    }

    fn specials_current(&self, view: LayoutView<'_>, parent: Piece, list: &[u32]) -> bool {
        list.iter().all(|&index| {
            let Some(id) = FragmentId::from_index(index) else {
                return false;
            };
            let child = view.piece(id);
            view.parent(child) == Some(parent)
                && view.border_box(child).is_some()
                && view
                    .box_id(child)
                    .is_some_and(|id| self.boxes.contains(&id))
        })
    }
}

/// Whether the fragment's layout ink, or its whole subtree when unclipped, can meet `band`.
fn band_hits(
    view: LayoutView<'_>,
    piece: Piece,
    abs_y: f32,
    border: PhysicalRect,
    band: (f32, f32),
) -> bool {
    let ink = view.ink_overflow(piece).unwrap_or(border);
    let (dy, height) = if ink.width <= 0.0 || ink.height <= 0.0 {
        (0.0, border.height)
    } else if ink == border {
        (0.0, ink.height)
    } else {
        (ink.y, ink.height)
    };
    let top = abs_y + dy;
    let bottom = top + height;
    if !top.is_finite() || !bottom.is_finite() {
        return true;
    }
    top < band.1 && bottom > band.0
}

fn walk_band(
    view: LayoutView<'_>,
    band: (f32, f32),
    clips: &BandClips,
    visit: &mut impl FnMut(Piece, f32, PhysicalRect),
) {
    let Some(root) = view.root_piece() else {
        return;
    };
    let Some(Rounded(root_border)) = view.border_box(root) else {
        return;
    };
    let mut stack = vec![(root, root_border.y)];
    while let Some((piece, abs_y)) = stack.pop() {
        let Some(Rounded(border)) = view.border_box(piece) else {
            continue;
        };
        let unbounded = clips.is_unbounded(view, piece);
        if !unbounded && !band_hits(view, piece, abs_y, border, band) {
            continue;
        }
        visit(piece, abs_y, border);
        let specials = clips.specials_for(piece);
        let current = specials.map_or(true, |list| clips.specials_current(view, piece, list));
        let mut used_index = false;
        if current {
            if let Some(id) = FragmentId::from_index(piece.index()) {
                if let Some(index) = view.child_index().get(id) {
                    let rel_top = band.0 - abs_y;
                    let rel_bottom = band.1 - abs_y;
                    index.visit_rev(rel_top, rel_bottom, |child_id| {
                        let child = view.piece(child_id);
                        if specials.is_some_and(|list| list.contains(&child.index())) {
                            return;
                        }
                        if let Some(Rounded(child_border)) = view.border_box(child) {
                            stack.push((child, abs_y + child_border.y));
                        }
                    });
                    if let Some(list) = specials {
                        for &child_index in list.iter().rev() {
                            let Some(child_id) = FragmentId::from_index(child_index) else {
                                continue;
                            };
                            let child = view.piece(child_id);
                            if let Some(Rounded(child_border)) = view.border_box(child) {
                                stack.push((child, abs_y + child_border.y));
                            }
                        }
                    }
                    used_index = true;
                }
            }
        }
        if used_index {
            continue;
        }
        let children: Vec<Piece> = view.children(piece).collect();
        for child in children.into_iter().rev() {
            if let Some(Rounded(child_border)) = view.border_box(child) {
                stack.push((child, abs_y + child_border.y));
            }
        }
    }
}

/// Break ranges and orphan guards of one page band, from a band-pruned walk.
pub(crate) fn collect_band_breaks_at(
    doc: &WaveDoc,
    band: (f32, f32),
    clips: &BandClips,
) -> (Vec<(f32, f32)>, Vec<(f32, f32)>) {
    let mut ranges = Vec::with_capacity(1024);
    let mut guards = Vec::new();
    let view = doc.layout.view();
    walk_band(view, band, clips, &mut |piece, abs_y, border| {
        if !abs_y.is_finite() {
            return;
        }
        let style = view.box_style(piece);
        let monolithic = matches!(
            view.box_kind(piece),
            Some(BoxKind::Replaced | BoxKind::InlineBlock)
        ) || matches!(
            style.map(|style| style.display),
            Some(DisplayMode::InlineFlex | DisplayMode::InlineGrid | DisplayMode::InlineTable)
        );
        let height = border.height;
        if monolithic && height > 0.5 && abs_y < band.1 && abs_y + height > band.0 {
            ranges.push((abs_y, abs_y + height));
        }
        let orphans = style.map_or(0, |style| usize::from(style.orphans().max(1)));
        let mut tops = Vec::new();
        for line in view.lines(piece) {
            let line_rect = line.rect();
            let l_top = abs_y + line_rect.y;
            let l_bot = l_top + line_rect.height;
            let valid = l_top.is_finite() && l_bot.is_finite() && l_bot > l_top;
            if valid && l_top < band.1 && l_bot > band.0 {
                ranges.push((l_top, l_bot));
            }
            if orphans >= 2 && l_top.is_finite() {
                tops.push(l_top);
            }
        }
        if orphans >= 2 && tops.len() >= orphans {
            tops.sort_by(f32::total_cmp);
            let guard_end = tops[orphans - 1];
            if guard_end > abs_y + 0.5 && abs_y < band.1 && guard_end > band.0 {
                guards.push((abs_y, guard_end));
            }
        }
    });
    (ranges, guards)
}

fn document_height(doc: &WaveDoc) -> f64 {
    let view = doc.layout.view();
    let mut max_bottom = doc.dom.viewport().height;
    walk_fragments(view, &mut |piece| {
        let Some(rect) = view.absolute_layout_rect(piece) else {
            return;
        };
        let overflow = if view.clips_overflow(piece) {
            rect.height
        } else {
            let Some(overflow) = view.scroll_overflow(piece) else {
                return;
            };
            overflow.height
        };
        let bottom = rect.y + rect.height.max(overflow);
        if bottom.is_finite() {
            max_bottom = max_bottom.max(bottom);
        }
    });
    f64::from(max_bottom)
}

fn select_band_end(
    y_cur: f64,
    total_height: f64,
    page_height: f64,
    forced_breaks: &[f32],
    author_unbreakable: &[(f32, f32)],
    heuristic_unbreakable: &[(f32, f32)],
    orphan_guards: &[(f32, f32)],
) -> f64 {
    let y_ideal = (y_cur + page_height).min(total_height);
    if let Some(&f) = forced_breaks
        .iter()
        .find(|&&f| (f as f64) > y_cur + 1.0 && (f as f64) < y_ideal - 0.5)
    {
        return f as f64;
    }
    if y_ideal >= total_height {
        return total_height;
    }
    let progress_floor = (y_cur + 1.0) as f32;
    let y1 = safe_break_above(author_unbreakable, y_ideal as f32, progress_floor);
    let y2 = safe_break_above(heuristic_unbreakable, y1, progress_floor);
    let y3 = if y2 < y1 {
        safe_break_above(author_unbreakable, y2, progress_floor)
    } else {
        y2
    };
    let y4 = orphan_break_above(orphan_guards, y3, progress_floor);
    (y4 as f64).max(y_cur + 1.0)
}

fn collect_break_intents(doc: &WaveDoc) -> (Vec<f32>, Vec<(f32, f32)>) {
    use style::values::specified::box_::{BreakBetween, BreakWithin};
    let mut forced: Vec<f32> = Vec::new();
    let mut avoid: Vec<(f32, f32)> = Vec::new();
    let view = doc.layout.view();
    for (node, _) in doc.dom.iter_nodes() {
        if doc.dom.element(node).is_none() {
            continue;
        }
        let Some((before, after, inside)) = doc.dom.with_computed_style(node, |styles| {
            let box_style = styles.get_box();
            (
                *box_style.get_break_before(),
                *box_style.get_break_after(),
                *box_style.get_break_inside(),
            )
        }) else {
            continue;
        };
        if before == BreakBetween::Auto
            && after == BreakBetween::Auto
            && inside == BreakWithin::Auto
        {
            continue;
        }
        let Some((top, bot)) = node_y_span(view, node) else {
            continue;
        };
        let forces = |v: BreakBetween| {
            matches!(
                v,
                BreakBetween::Page
                    | BreakBetween::Always
                    | BreakBetween::Left
                    | BreakBetween::Right
                    | BreakBetween::Recto
                    | BreakBetween::Verso
            )
        };
        if forces(before) {
            forced.push(top);
        }
        if forces(after) {
            forced.push(bot);
        }
        if bot - top > 0.5 && matches!(inside, BreakWithin::Avoid | BreakWithin::AvoidPage) {
            avoid.push((top, bot));
        }
    }
    stable_by(&mut forced, &mut |a: &f32, b: &f32| {
        a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal)
    });
    forced.dedup_by(|a, b| (*a - *b).abs() < 0.5);
    (forced, avoid)
}

fn node_y_span(view: LayoutView<'_>, node: NodeId) -> Option<(f32, f32)> {
    let mut span: Option<(f32, f32)> = None;
    for piece in view.own_pieces(node) {
        let Some(rect) = view.absolute_layout_rect(piece) else {
            continue;
        };
        let (top, bot) = (rect.y, rect.y + rect.height);
        if !top.is_finite() || !bot.is_finite() {
            continue;
        }
        span = Some(match span {
            Some((start, end)) => (start.min(top), end.max(bot)),
            None => (top, bot),
        });
    }
    span
}

/// Ranges a page break may not fall inside: line boxes and monolithic boxes
/// (replaced elements and atomic inlines) whose rows meet `band`. Other boxes are sliced.
fn collect_line_ranges(doc: &WaveDoc, band: (f32, f32)) -> Vec<(f32, f32)> {
    let mut out: Vec<(f32, f32)> = Vec::with_capacity(1024);
    let view = doc.layout.view();
    walk_fragments(view, &mut |piece| {
        let Some(rect) = view.absolute_layout_rect(piece) else {
            return;
        };
        let (top, h) = (rect.y, rect.height);
        if !top.is_finite() {
            return;
        }
        let monolithic = matches!(
            view.box_kind(piece),
            Some(BoxKind::Replaced | BoxKind::InlineBlock)
        ) || matches!(
            view.box_style(piece).map(|style| style.display),
            Some(DisplayMode::InlineFlex | DisplayMode::InlineGrid | DisplayMode::InlineTable)
        );
        if monolithic && h > 0.5 && top < band.1 && top + h > band.0 {
            out.push((top, top + h));
        }
        for line in view.lines(piece) {
            let line_rect = line.rect();
            let l_top = top + line_rect.y;
            let l_bot = l_top + line_rect.height;
            let valid = l_top.is_finite() && l_bot.is_finite() && l_bot > l_top;
            if valid && l_top < band.1 && l_bot > band.0 {
                out.push((l_top, l_bot));
            }
        }
    });
    out
}

/// Break positions a block's `orphans` count forbids: from the block's top to the
/// top of the first allowed last line, for guards whose rows meet `band`.
fn collect_orphan_guards(doc: &WaveDoc, band: (f32, f32)) -> Vec<(f32, f32)> {
    let mut out: Vec<(f32, f32)> = Vec::new();
    let view = doc.layout.view();
    walk_fragments(view, &mut |piece| {
        let Some(orphans) = view
            .box_style(piece)
            .map(|style| usize::from(style.orphans().max(1)))
        else {
            return;
        };
        if orphans < 2 {
            return;
        }
        let Some(rect) = view.absolute_layout_rect(piece) else {
            return;
        };
        if !rect.y.is_finite() {
            return;
        }
        let mut tops: Vec<f32> = view
            .lines(piece)
            .map(|line| rect.y + line.rect().y)
            .filter(|top| top.is_finite())
            .collect();
        if tops.len() < orphans {
            return;
        }
        tops.sort_by(f32::total_cmp);
        let guard_end = tops[orphans - 1];
        if guard_end > rect.y + 0.5 && rect.y < band.1 && guard_end > band.0 {
            out.push((rect.y, guard_end));
        }
    });
    out
}

/// Merges overlapping ranges. Height is not capped: a tall unbreakable range still
/// moves the break to its start, and the band loop's progress floor slices it.
fn merge_break_intervals(ranges: &[(f32, f32)]) -> Vec<(f32, f32)> {
    const EPSILON: f32 = 0.25;
    let mut filtered: Vec<(f32, f32)> = ranges.iter().copied().filter(|&(t, b)| b > t).collect();
    stable_by(&mut filtered, &mut |a: &(f32, f32), b: &(f32, f32)| {
        a.0.partial_cmp(&b.0).unwrap_or(core::cmp::Ordering::Equal)
    });
    let mut out: Vec<(f32, f32)> = Vec::with_capacity(filtered.len());
    for (t, b) in filtered {
        if let Some(last) = out.last_mut() {
            if t < last.1 - EPSILON {
                if b > last.1 {
                    last.1 = b;
                }
                continue;
            }
        }
        out.push((t, b));
    }
    out
}

fn safe_break_above(unbreakable: &[(f32, f32)], ideal: f32, lower_bound: f32) -> f32 {
    for &(t, b) in unbreakable {
        if t < ideal && ideal < b {
            if t > lower_bound && t.is_finite() {
                return t;
            }
            return ideal;
        }
    }
    ideal
}

/// Like [`safe_break_above`], with the range end included: the first forbidden
/// line top is itself a forbidden break position.
fn orphan_break_above(guards: &[(f32, f32)], ideal: f32, lower_bound: f32) -> f32 {
    for &(t, b) in guards {
        if t < ideal && ideal <= b {
            if t > lower_bound && t.is_finite() {
                return t;
            }
            return ideal;
        }
    }
    ideal
}

#[cfg(test)]
mod band_tests {
    use super::{max_printed_height, merge_break_intervals, select_band_end, MAX_PAGES};

    const PAGE: f64 = 1000.0;
    const TOTAL: f64 = 5000.0;

    #[test]
    fn print_cap_bounds_reachable_rows() {
        assert_eq!(max_printed_height(100), MAX_PAGES as f64 * 100.0);
    }

    #[test]
    fn merge_break_intervals_joins_overlapping_ranges() {
        let merged = merge_break_intervals(&[(0.0, 10.0), (9.5, 20.0), (30.0, 40.0)]);
        assert_eq!(merged, vec![(0.0, 20.0), (30.0, 40.0)]);
    }

    #[test]
    fn merge_break_intervals_keeps_ranges_taller_than_a_page() {
        let merged = merge_break_intervals(&[(300.0, 1900.0)]);
        assert_eq!(merged, vec![(300.0, 1900.0)]);
    }

    #[test]
    fn no_intent_no_overlap_breaks_at_ideal() {
        let y = select_band_end(0.0, TOTAL, PAGE, &[], &[], &[], &[]);
        assert_eq!(y, 1000.0);
    }

    #[test]
    fn forced_break_wins_inside_the_band() {
        let y = select_band_end(0.0, TOTAL, PAGE, &[400.0], &[], &[], &[]);
        assert_eq!(y, 400.0);
    }

    #[test]
    fn forced_break_behind_cursor_is_ignored() {
        let y = select_band_end(1000.0, TOTAL, PAGE, &[400.0], &[], &[], &[]);
        assert_eq!(y, 2000.0);
    }

    #[test]
    fn author_avoid_snaps_past_the_half_page_floor() {
        let y = select_band_end(0.0, TOTAL, PAGE, &[], &[(300.0, 1900.0)], &[], &[]);
        assert_eq!(y, 300.0);
    }

    #[test]
    fn heuristic_avoid_snaps_to_the_range_start() {
        let y = select_band_end(0.0, TOTAL, PAGE, &[], &[], &[(300.0, 1900.0)], &[]);
        assert_eq!(y, 300.0);
    }

    #[test]
    fn avoid_block_starting_at_band_top_gets_cut() {
        let y = select_band_end(0.0, TOTAL, PAGE, &[], &[(0.0, 2500.0)], &[], &[]);
        assert_eq!(y, 1000.0);
    }

    #[test]
    fn heuristic_resnap_cannot_reenter_author_extent() {
        let y = select_band_end(
            0.0,
            TOTAL,
            PAGE,
            &[],
            &[(700.0, 1200.0)],
            &[(600.0, 1100.0)],
            &[],
        );
        assert_eq!(y, 600.0);
    }

    #[test]
    fn orphan_guard_moves_the_break_to_the_block_top() {
        let y = select_band_end(0.0, TOTAL, PAGE, &[], &[], &[], &[(900.0, 1000.0)]);
        assert_eq!(y, 900.0);
    }

    #[test]
    fn orphan_guard_after_its_end_keeps_the_break() {
        let y = select_band_end(0.0, TOTAL, PAGE, &[], &[], &[], &[(800.0, 900.0)]);
        assert_eq!(y, 1000.0);
    }

    #[test]
    fn last_band_reaches_total_height() {
        let y = select_band_end(4500.0, TOTAL, PAGE, &[], &[], &[], &[]);
        assert_eq!(y, TOTAL);
    }

    #[test]
    fn progress_is_guaranteed() {
        let y = select_band_end(
            0.0,
            TOTAL,
            PAGE,
            &[],
            &[(0.5, 4999.0)],
            &[(0.5, 4999.0)],
            &[],
        );
        assert!(y > 0.0);
    }
}
