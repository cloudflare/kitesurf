// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Splits document content into printable vertical bands and records paint scenes for each page.

use std::cell::RefCell;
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

use page_plan::{lay_out_for_width, shape_rows};
pub(crate) use page_plan::{plan_pages, BandPlanner, PageSize, PageSizes, PlannedPage};

/// Pages a print stream shapes or records before dropping text far from the next page.
pub(crate) const EVICT_PAGES: usize = 8;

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
        page: Vec::new(),
        pages: 0,
        max_page: 0,
        presized: false,
    };
    // Auto content keeps all rows shaped and plans at once; others shape one band at a time.
    if doc.layout.inline_keep_extent().is_some() {
        doc.lay_out_freed_blocks();
        let pages = plan_pages(doc, &sizes);
        let total = pages.len() as f64;
        for (index, page) in pages.iter().enumerate() {
            writer.record(doc, page, (index + 1) as f64, total);
        }
    } else {
        doc.lay_out_freed_blocks();
        let mut planner = BandPlanner::new(doc, sizes);
        let total_height = planner.total_height();
        while let Some(page) = planner.next_page(doc) {
            let end = page.main.rows.1;
            let done = if planner.has_next() {
                end
            } else {
                total_height
            };
            writer.record(doc, &page, done, total_height);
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
    /// One page's framed scene, so the envelope reserves its exact length before appending it.
    page: Vec<u8>,
    pages: usize,
    max_page: usize,
    presized: bool,
}

impl PageWriter<'_> {
    /// `done` and `total` are document rows, or pages.
    fn record(&mut self, doc: &mut WaveDoc, page: &PlannedPage, done: f64, total: f64) {
        self.page.clear();
        record_doc_pdf_page(
            doc,
            page,
            self.fonts_ref,
            self.images_ref,
            self.seen_images,
            PdfPageBuffer {
                scene: &mut self.scene,
                out: &mut self.page,
                cache: Some(&mut self.style_cache),
            },
        );
        // Drop this page's resource buffers before the next page shapes and the envelope grows.
        self.scene.reset_page();
        let len = self.page.len();
        self.pages += 1;
        self.max_page = self.max_page.max(len);
        self.grow(self.out.len() + 4 + len, done, total);
        self.out.reserve_exact(4 + len);
        self.out.extend_from_slice(&(len as u32).to_le_bytes());
        self.out.extend_from_slice(&self.page);
    }

    /// `bytes` is the envelope length after the page just recorded.
    fn grow(&mut self, bytes: usize, done: f64, total: f64) {
        if self.pages < 2 || total <= 0.0 || done >= total {
            return;
        }
        let needed = bytes.saturating_add(self.max_page);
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
        let estimate = (bytes as f64 * (total / done)) as usize;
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
    doc.layout.evict_far_text_for_print();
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
    let page_height = page.height();
    let stripe_h = page_height.ceil().max(1.0) as u32;
    let repeats = page.repeats_groups();
    let y_top = page.main.rows.0;
    // A page band moves the viewport scroll and the keep extent. Restore both before returning,
    // or the last band's scroll leaks into hit testing and geometry after the PDF stream ends.
    let entry_keep = doc.layout.inline_keep_extent();
    let entry_scroll = root_scroll(doc);
    doc.layout
        .set_inline_keep_extent(Some((page.main.rows.0 as f32, page.main.rows.1 as f32)));
    if lay_out_for_width(doc, page.width) {
        if let Some(cache) = buffer.cache.as_deref_mut() {
            *cache = wave_paint::stacking::PlanStyleCache::default();
        }
    }
    // Shape at the entry scroll, so the viewport band does not reach rows of other pages.
    shape_rows(doc, page.main.rows.0, page.main.rows.1);
    if repeats {
        for part in page.headers.iter().chain(&page.footers) {
            shape_rows(doc, part.rows.0, part.rows.1);
        }
    }
    doc.layout.set_page_scroll(0.0, y_top as f32);
    let PdfPageBuffer {
        scene,
        out,
        mut cache,
    } = buffer;
    scene.reset_page();
    scene.set_render_region(y_top as u32, stripe_h);
    // The replay paints the page's white background unless the caller omits it.
    if repeats {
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
            height: page_height as f32,
        };
        doc.paint_page(scene, clip, cache);
    }
    scene.set_viewport(page.width, stripe_h, 0, y_top as u32);
    seen_images.extend(scene.image_hashes());
    crate::paint::render::cache_recorded_resources(scene, fonts_ref, images_ref);
    scene.write_framed(out);
    doc.layout.set_inline_keep_extent(entry_keep);
    doc.layout.set_page_scroll(entry_scroll.x, entry_scroll.y);
}

