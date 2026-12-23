// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Decides which rows each printed page shows, and which table headers and footers repeat on it.

use wave_dom::Damage;
use wave_layout::box_tree::BoxKind;
use wave_layout::geometry::PhysicalRect;
use wave_layout::query::absolute_layout_rect;
use wave_layout::style_extract::{BorderCollapse, BreakValue};

use super::page_cut::{collect_landmarks, same_place, shared_cut, Landmark};
use super::{
    collect_break_intents, collect_node_y_ranges, collect_orphan_guards, document_height,
    max_printed_height, merge_break_intervals, select_band_end, walk_fragments, MAX_PAGES,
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
        let node_ranges = collect_node_y_ranges(doc, max_printed_height(sizes.tallest()) as f32);
        let (forced, avoided) = collect_break_intents(doc);
        let tables = collect_tables(doc);
        let mut guards = collect_orphan_guards(doc);
        // A page does not end with a header that has no row under it.
        guards.extend(
            tables
                .iter()
                .filter_map(|table| table.header.map(|header| (table.top, header.bottom))),
        );
        Self {
            width,
            total_height: document_height(doc).max(f64::from(sizes.first.height)),
            forced,
            avoided: merge_break_intervals(&avoided),
            unbreakable: merge_break_intervals(&node_ranges),
            guards: merge_break_intervals(&guards),
            contents: if tables.is_empty() {
                Vec::new()
            } else {
                collect_contents(doc)
            },
            tables,
            landmarks: if has_other_widths {
                collect_landmarks(doc)
            } else {
                Vec::new()
            },
        }
    }

    fn band_end(&self, y: f64, room: f64) -> f64 {
        select_band_end(
            y,
            self.total_height,
            room,
            &self.forced,
            &self.avoided,
            &self.unbreakable,
            &self.guards,
        )
    }

    /// Show the backgrounds beside a repeated group too, unless other content stands there.
    fn widen(&self, part: &mut PagePart) {
        let has_neighbours = self.contents.iter().any(|rect| {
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
    ) -> (f64, Vec<PagePart>) {
        const MAX_TRIES: usize = 4;
        let room = page_height - header_height;
        let mut footer_height = 0.0;
        let mut end = self.band_end(y, room);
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
            end = self.band_end(y, room - footer_height);
        }
        (end, Vec::new())
    }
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
    let tree = doc.layout.fragments();
    let boxes = doc.layout.boxes();
    walk_fragments(tree, &mut |id, fragment| {
        let table = boxes.get(fragment.box_id);
        let Some(table) = table.filter(|node| node.kind == BoxKind::Table) else {
            return;
        };
        let group_rect = |kind: BoxKind| {
            let group = tree.children(id).find(|&child| {
                let node = tree.get(child).and_then(|child| boxes.get(child.box_id));
                node.is_some_and(|node| {
                    node.kind == kind
                        && boxes.style_by_id(node.style_id).break_inside == BreakValue::Avoid
                })
            })?;
            let rect = absolute_layout_rect(tree, group)?;
            let is_visible = rect.y.is_finite() && rect.height.is_finite() && rect.height > 0.0;
            is_visible.then_some(rect)
        };
        let header = group_rect(BoxKind::TableHeaderGroup);
        let footer = group_rect(BoxKind::TableFooterGroup);
        if header.is_none() && footer.is_none() {
            return;
        }
        let Some(rect) = absolute_layout_rect(tree, id).filter(|rect| rect.y.is_finite()) else {
            return;
        };
        let style = boxes.style_by_id(table.style_id);
        let border = fragment.border(tree);
        let (spacing, border_above, border_below) =
            if style.border_collapse == BorderCollapse::Collapse {
                (0.0, border.top, border.bottom)
            } else {
                (style.border_spacing.1, 0.0, 0.0)
            };
        tables.push(TableGroups {
            top: rect.y,
            bottom: rect.y + rect.height - border.bottom - fragment.padding(tree).bottom,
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

fn collect_contents(doc: &WaveDoc) -> Vec<PhysicalRect> {
    let mut contents = Vec::new();
    let tree = doc.layout.fragments();
    walk_fragments(tree, &mut |id, fragment| {
        if fragment.first_child.is_some() && tree.lines_for(fragment).is_empty() {
            return;
        }
        let rect = absolute_layout_rect(tree, id);
        contents.extend(rect.filter(|rect| rect.width > 0.0 && rect.height > 0.0));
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
        let (mut headers, header_height) = layout.headers_from(y, page_height);
        let (mut end, mut footers) = layout.end_and_footers(y, page_height, header_height);
        let next = layout_of(sizes.of_page(pages.len() + 1));
        let is_last = end >= layout.total_height;
        let changes_width = !is_last && next.width != layout.width;
        if changes_width {
            let lowest = y + page_height / 2.0;
            end = shared_cut(&layout.landmarks, &next.landmarks, end, lowest);
        }
        let main = PagePart {
            rows: (y, end),
            columns: (0.0, size.width as f32),
            place: header_height,
        };
        for footer in &mut footers {
            footer.place += main.bottom();
        }
        for part in headers.iter_mut().chain(&mut footers) {
            layout.widen(part);
        }
        pages.push(PlannedPage {
            width: size.width,
            main,
            headers,
            footers,
        });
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
