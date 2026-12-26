// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Decides which rows each printed page shows, and which table headers and footers repeat on it.

use smallvec::SmallVec;
use wave_dom::Damage;
use wave_layout::box_tree::BoxKind;
use wave_layout::geometry::PhysicalRect;
use wave_layout::style_extract::{BorderCollapse, BreakValue};

use super::page_cut::{collect_landmarks, same_place, shared_cut, Landmark};
use super::{
    collect_band_breaks_at, collect_break_intents, document_height, evict_outside_page,
    max_printed_height, merge_break_intervals, safe_break_above, select_band_end, settled_band_end,
    walk_band, walk_fragments, BandClips, BreakIndex, EVICT_PAGES, MAX_PAGES,
};
use crate::wave_doc::WaveDoc;

/// A taller header or footer group shows only once.
const MAX_GROUP_SHARE: f64 = 0.25;
/// Nested tables stop to repeat their groups here, so that every page has room for new rows.
const MAX_REPEATED_SHARE: f64 = 0.75;
const MAX_REPEATED_GROUPS: usize = 64;
const EPSILON: f64 = 0.01;

/// Content box of a page in CSS pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PageSize {
    pub width: u32,
    pub height: u32,
}

/// Content boxes of all pages. After the first page, the two `later` ones take turns.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PageSizes {
    pub first: PageSize,
    pub later: Option<[PageSize; 2]>,
}

impl PageSizes {
    fn of_page(&self, index: usize) -> PageSize {
        match self.later {
            Some(later) if index > 0 => later[(index - 1) % 2],
            _ => self.first,
        }
    }

    pub(crate) fn tallest(&self) -> u32 {
        let later = self.later.into_iter().flatten();
        later.fold(self.first.height, |tallest, size| tallest.max(size.height))
    }

    fn widths(&self) -> Vec<u32> {
        let mut widths = vec![self.first.width];
        for size in self.later.into_iter().flatten() {
            if !widths.contains(&size.width) {
                widths.push(size.width);
            }
        }
        widths
    }
}

/// Document rows and columns that a page shows, and the row of the page where they start.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PagePart {
    pub rows: (f64, f64),
    pub columns: (f32, f32),
    pub place: f64,
}

impl PagePart {
    fn bottom(&self) -> f64 {
        self.place + (self.rows.1 - self.rows.0)
    }
}

#[derive(Clone, Debug)]
pub(crate) struct PlannedPage {
    pub width: u32,
    pub main: PagePart,
    pub headers: Vec<PagePart>,
    pub footers: Vec<PagePart>,
}

impl PlannedPage {
    pub(crate) fn repeats_groups(&self) -> bool {
        !self.headers.is_empty() || !self.footers.is_empty()
    }

    pub(crate) fn parts(&self) -> impl Iterator<Item = &PagePart> {
        let main = std::iter::once(&self.main);
        self.headers.iter().chain(main).chain(&self.footers)
    }

    pub(crate) fn height(&self) -> f64 {
        self.parts().map(PagePart::bottom).fold(0.0, f64::max)
    }
}

/// Rows of a header or footer group, with the spacing below it and the outer half of a collapsed
/// border.
#[derive(Clone, Copy, Debug)]
struct GroupRows {
    top: f32,
    bottom: f32,
    group_height: f32,
}

/// A table with a group that repeats.
#[derive(Clone, Copy, Debug)]
struct TableGroups {
    top: f32,
    bottom: f32,
    columns: (f32, f32),
    header: Option<GroupRows>,
    footer: Option<GroupRows>,
}

impl TableGroups {
    fn rows_top(&self) -> f32 {
        self.header.map_or(self.top, |header| header.bottom)
    }

    fn header_guard(&self) -> Option<(f32, f32)> {
        self.header.map(|header| (self.top, header.bottom))
    }

    fn header_on_page_from(&self, y: f64) -> Option<GroupRows> {
        self.header.filter(|header| {
            y > f64::from(header.bottom) + EPSILON && y < f64::from(self.bottom) - EPSILON
        })
    }