/// Release text shaped only for recorded pages. A layout pass here would build a second
/// fragment tree while the output envelope is still live, and compacting the print tree's lines
/// would copy them all while that envelope is live too, so let dead bytes pile up until the next
/// eviction pass compacts.
pub(crate) fn evict_recorded_page_layouts(doc: &mut WaveDoc) {
    if doc.layout.inline_keep_extent().is_some() {
        return;
    }
    doc.layout.release_far_text_for_print();
}

fn walk_fragments(view: LayoutView<'_>, visit: &mut impl FnMut(Piece, PhysicalRect)) {
    let Some(root) = view.root_piece() else {
        return;
    };
    let Some(Rounded(root_border)) = view.border_box(root) else {
        return;
    };
    let mut stack = smallvec::SmallVec::<[(Piece, PhysicalRect); 16]>::from_slice(&[(
        root,
        PhysicalRect {
            x: root_border.x,
            y: root_border.y,
            width: root_border.width,
            height: root_border.height,
        },
    )]);
    let mut children = smallvec::SmallVec::<[Piece; 16]>::new();
    while let Some((piece, rect)) = stack.pop() {
        visit(piece, rect);
        children.clear();
        children.extend(view.children(piece));
        for &child in children.iter().rev() {
            if let Some(Rounded(child_border)) = view.border_box(child) {
                stack.push((
                    child,
                    PhysicalRect {
                        x: rect.x + child_border.x,
                        y: rect.y + child_border.y,
                        width: child_border.width,
                        height: child_border.height,
                    },
                ));
            }
        }
    }
}

/// Boxes whose fragment subtree holds a clipping box, plus the unbounded children of each parent.
#[derive(Default)]
pub(crate) struct BandClips {
    boxes: FxHashSet<BoxId>,
    specials: FxHashMap<u32, Vec<u32>>,
    line_cache: RefCell<FxHashMap<u32, CachedLines>>,
}

#[derive(Default)]
struct LineFacts {
    lines: Vec<(f32, f32)>,
    sorted_tops: Vec<f32>,
    max_height: f32,
}

struct CachedLines {
    box_id: Option<BoxId>,
    node: Option<NodeId>,
    rect: Option<PhysicalRect>,
    line_epoch: u32,
    facts: LineFacts,
}

fn build_line_facts(view: LayoutView<'_>, piece: Piece) -> LineFacts {
    let mut facts = LineFacts::default();
    for line in view.lines(piece) {
        let line_rect = line.rect();
        let top = line_rect.y;
        if !top.is_finite() {
            continue;
        }
        let height = line_rect.height;
        if height.is_finite() && height > 0.0 {
            facts.max_height = facts.max_height.max(height);
        }
        facts.lines.push((top, height));
    }
    stable_by(&mut facts.lines, &mut |a: &(f32, f32), b: &(f32, f32)| {
        a.0.total_cmp(&b.0)
    });
    facts.sorted_tops = facts.lines.iter().map(|&(top, _)| top).collect();
    facts
}

impl BandClips {
    fn contains(&self, view: LayoutView<'_>, piece: Piece) -> bool {
        view.box_id(piece)
            .is_some_and(|box_id| self.boxes.contains(&box_id))
    }