    fn footer_on_page_to(&self, y: f64) -> Option<GroupRows> {
        self.footer.filter(|footer| {
            y > f64::from(self.rows_top()) + EPSILON && y < f64::from(footer.bottom) - EPSILON
        })
    }
}

/// The document laid out at the content width of some pages, and where those can end.
#[derive(Default)]
struct PageLayout {
    width: u32,
    total_height: f64,
    forced: Vec<f32>,
    avoided: Vec<(f32, f32)>,
    unbreakable: Vec<(f32, f32)>,
    guards: Vec<(f32, f32)>,
    tables: Vec<TableGroups>,
    /// Border boxes of text and of boxes without children, if a table repeats its groups.
    contents: Vec<PhysicalRect>,
    landmarks: Vec<Landmark>,
}

impl PageLayout {
    fn collect(doc: &WaveDoc, width: u32, sizes: &PageSizes, has_other_widths: bool) -> Self {
        let facts = Self::facts(doc, width, sizes);
        let limit = max_printed_height(sizes.tallest()) as f32;
        let clips = BandClips::collect(doc);
        let (node_ranges, mut guards) =
            collect_band_breaks_at(doc, (f32::NEG_INFINITY, limit), &clips);
        // A page does not end with a header that has no row under it.
        guards.extend(facts.tables.iter().filter_map(TableGroups::header_guard));
        let contents = if facts.tables.is_empty() {
            Vec::new()
        } else {
            collect_contents(doc, None, &clips)
        };
        Self {
            unbreakable: merge_break_intervals(node_ranges),
            guards: merge_break_intervals(guards),
            contents,
            landmarks: if has_other_widths {
                collect_landmarks(doc)
            } else {
                Vec::new()
            },
            ..facts
        }
    }

    /// The layout facts that do not depend on shaped lines.
    fn facts(doc: &WaveDoc, width: u32, sizes: &PageSizes) -> Self {
        let (forced, avoided) = collect_break_intents(doc);
        Self {
            width,
            total_height: document_height(doc).max(f64::from(sizes.first.height)),
            forced,
            avoided: merge_break_intervals(avoided),
            tables: collect_tables(doc),
            ..Self::default()
        }
    }

    fn band_end(&self, y: f64, room: f64, ranges: &[(f32, f32)], guards: &[(f32, f32)]) -> f64 {
        select_band_end(
            y,
            self.total_height,
            room,
            &self.forced,
            &self.avoided,
            ranges,
            guards,
        )
    }

    /// Show the backgrounds beside a repeated group too, unless other content stands there.
    fn widen(&self, part: &mut PagePart, contents: &[PhysicalRect]) {
        if part.columns == (0.0, self.width as f32) {
            return;
        }
        let has_neighbours = contents.iter().any(|rect| {
            f64::from(rect.y) < part.rows.1 - EPSILON
                && f64::from(rect.y + rect.height) > part.rows.0 + EPSILON
                && (rect.x < part.columns.0 - 0.5 || rect.x + rect.width > part.columns.1 + 0.5)
        });
        if !has_neighbours {
            part.columns = (0.0, self.width as f32);
        }
    }

    fn headers_from(&self, y: f64, page_height: f64) -> (Vec<PagePart>, f64) {
        let groups = self.tables.iter().filter_map(|table| {
            let header = table.header_on_page_from(y)?;
            Some((header, table.columns))
        });
        stack_groups(groups, page_height, 0.0)
    }

    /// End of a page that starts at `y` below headers of `header_height`, and the footers after it.
    /// Room for a footer moves the end up, which can cut other tables.
    fn end_and_footers(
        &self,
        y: f64,
        page_height: f64,
        header_height: f64,
        band_end: &mut dyn FnMut(f64, f64) -> f64,
    ) -> (f64, Vec<PagePart>) {
        const MAX_TRIES: usize = 4;
        let room = page_height - header_height;
        let mut footer_height = 0.0;
        let mut end = band_end(y, room);
        for _ in 0..MAX_TRIES {
            // Inner tables come later in the list, and their footers are nearer to the rows.
            let groups = self.tables.iter().rev().filter_map(|table| {
                let footer = table.footer_on_page_to(end)?;
                Some((footer, table.columns))
            });
            let (footers, height) = stack_groups(groups, page_height, header_height);
            if height <= footer_height + EPSILON {
                return (end, footers);
            }
            footer_height = height;
            end = band_end(y, room - footer_height);
        }
        (end, Vec::new())
    }
}

/// Plans printed pages at one layout width while shaping only the rows each page needs.
pub(crate) struct BandPlanner {
    layout: PageLayout,
    sizes: PageSizes,
    y: f64,
    planned: usize,
    clips: BandClips,
    breaks: BreakIndex,
}

impl BandPlanner {
    pub(crate) fn new(doc: &WaveDoc, sizes: PageSizes) -> Self {
        Self {
            layout: PageLayout::facts(doc, sizes.first.width, &sizes),
            sizes,
            y: 0.0,
            planned: 0,
            clips: BandClips::collect(doc),
            breaks: BreakIndex::default(),
        }
    }

    /// Drops shaped rows far from the next page every few pages. Print eviction changes
    /// neither clip boxes nor fragment parents, so the band bounds stay right.
    pub(crate) fn evict_if_due(&mut self, doc: &mut WaveDoc, next_rows: Option<(f64, f64)>) {
        if self.planned % EVICT_PAGES != 0 {
            return;
        }
        evict_outside_page(doc, next_rows);
    }

    /// Document rows the planned pages cover, for estimating the output envelope.
    pub(crate) fn total_height(&self) -> f64 {
        self.layout.total_height
    }

    /// Whether another page follows the one just planned.
    pub(crate) fn has_next(&self) -> bool {
        (self.planned as u32) < MAX_PAGES && self.y < self.layout.total_height
    }

    /// Plans the next page, shaping only the lines its break candidates meet. Returns none at
    /// the end; recording shapes the page's rows once.
    pub(crate) fn next_page(&mut self, doc: &mut WaveDoc) -> Option<PlannedPage> {
        if !self.has_next() {
            return None;
        }
        let size = self.sizes.of_page(self.planned);
        let page_height = f64::from(size.height);
        let band = (self.y, (self.y + page_height).min(self.layout.total_height));
        let table_guards: SmallVec<[(f32, f32); 4]> = self
            .layout
            .tables
            .iter()
            .filter_map(TableGroups::header_guard)
            .filter(|&(top, bottom)| top < band.1 as f32 && bottom > band.0 as f32)
            .collect();
        let (headers, header_height) = self.layout.headers_from(self.y, page_height);
        let covered = (band.0 as f32 - SPAN_BAND, band.1 as f32 + SPAN_BAND);
        self.breaks.clear();
        shape_rows(doc, covered.0 as f64, covered.1 as f64);
        let view = doc.layout.view();
        self.breaks.collect(view, covered, &self.clips);
        let layout = &self.layout;
        let mut query = BreakQuery {
            clips: &self.clips,
            breaks: &mut self.breaks,
            covered,
            table_guards: &table_guards,
        };
        let mut band_end = |y: f64, room: f64| band_end_near(doc, layout, &mut query, y, room);
        let (end, footers) =
            layout.end_and_footers(self.y, page_height, header_height, &mut band_end);
        let mut page = assemble_page(size, self.y, end, header_height, headers, footers);
        if page.repeats_groups() {
            for part in page.headers.iter_mut().chain(&mut page.footers) {
                shape_rows(doc, part.rows.0, part.rows.1);
                let contents = collect_contents(doc, Some(part.rows), &self.clips);
                self.layout.widen(part, &contents);
            }
        }
        self.planned += 1;
        self.y = end;
        Some(page)
    }
}