    /// Reuse one piece's line geometry across every band query, rebuilding it when the piece
    /// changes, its lines are reshaped, or while its text is evicted.
    fn with_line_facts<R>(
        &self,
        view: LayoutView<'_>,
        piece: Piece,
        visit: impl FnOnce(Option<&LineFacts>) -> R,
    ) -> R {
        if !view.has_lines(piece) {
            return visit(None);
        }
        let box_id = view.box_id(piece);
        let node = view.node(piece);
        let rect = view.border_box(piece).map(|Rounded(rect)| rect);
        let line_epoch = view.line_epoch();
        {
            let cache = self.line_cache.borrow();
            if let Some(cached) = cache.get(&piece.index()) {
                if cached.box_id == box_id
                    && cached.node == node
                    && cached.rect == rect
                    && cached.line_epoch == line_epoch
                {
                    return visit(Some(&cached.facts));
                }
            }
        }
        let facts = build_line_facts(view, piece);
        let mut cache = self.line_cache.borrow_mut();
        cache.insert(
            piece.index(),
            CachedLines {
                box_id,
                node,
                rect,
                line_epoch,
                facts,
            },
        );
        let cached = cache.get(&piece.index());
        visit(cached.map(|cached| &cached.facts))
    }

    pub(crate) fn collect(doc: &WaveDoc) -> Self {
        let view = doc.layout.view();
        let mut clips = Self::default();
        let mut clipped = false;
        walk_fragments(view, &mut |piece, _| {
            if !view.clips_overflow(piece) {
                return;
            }
            clipped = true;
            if clips.contains(view, piece) {
                return;
            }
            // A leaf clipping box with no lines bounds only itself, so the band walk can prune it.
            let has_subtree = view.children(piece).next().is_some()
                || view.has_lines(piece)
                || view.is_evicted_inline(piece);
            if !has_subtree {
                return;
            }
            let mut child = piece;
            while let Some(box_id) = view.box_id(child) {
                if !clips.boxes.insert(box_id) {
                    break;
                }
                let Some(parent) = view.parent(child) else {
                    break;
                };
                child = parent;
            }
        });
        if !clipped || clips.boxes.is_empty() {
            return Self::default();
        }
        walk_fragments(view, &mut |piece, _| {
            if !clips.contains(view, piece) {
                return;
            }
            for child in view.children(piece) {
                if clips.contains(view, child) {
                    clips
                        .specials
                        .entry(piece.index())
                        .or_default()
                        .push(child.index());
                }
            }
        });
        for list in clips.specials.values_mut() {
            list.sort_unstable();
        }
        clips
    }

    fn is_unbounded(&self, view: LayoutView<'_>, piece: Piece) -> bool {
        view.box_id(piece)
            .map_or(true, |box_id| self.boxes.contains(&box_id))
    }

    fn specials_for(&self, piece: Piece) -> Option<&[u32]> {
        if self.specials.is_empty() {
            return None;
        }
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
                && self.contains(view, child)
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
    visit: &mut impl FnMut(Piece, PhysicalRect),
) {
    let Some(root) = view.root_piece() else {
        return;
    };
    let Some(Rounded(root_border)) = view.border_box(root) else {
        return;
    };
    let mut stack = smallvec::SmallVec::<[(Piece, f32, f32, PhysicalRect); 16]>::from_slice(&[(
        root,
        root_border.x,
        root_border.y,
        root_border,
    )]);
    let mut children = smallvec::SmallVec::<[Piece; 16]>::new();
    while let Some((piece, abs_x, abs_y, border)) = stack.pop() {
        let unbounded = clips.is_unbounded(view, piece);
        if !unbounded && !band_hits(view, piece, abs_y, border, band) {
            continue;
        }
        visit(
            piece,
            PhysicalRect {
                x: abs_x,
                y: abs_y,
                width: border.width,
                height: border.height,
            },
        );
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
                        if specials.is_some_and(|list| list.binary_search(&child.index()).is_ok()) {
                            return;
                        }
                        if let Some(Rounded(child_border)) = view.border_box(child) {
                            stack.push((
                                child,
                                abs_x + child_border.x,
                                abs_y + child_border.y,
                                child_border,
                            ));
                        }
                    });
                    push_special_children(view, specials, abs_x, abs_y, &mut stack);
                    used_index = true;
                }
            }
        }
        if used_index {
            continue;
        }
        children.clear();
        children.extend(view.children(piece));
        for &child in children.iter().rev() {
            if let Some(Rounded(child_border)) = view.border_box(child) {
                stack.push((
                    child,
                    abs_x + child_border.x,
                    abs_y + child_border.y,
                    child_border,
                ));
            }
        }
    }
}