/// Shapes the inline text whose rows meet `band` in place.
pub(super) fn shape_rows(doc: &mut WaveDoc, top: f64, bottom: f64) {
    doc.layout
        .set_inline_keep_extent(Some((top as f32, bottom as f32)));
    let WaveDoc {
        dom, layout, text, ..
    } = doc;
    layout.ensure_visible_inline_shaped(dom, text);
}

/// Half-width of the row band shaped around a candidate page break.
const SPAN_BAND: f32 = 0.5;
/// Same overlap epsilon as `merge_break_intervals`.
const MERGE_EPS: f32 = 0.25;

/// One page's collected break candidates and the clips and table guards they pair with.
struct BreakQuery<'a> {
    clips: &'a BandClips,
    breaks: &'a mut BreakIndex,
    covered: (f32, f32),
    table_guards: &'a [(f32, f32)],
}

/// Returns the unbreakable ranges or orphan guards near row `p`, shaping only outside coverage.
fn spans_around(
    doc: &mut WaveDoc,
    p: f32,
    guards: bool,
    query: &mut BreakQuery<'_>,
    out: &mut SmallVec<[(f32, f32); 8]>,
) {
    let band = (p - SPAN_BAND, p + SPAN_BAND);
    if band.0 >= query.covered.0 && band.1 <= query.covered.1 {
        query.breaks.query(band, guards, out);
    } else {
        out.clear();
        shape_rows(doc, band.0 as f64, band.1 as f64);
        let (ranges, found_guards) = collect_band_breaks_at(doc, band, query.clips);
        if guards {
            out.extend_from_slice(&found_guards);
        } else {
            out.extend_from_slice(&ranges);
        }
    }
    if guards {
        out.extend_from_slice(query.table_guards);
    }
}

/// The merged unbreakable or orphan-guard span that holds row `y`, expanding only at its ends.
fn merged_span_containing(
    doc: &mut WaveDoc,
    y: f32,
    guards: bool,
    query: &mut BreakQuery<'_>,
    spans: &mut SmallVec<[(f32, f32); 8]>,
) -> Option<(f32, f32)> {
    spans_around(doc, y, guards, query, spans);
    let holds = |t: f32, b: f32| {
        if guards {
            t < y && y <= b
        } else {
            t < y && y < b
        }
    };
    let (mut lo, mut hi) = (f32::INFINITY, f32::NEG_INFINITY);
    for &(t, b) in spans.iter() {
        if holds(t, b) {
            lo = lo.min(t);
            hi = hi.max(b);
        }
    }
    if !lo.is_finite() || !hi.is_finite() {
        return None;
    }
    loop {
        let before = (lo, hi);
        for p in [lo, hi] {
            spans_around(doc, p, guards, query, spans);
            for &(t, b) in spans.iter() {
                if !holds(t, b) && !(t < hi - MERGE_EPS && b > lo + MERGE_EPS) {
                    continue;
                }
                lo = lo.min(t);
                hi = hi.max(b);
            }
        }
        if (lo, hi) == before {
            break;
        }
    }
    Some((lo, hi))
}

/// Joins a page's parts and puts its footers below its main rows.
fn assemble_page(
    size: PageSize,
    y: f64,
    end: f64,
    header_height: f64,
    headers: Vec<PagePart>,
    mut footers: Vec<PagePart>,
) -> PlannedPage {
    let main = PagePart {
        rows: (y, end),
        columns: (0.0, size.width as f32),
        place: header_height,
    };
    for footer in &mut footers {
        footer.place += main.bottom();
    }
    PlannedPage {
        width: size.width,
        main,
        headers,
        footers,
    }
}

/// `select_band_end` for a band planner, shaping lines only near the rows it asks about.
fn band_end_near(
    doc: &mut WaveDoc,
    layout: &PageLayout,
    query: &mut BreakQuery<'_>,
    y_cur: f64,
    room: f64,
) -> f64 {
    let y_ideal = (y_cur + room).min(layout.total_height);
    if let Some(settled) = settled_band_end(y_cur, y_ideal, layout.total_height, &layout.forced) {
        return settled;
    }
    let floor = (y_cur + 1.0) as f32;
    let mut spans: SmallVec<[(f32, f32); 8]> = SmallVec::new();
    let y1 = safe_break_above(&layout.avoided, y_ideal as f32, floor);
    let y2 = near_break(doc, query, y1, floor, false, &mut spans);
    let y3 = if y2 < y1 {
        safe_break_above(&layout.avoided, y2, floor)
    } else {
        y2
    };
    let y4 = near_break(doc, query, y3, floor, true, &mut spans);
    (y4 as f64).max(y_cur + 1.0)
}

fn near_break(
    doc: &mut WaveDoc,
    query: &mut BreakQuery<'_>,
    ideal: f32,
    floor: f32,
    guards: bool,
    spans: &mut SmallVec<[(f32, f32); 8]>,
) -> f32 {
    let Some((t, _)) = merged_span_containing(doc, ideal, guards, query, spans) else {
        return ideal;
    };
    if t > floor && t.is_finite() {
        return t;
    }
    ideal
}

/// Put groups under each other, or side by side if they share no columns. Returns their height.
fn stack_groups(
    groups: impl Iterator<Item = (GroupRows, (f32, f32))>,
    page_height: f64,
    used_height: f64,
) -> (Vec<PagePart>, f64) {
    let mut parts: Vec<PagePart> = Vec::new();
    let mut height = 0.0f64;
    for (group, columns) in groups {
        if parts.len() == MAX_REPEATED_GROUPS {
            break;
        }
        if f64::from(group.group_height) > page_height * MAX_GROUP_SHARE + EPSILON {
            continue;
        }
        let place = parts
            .iter()
            .filter(|part| part.columns.0 < columns.1 && columns.0 < part.columns.1)
            .map(PagePart::bottom)
            .fold(0.0, f64::max);
        let part = PagePart {
            rows: (f64::from(group.top), f64::from(group.bottom)),
            columns,
            place,
        };
        if used_height + part.bottom() > page_height * MAX_REPEATED_SHARE + EPSILON {
            continue;
        }
        height = height.max(part.bottom());
        parts.push(part);
    }
    (parts, height)
}

/// The tables with groups that repeat, outer ones first. The print styles give `thead` and
/// `tfoot` the `break-inside: avoid` that a group needs for it.
fn collect_tables(doc: &WaveDoc) -> Vec<TableGroups> {
    let mut tables = Vec::new();
    let view = doc.layout.view();
    walk_fragments(view, &mut |piece, rect| {
        if view.box_kind(piece) != Some(BoxKind::Table) {
            return;
        }
        let group_rect = |kind: BoxKind| {
            let group = view.children(piece).find(|&child| {
                view.box_kind(child) == Some(kind)
                    && view
                        .box_style(child)
                        .is_some_and(|style| style.break_inside() == BreakValue::Avoid)
            })?;
            let rect = view.absolute_layout_rect(group)?;
            let is_visible = rect.y.is_finite() && rect.height.is_finite() && rect.height > 0.0;
            is_visible.then_some(rect)
        };
        let header = group_rect(BoxKind::TableHeaderGroup);
        let footer = group_rect(BoxKind::TableFooterGroup);
        if header.is_none() && footer.is_none() {
            return;
        }
        if !rect.y.is_finite() {
            return;
        }
        let (Some(style), Some(edges)) = (view.box_style(piece), view.edges(piece)) else {
            return;
        };
        let border = edges.border;
        let (spacing, border_above, border_below) =
            if style.border_collapse() == BorderCollapse::Collapse {
                (0.0, border.top, border.bottom)
            } else {
                (style.border_spacing().1, 0.0, 0.0)
            };
        tables.push(TableGroups {
            top: rect.y,
            bottom: rect.y + rect.height - border.bottom - edges.padding.bottom,
            columns: (rect.x, rect.x + rect.width),
            header: header.map(|group| GroupRows {
                top: group.y - border_above,
                bottom: group.y + group.height + spacing,
                group_height: group.height,
            }),
            footer: footer.map(|group| GroupRows {
                top: group.y,
                bottom: group.y + group.height + spacing + border_below,
                group_height: group.height,
            }),
        });
    });
    tables
}