/// Pushes the specials of a piece, in reverse order, below it.
fn push_special_children(
    view: LayoutView<'_>,
    specials: Option<&[u32]>,
    abs_x: f32,
    abs_y: f32,
    stack: &mut smallvec::SmallVec<[(Piece, f32, f32, PhysicalRect); 16]>,
) {
    let Some(list) = specials else {
        return;
    };
    for &child_index in list.iter().rev() {
        let Some(child_id) = FragmentId::from_index(child_index) else {
            continue;
        };
        let child = view.piece(child_id);
        let Some(Rounded(child_border)) = view.border_box(child) else {
            continue;
        };
        stack.push((
            child,
            abs_x + child_border.x,
            abs_y + child_border.y,
            child_border,
        ));
    }
}

fn push_piece_breaks(
    view: LayoutView<'_>,
    piece: Piece,
    rect: PhysicalRect,
    band: (f32, f32),
    clips: &BandClips,
    ranges: &mut Vec<(f32, f32)>,
    guards: &mut Vec<(f32, f32)>,
) {
    let abs_y = rect.y;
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
    let height = rect.height;
    if monolithic && height > 0.5 && abs_y < band.1 && abs_y + height > band.0 {
        ranges.push((abs_y, abs_y + height));
    }
    let orphans = style.map_or(0, |style| usize::from(style.orphans().max(1)));
    clips.with_line_facts(view, piece, |facts| {
        let Some(facts) = facts else {
            return;
        };
        let band_top = band.0 - abs_y;
        let band_bottom = band.1 - abs_y;
        let lo = facts
            .lines
            .partition_point(|&(top, _)| top < band_top - facts.max_height);
        let hi = facts.lines.partition_point(|&(top, _)| top < band_bottom);
        for &(top, height) in &facts.lines[lo..hi] {
            let l_top = abs_y + top;
            let l_bot = l_top + height;
            let valid = l_top.is_finite() && l_bot.is_finite() && l_bot > l_top;
            if valid && l_top < band.1 && l_bot > band.0 {
                ranges.push((l_top, l_bot));
            }
        }
        if orphans >= 2 && facts.sorted_tops.len() >= orphans {
            let guard_end = abs_y + facts.sorted_tops[orphans - 1];
            if guard_end > abs_y + 0.5 && abs_y < band.1 && guard_end > band.0 {
                guards.push((abs_y, guard_end));
            }
        }
    });
}

/// Break ranges and orphan guards of one page band, from a band-pruned walk.
pub(crate) fn collect_band_breaks_at(
    doc: &WaveDoc,
    band: (f32, f32),
    clips: &BandClips,
) -> (Vec<(f32, f32)>, Vec<(f32, f32)>) {
    let tight = band.1 - band.0 <= 16.0;
    let mut ranges = Vec::with_capacity(if tight { 8 } else { 1024 });
    let mut guards = Vec::new();
    let view = doc.layout.view();
    walk_band(view, band, clips, &mut |piece, rect| {
        push_piece_breaks(view, piece, rect, band, clips, &mut ranges, &mut guards);
    });
    (ranges, guards)
}

/// Y-sorted break ranges and guards collected once for several band queries.
#[derive(Default)]
pub(crate) struct BreakIndex {
    ranges: Vec<(f32, f32)>,
    range_max: Vec<f32>,
    guards: Vec<(f32, f32)>,
    guard_max: Vec<f32>,
    sorted: bool,
}

fn prefix_max_bottom(items: &[(f32, f32)], maxes: &mut Vec<f32>) {
    maxes.clear();
    maxes.reserve(items.len());
    let mut max_bottom = f32::NEG_INFINITY;
    for &(_, bottom) in items {
        max_bottom = max_bottom.max(bottom);
        maxes.push(max_bottom);
    }
}

impl BreakIndex {
    /// Drop the collected candidates, keeping their capacity.
    pub(crate) fn clear(&mut self) {
        self.ranges.clear();
        self.range_max.clear();
        self.guards.clear();
        self.guard_max.clear();
        self.sorted = true;
    }