fn collect_contents(
    doc: &WaveDoc,
    rows: Option<(f64, f64)>,
    clips: &BandClips,
) -> Vec<PhysicalRect> {
    let mut contents = Vec::new();
    let view = doc.layout.view();
    let band = rows.map_or((f32::NEG_INFINITY, f32::INFINITY), |(top, bottom)| {
        (top as f32, bottom as f32)
    });
    walk_band(view, band, clips, &mut |piece, rect| {
        if view.children(piece).next().is_some() && !view.has_lines(piece) {
            return;
        }
        if rect.width <= 0.0 || rect.height <= 0.0 {
            return;
        }
        if rows.is_some_and(|(top, bottom)| {
            f64::from(rect.y) >= bottom || f64::from(rect.y + rect.height) <= top
        }) {
            return;
        }
        contents.push(rect);
    });
    contents
}

/// Lay the document out for pages of another content width. Viewport units and media queries keep
/// following the first page, whose size the viewport has.
pub(crate) fn lay_out_for_width(doc: &mut WaveDoc, width: u32) -> bool {
    let is_viewport_width = doc.dom.viewport().width == width as f32;
    let page_width = (!is_viewport_width).then_some(width as f32);
    if !doc.layout.set_page_width(page_width) {
        return false;
    }
    doc.dom.mark_damage(Damage::LAYOUT);
    let WaveDoc {
        dom, layout, text, ..
    } = doc;
    layout.layout_document_incremental(dom, text);
    true
}

/// Split the document, which is laid out for the first page, into pages.
pub(crate) fn plan_pages(doc: &mut WaveDoc, sizes: &PageSizes) -> Vec<PlannedPage> {
    let widths = sizes.widths();
    let has_other_widths = widths.len() > 1;
    let mut layouts = Vec::with_capacity(widths.len());
    for width in widths {
        if has_other_widths {
            lay_out_for_width(doc, width);
        }
        layouts.push(PageLayout::collect(doc, width, sizes, has_other_widths));
    }
    let layout_of = |size: PageSize| {
        let found = layouts.iter().find(|layout| layout.width == size.width);
        found.unwrap_or(&layouts[0])
    };

    let mut pages: Vec<PlannedPage> = Vec::new();
    let mut y = 0.0f64;
    while (pages.len() as u32) < MAX_PAGES {
        let size = sizes.of_page(pages.len());
        let layout = layout_of(size);
        if y >= layout.total_height {
            break;
        }
        let page_height = f64::from(size.height);
        let (headers, header_height) = layout.headers_from(y, page_height);
        let mut band_end =
            |y: f64, room: f64| layout.band_end(y, room, &layout.unbreakable, &layout.guards);
        let (mut end, footers) =
            layout.end_and_footers(y, page_height, header_height, &mut band_end);
        let next = layout_of(sizes.of_page(pages.len() + 1));
        let is_last = end >= layout.total_height;
        let changes_width = !is_last && next.width != layout.width;
        if changes_width {
            let lowest = y + page_height / 2.0;
            end = shared_cut(&layout.landmarks, &next.landmarks, end, lowest);
        }
        let mut page = assemble_page(size, y, end, header_height, headers, footers);
        for part in page.headers.iter_mut().chain(&mut page.footers) {
            layout.widen(part, &layout.contents);
        }
        pages.push(page);
        if is_last {
            break;
        }
        y = if changes_width {
            same_place(&layout.landmarks, &next.landmarks, end)
                .unwrap_or(next.total_height - (layout.total_height - end))
                .max(0.0)
        } else {
            end
        };
    }
    pages
}