    /// Add the candidates of one band from a band-pruned walk.
    pub(crate) fn collect(&mut self, view: LayoutView<'_>, band: (f32, f32), clips: &BandClips) {
        walk_band(view, band, clips, &mut |piece, rect| {
            push_piece_breaks(
                view,
                piece,
                rect,
                band,
                clips,
                &mut self.ranges,
                &mut self.guards,
            );
        });
        self.sorted = false;
    }

    fn finish(&mut self) {
        if self.sorted {
            return;
        }
        let sort = |items: &mut Vec<(f32, f32)>| {
            stable_by(items, &mut |a: &(f32, f32), b: &(f32, f32)| {
                a.0.partial_cmp(&b.0).unwrap_or(core::cmp::Ordering::Equal)
            });
        };
        sort(&mut self.ranges);
        sort(&mut self.guards);
        prefix_max_bottom(&self.ranges, &mut self.range_max);
        prefix_max_bottom(&self.guards, &mut self.guard_max);
        self.sorted = true;
    }

    /// Fill `out` with the ranges or guards that meet `band`, in ascending order.
    pub(crate) fn query(
        &mut self,
        band: (f32, f32),
        guards: bool,
        out: &mut smallvec::SmallVec<[(f32, f32); 8]>,
    ) {
        self.finish();
        out.clear();
        let (items, maxes) = if guards {
            (&self.guards, &self.guard_max)
        } else {
            (&self.ranges, &self.range_max)
        };
        let end = items.partition_point(|&(top, _)| top < band.1);
        let mut index = end;
        while index > 0 {
            index -= 1;
            if maxes.get(index).is_none_or(|&max| max <= band.0) {
                break;
            }
            let (top, bottom) = items[index];
            if bottom > band.0 && top < band.1 {
                out.push((top, bottom));
            }
        }
        out.reverse();
    }
}

/// Counts only finite fragment bottoms, so the height is finite and never NaN.
fn document_height(doc: &WaveDoc) -> f64 {
    let view = doc.layout.view();
    let mut max_bottom = doc.dom.viewport().height;
    walk_fragments(view, &mut |piece, rect| {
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

/// The forced break or document end that settles a band end, if any.
pub(super) fn settled_band_end(
    y_cur: f64,
    y_ideal: f64,
    total_height: f64,
    forced_breaks: &[f32],
) -> Option<f64> {
    let first_forced = forced_breaks.partition_point(|&f| f as f64 <= y_cur + 1.0);
    if let Some(&f) = forced_breaks.get(first_forced) {
        if (f as f64) < y_ideal - 0.5 {
            return Some(f as f64);
        }
    }
    (y_ideal >= total_height).then_some(total_height)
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
    if let Some(settled) = settled_band_end(y_cur, y_ideal, total_height, forced_breaks) {
        return settled;
    }
    let floor = (y_cur + 1.0) as f32;
    let y1 = safe_break_above(author_unbreakable, y_ideal as f32, floor);
    let y2 = safe_break_above(heuristic_unbreakable, y1, floor);
    let y3 = if y2 < y1 {
        safe_break_above(author_unbreakable, y2, floor)
    } else {
        y2
    };
    let y4 = orphan_break_above(orphan_guards, y3, floor);
    let cut = y4 as f64;
    if cut > y_cur {
        cut
    } else {
        y_ideal
    }
}

fn collect_break_intents(doc: &WaveDoc) -> (Vec<f32>, Vec<(f32, f32)>) {
    use style::values::specified::box_::{BreakBetween, BreakWithin};
    let mut forced: Vec<f32> = Vec::new();
    let mut avoid: Vec<(f32, f32)> = Vec::new();
    let view = doc.layout.view();
    for (node, _) in doc.dom.iter_nodes() {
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

/// Merges overlapping ranges. Height is not capped: a tall unbreakable range moves
/// the break to its start, or the page keeps its full height when it starts first.
fn merge_break_intervals(mut ranges: Vec<(f32, f32)>) -> Vec<(f32, f32)> {
    const EPSILON: f32 = 0.25;
    ranges.retain(|&(t, b)| b > t);
    stable_by(&mut ranges, &mut |a: &(f32, f32), b: &(f32, f32)| {
        a.0.partial_cmp(&b.0).unwrap_or(core::cmp::Ordering::Equal)
    });
    let mut merged = 0;
    for read in 0..ranges.len() {
        let (t, b) = ranges[read];
        if merged > 0 && t < ranges[merged - 1].1 - EPSILON {
            if b > ranges[merged - 1].1 {
                ranges[merged - 1].1 = b;
            }
            continue;
        }
        ranges[merged] = (t, b);
        merged += 1;
    }
    ranges.truncate(merged);
    ranges
}

pub(super) fn safe_break_above(unbreakable: &[(f32, f32)], ideal: f32, lower_bound: f32) -> f32 {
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
    use smallvec::SmallVec;

    use crate::DomHandle;

    use super::{merge_break_intervals, plan_pages, select_band_end, BreakIndex, PageSize, PageSizes};

    const PAGE: f64 = 1000.0;
    const TOTAL: f64 = 5000.0;
    const PAGE_SIZE: PageSize = PageSize {
        width: 816,
        height: 1000,
    };

    fn printed_pages(html: &str) -> Vec<super::PlannedPage> {
        let sizes = PageSizes {
            first: PAGE_SIZE,
            later: None,
        };
        let html = format!("<style>body{{margin:0}}</style>{html}");
        let dom = DomHandle::new(&html, "https://test.example/");
        dom.set_viewport(PAGE_SIZE.width, PAGE_SIZE.height);
        dom.set_media_type("print");
        dom.doc
            .borrow_mut()
            .layout
            .set_inline_eviction_enabled(false);
        dom.resolve_layout();
        let plan = plan_pages(&mut dom.doc.borrow_mut(), &sizes);
        plan
    }

    #[test]
    fn every_forced_break_starts_a_page() {
        let sections = format!(
            "<div style='height:10px'></div>{}",
            "<div style='height:10px;break-before:page'></div>".repeat(250)
        );
        assert_eq!(printed_pages(&sections).len(), 251);
    }

    #[test]
    fn an_unbreakable_block_taller_than_a_page_is_cut_at_page_height() {
        let pages = printed_pages("<div style='height:5000px;break-inside:avoid'></div>");
        assert_eq!(pages.len(), 5);
        for (index, page) in pages.iter().enumerate() {
            let start = index as f64 * 1000.0;
            assert_eq!(page.main.rows, (start, start + 1000.0));
        }
    }

    #[test]
    fn merge_break_intervals_joins_overlapping_ranges() {
        let merged = merge_break_intervals(vec![(0.0, 10.0), (9.5, 20.0), (30.0, 40.0)]);
        assert_eq!(merged, vec![(0.0, 20.0), (30.0, 40.0)]);
    }

    #[test]
    fn merge_break_intervals_keeps_ranges_taller_than_a_page() {
        let merged = merge_break_intervals(vec![(300.0, 1900.0)]);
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

    #[test]
    fn break_index_query_returns_meeting_ranges_in_top_order() {
        let mut index = BreakIndex {
            ranges: vec![
                (30.0, 40.0),
                (0.0, 10.0),
                (9.5, 20.0),
                (5.0, 6.0),
                (5.0, 7.0),
                (50.0, 60.0),
            ],
            ..BreakIndex::default()
        };
        let mut out = SmallVec::new();
        index.query((15.0, 32.0), false, &mut out);
        assert_eq!(out.as_slice(), [(9.5, 20.0), (30.0, 40.0)]);
        index.query((4.0, 11.0), false, &mut out);
        assert_eq!(
            out.as_slice(),
            [(0.0, 10.0), (5.0, 6.0), (5.0, 7.0), (9.5, 20.0)]
        );
        index.query((20.0, 30.0), false, &mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn break_index_query_separates_guards() {
        let mut index = BreakIndex {
            guards: vec![(10.0, 12.0), (0.0, 5.0)],
            ranges: vec![(1.0, 9.0)],
            ..BreakIndex::default()
        };
        let mut out = SmallVec::new();
        index.query((4.0, 11.0), true, &mut out);
        assert_eq!(out.as_slice(), [(0.0, 5.0), (10.0, 12.0)]);
        index.query((4.0, 11.0), false, &mut out);
        assert_eq!(out.as_slice(), [(1.0, 9.0)]);
        index.clear();
        index.query((0.0, 20.0), true, &mut out);
        assert!(out.is_empty());
    }
}
