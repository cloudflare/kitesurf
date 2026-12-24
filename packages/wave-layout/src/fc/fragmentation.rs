// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS Fragmentation Level 3 page slicing over a laid-out fragment tree.

use crate::box_tree::{BoxKind, BoxTree};
use crate::fragment::{Fragment, FragmentTree};
use crate::style_extract::{BreakValue, DisplayMode, FlexDirection};
use crate::{BoxId, FragmentId};

const EPSILON: f32 = 1e-4;

/// One printed page slice over document Y coordinates.
#[derive(Clone, Debug, PartialEq)]
pub struct PageSlice {
    pub page_index: u32,
    pub y_start: f32,
    pub y_end: f32,
    pub repeated_headers: Vec<FragmentId>,
    pub repeated_footers: Vec<FragmentId>,
}

/// Result of slicing a fragment tree into printed pages.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FragmentationPlan {
    pub page_height: f32,
    pub pages: Vec<PageSlice>,
}

#[derive(Clone, Copy, Debug)]
struct AvoidSpan {
    start: f32,
    end: f32,
}

#[derive(Clone, Debug, Default)]
struct TableInfo {
    headers: Vec<FragmentId>,
    footers: Vec<FragmentId>,
    y_start: f32,
    y_end: f32,
}

#[derive(Default)]
struct BreakInfo {
    forced: Vec<f32>,
    avoid: Vec<AvoidSpan>,
    orphans: Vec<AvoidSpan>,
    tables: Vec<TableInfo>,
    min_y: f32,
    max_y: f32,
    has_bounds: bool,
}

impl BreakInfo {
    fn include(&mut self, start: f32, end: f32) {
        if !start.is_finite() || !end.is_finite() {
            return;
        }
        if !self.has_bounds {
            (self.min_y, self.max_y, self.has_bounds) = (start, end, true);
            return;
        }
        self.min_y = self.min_y.min(start);
        self.max_y = self.max_y.max(end);
    }
}

/// Slice a fragment tree into page ranges honoring CSS fragmentation breaks.
pub fn paginate_fragment_tree(
    boxes: &BoxTree,
    fragments: &FragmentTree,
    page_height: f32,
) -> FragmentationPlan {
    let Some(info) = collect_breaks(boxes, fragments) else {
        return plan(page_height, Vec::new());
    };
    if !page_height.is_finite() || page_height <= 0.0 {
        return plan(page_height, vec![page_slice(0, 0.0, 0.0)]);
    }
    if !info.has_bounds {
        return plan(page_height, Vec::new());
    }
    let mut pages = slice_pages(&info, page_height);
    apply_table_repeats(&mut pages, &info.tables);
    plan(page_height, pages)
}

fn plan(page_height: f32, pages: Vec<PageSlice>) -> FragmentationPlan {
    FragmentationPlan { page_height, pages }
}

fn collect_breaks(boxes: &BoxTree, fragments: &FragmentTree) -> Option<BreakInfo> {
    let root = fragments.root()?;
    let mut info = BreakInfo::default();
    let mut stack = vec![(root, None::<usize>, 0.0f32, false)];
    for _ in 0..fragments.len() {
        let Some((id, table_idx, parent_y, in_row_flex)) = stack.pop() else {
            break;
        };
        let fragment = fragments.get(id)?;
        let (next_table, abs_top, child_in_row_flex) = visit_fragment(
            boxes,
            fragments,
            id,
            fragment,
            table_idx,
            parent_y,
            in_row_flex,
            &mut info,
        );
        let children: Vec<FragmentId> = fragments.children(id).collect();
        for child in children.into_iter().rev() {
            stack.push((child, next_table, abs_top, child_in_row_flex));
        }
    }
    Some(info)
}

#[allow(clippy::too_many_arguments)]
fn visit_fragment(
    boxes: &BoxTree,
    fragments: &FragmentTree,
    id: FragmentId,
    fragment: &Fragment,
    table_idx: Option<usize>,
    parent_y: f32,
    in_row_flex: bool,
    info: &mut BreakInfo,
) -> (Option<usize>, f32, bool) {
    let node = boxes.get(fragment.box_id);
    let kind = node.map_or(BoxKind::Block, |item| item.kind);
    let start = parent_y + fragment.border_rect.y;
    let end = start + fragment.border_rect.height;
    info.include(start, end);
    expand_table(info, table_idx, start, end);
    let mut next_table = table_idx;
    if kind == BoxKind::Table && start.is_finite() && end.is_finite() {
        let table = TableInfo {
            y_start: start,
            y_end: end,
            ..TableInfo::default()
        };
        info.tables.push(table);
        next_table = Some(info.tables.len() - 1);
    }
    if let Some(table) = next_table.and_then(|index| info.tables.get_mut(index)) {
        match kind {
            BoxKind::TableHeaderGroup => table.headers.push(id),
            BoxKind::TableFooterGroup => table.footers.push(id),
            _ => {}
        }
    }
    let style = node.map(|item| boxes.style_by_id(item.style_id));
    let mut line_tops: Vec<f32> = Vec::new();
    for line in fragments.lines_for(fragment) {
        let (y0, y1) = (start + line.rect.y, start + line.rect.y + line.rect.height);
        if !y0.is_finite() || !y1.is_finite() || y1 <= y0 + EPSILON {
            continue;
        }
        line_tops.push(y0);
        info.include(y0, y1);
        expand_table(info, next_table, y0, y1);
        info.avoid.push(avoid_span(y0, y1));
    }
    let has_height = end > start + EPSILON;
    let row_flex = is_row_flex(boxes, fragment.box_id);
    if let Some(style) = style {
        if !in_row_flex && !row_flex {
            if is_forced(style.break_before()) && start.is_finite() {
                info.forced.push(start);
            }
            if is_forced(style.break_after()) && end.is_finite() {
                info.forced.push(end);
            }
        }
        if style.break_inside() == BreakValue::Avoid && has_height {
            info.avoid.push(avoid_span(start, end));
        }
        let orphans = usize::from(style.orphans().max(1));
        if orphans >= 2 && line_tops.len() >= orphans {
            line_tops.sort_by(f32::total_cmp);
            let guard_end = line_tops[orphans - 1];
            if guard_end > start + 0.5 {
                info.orphans.push(avoid_span(start, guard_end));
            }
        }
    }
    let display = style.map(|item| item.display);
    let monolithic = matches!(kind, BoxKind::Replaced | BoxKind::InlineBlock)
        || matches!(
            display,
            Some(DisplayMode::InlineFlex | DisplayMode::InlineGrid | DisplayMode::InlineTable)
        );
    if monolithic && has_height {
        info.avoid.push(avoid_span(start, end));
    }
    if !in_row_flex && row_flex {
        let (before, after) = collect_row_flex_breaks(boxes, fragments, id, start, info);
        if before && start.is_finite() {
            info.forced.push(start);
        }
        if after && end.is_finite() {
            info.forced.push(end);
        }
    }
    (next_table, start, row_flex)
}

fn is_row_flex(boxes: &BoxTree, box_id: BoxId) -> bool {
    let Some(node) = boxes.get(box_id) else {
        return false;
    };
    if node.kind != BoxKind::Flex {
        return false;
    }
    let style = boxes.style_by_id(node.style_id);
    matches!(
        style.flex_direction(),
        FlexDirection::Row | FlexDirection::RowReverse
    )
}

fn collect_row_flex_breaks(
    boxes: &BoxTree,
    fragments: &FragmentTree,
    flex_id: FragmentId,
    origin_y: f32,
    info: &mut BreakInfo,
) -> (bool, bool) {
    let Some(flex) = fragments.get(flex_id) else {
        return (false, false);
    };
    let Some(node) = boxes.get(flex.box_id) else {
        return (false, false);
    };
    let style = boxes.style_by_id(node.style_id);
    let mut prop_before = is_forced(style.break_before());
    let mut prop_after = is_forced(style.break_after());
    let mut items: Vec<(f32, f32, bool, bool)> = Vec::new();
    for child_id in fragments.children(flex_id) {
        let Some(child) = fragments.get(child_id) else {
            continue;
        };
        let Some(child_node) = boxes.get(child.box_id) else {
            continue;
        };
        let top = origin_y + child.border_rect.y;
        let bottom = top + child.border_rect.height;
        let (before, after) = if is_row_flex(boxes, child.box_id) {
            collect_row_flex_breaks(boxes, fragments, child_id, top, info)
        } else {
            let child_style = boxes.style_by_id(child_node.style_id);
            (
                is_forced(child_style.break_before()),
                is_forced(child_style.break_after()),
            )
        };
        items.push((top, bottom, before, after));
    }
    let lines = group_flex_lines(items);
    let last = lines.len().saturating_sub(1);
    for (index, (line_top, line_bottom, has_before, has_after)) in lines.into_iter().enumerate() {
        if has_before {
            if index == 0 {
                prop_before = true;
            } else if line_top.is_finite() {
                info.forced.push(line_top);
            }
        }
        if has_after {
            if index == last {
                prop_after = true;
            } else if line_bottom.is_finite() {
                info.forced.push(line_bottom);
            }
        }
    }
    (prop_before, prop_after)
}

fn group_flex_lines(mut items: Vec<(f32, f32, bool, bool)>) -> Vec<(f32, f32, bool, bool)> {
    items.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut lines: Vec<(f32, f32, bool, bool)> = Vec::new();
    let mut index = 0usize;
    while index < items.len() {
        let line_top = items[index].0;
        let mut line_bottom = items[index].1;
        let mut has_before = items[index].2;
        let mut has_after = items[index].3;
        let mut next = index + 1;
        while next < items.len()
            && (items[next].0 < line_bottom - EPSILON || (items[next].0 - line_top).abs() <= 0.5)
        {
            line_bottom = line_bottom.max(items[next].1);
            has_before |= items[next].2;
            has_after |= items[next].3;
            next += 1;
        }
        lines.push((line_top, line_bottom, has_before, has_after));
        index = next;
    }
    lines
}

fn avoid_span(start: f32, end: f32) -> AvoidSpan {
    AvoidSpan { start, end }
}

fn expand_table(info: &mut BreakInfo, table_idx: Option<usize>, start: f32, end: f32) {
    let Some(table) = table_idx.and_then(|index| info.tables.get_mut(index)) else {
        return;
    };
    table.y_start = table.y_start.min(start);
    table.y_end = table.y_end.max(end);
}

fn is_forced(value: BreakValue) -> bool {
    matches!(value, BreakValue::Always | BreakValue::Page)
}

fn slice_pages(info: &BreakInfo, page_height: f32) -> Vec<PageSlice> {
    let mut pages = Vec::new();
    let mut page_start = info.min_y;
    let doc_end = info.max_y;
    if doc_end <= page_start + EPSILON {
        pages.push(page_slice(0, page_start, doc_end.max(page_start)));
        return pages;
    }
    while page_start < doc_end {
        let page_end = next_page_end(info, page_start, doc_end, page_height);
        if page_end <= page_start {
            break;
        }
        let index = u32::try_from(pages.len()).unwrap_or(u32::MAX);
        pages.push(page_slice(index, page_start, page_end));
        page_start = page_end;
    }
    pages
}

fn next_page_end(info: &BreakInfo, page_start: f32, doc_end: f32, page_height: f32) -> f32 {
    let natural_end = (page_start + page_height).min(doc_end);
    if let Some(cut) = forced_cut(&info.forced, page_start, natural_end) {
        return cut.clamp(page_start, doc_end);
    }
    if natural_end >= doc_end - EPSILON {
        return doc_end;
    }
    if let Some(snap) = avoid_snap(&info.avoid, page_start, natural_end) {
        return snap.min(doc_end);
    }
    if let Some(snap) = orphan_snap(&info.orphans, page_start, natural_end) {
        return snap.min(doc_end);
    }
    natural_end
}

fn forced_cut(forced: &[f32], page_start: f32, natural_end: f32) -> Option<f32> {
    forced
        .iter()
        .copied()
        .filter(|&y| y > page_start + EPSILON && y <= natural_end + EPSILON)
        .min_by(f32::total_cmp)
}

fn avoid_snap(avoid: &[AvoidSpan], start: f32, end: f32) -> Option<f32> {
    let mut snap: Option<f32> = None;
    for span in avoid {
        let cuts = span.start < end - EPSILON && span.end > end + EPSILON;
        if !cuts || span.start <= start + EPSILON {
            continue;
        }
        snap = Some(snap.map_or(span.start, |current| current.min(span.start)));
    }
    snap
}

fn orphan_snap(guards: &[AvoidSpan], start: f32, end: f32) -> Option<f32> {
    let mut snap: Option<f32> = None;
    for span in guards {
        if span.start >= end - EPSILON || end > span.end + EPSILON || span.start <= start + EPSILON
        {
            continue;
        }
        snap = Some(snap.map_or(span.start, |current| current.min(span.start)));
    }
    snap
}

fn page_overlaps_table(page: &PageSlice, table: &TableInfo) -> bool {
    page.y_start < table.y_end - EPSILON && page.y_end > table.y_start + EPSILON
}

fn apply_table_repeats(pages: &mut [PageSlice], tables: &[TableInfo]) {
    for table in tables {
        if table.headers.is_empty() && table.footers.is_empty() {
            continue;
        }
        let Some(first) = pages.iter().position(|p| page_overlaps_table(p, table)) else {
            continue;
        };
        let last = pages.iter().rposition(|p| page_overlaps_table(p, table));
        if last == Some(first) {
            continue;
        }
        for (index, page) in pages.iter_mut().enumerate() {
            if !page_overlaps_table(page, table) {
                continue;
            }
            if index > first {
                push_unique(&mut page.repeated_headers, &table.headers);
            }
            push_unique(&mut page.repeated_footers, &table.footers);
        }
    }
}

fn push_unique(target: &mut Vec<FragmentId>, items: &[FragmentId]) {
    for &item in items {
        if !target.contains(&item) {
            target.push(item);
        }
    }
}

fn page_slice(index: u32, y_start: f32, y_end: f32) -> PageSlice {
    PageSlice {
        page_index: index,
        y_start,
        y_end,
        repeated_headers: Vec::new(),
        repeated_footers: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::{paginate_fragment_tree, FragmentationPlan};
    use crate::box_tree::{BoxKind, BoxTree};
    use crate::fragment::{FragmentInit, FragmentPayload, FragmentTree, LineBox};
    use crate::geometry::PhysicalRect;
    use crate::style_extract::{BoxStyle, BreakValue};
    use crate::{BoxId, FragmentId};

    fn breaks(before: BreakValue, after: BreakValue, inside: BreakValue) -> BoxStyle {
        BoxStyle::default().with_rare_field(|rare| {
            rare.break_before = before;
            rare.break_after = after;
            rare.break_inside = inside;
        })
    }

    fn fragment(box_id: BoxId, y: f32, h: f32) -> FragmentInit {
        let border_rect = PhysicalRect {
            width: 200.0,
            y,
            height: h,
            ..PhysicalRect::default()
        };
        FragmentInit::new(box_id, None, border_rect)
    }

    struct Doc(BoxTree, FragmentTree, (BoxId, FragmentId));

    impl Doc {
        fn new(root_h: f32) -> Self {
            let mut boxes = BoxTree::new();
            let root_box = boxes.alloc_box_with_style(BoxKind::Block, None, BoxStyle::default());
            boxes.set_root(root_box);
            let mut fragments = FragmentTree::new();
            let root_fragment = fragments.alloc_fragment(fragment(root_box, 0.0, root_h));
            fragments.set_root(root_fragment);
            Self(boxes, fragments, (root_box, root_fragment))
        }

        fn add_under(
            &mut self,
            parent: (BoxId, FragmentId),
            kind: BoxKind,
            style: BoxStyle,
            y: f32,
            h: f32,
        ) -> (BoxId, FragmentId) {
            let (parent_box, parent_fragment) = parent;
            let box_id = self.0.alloc_box_with_style(kind, None, style);
            self.0.append_child(parent_box, box_id);
            let fragment_id = self.1.alloc_fragment(fragment(box_id, y, h));
            self.1.append_child(parent_fragment, fragment_id);
            (box_id, fragment_id)
        }
    }

    fn assert_pages(plan: &FragmentationPlan, expected: &[(f32, f32)]) {
        assert_eq!(plan.pages.len(), expected.len());
        for (index, &(start, end)) in expected.iter().enumerate() {
            let page = &plan.pages[index];
            assert_eq!(page.page_index, index as u32);
            assert!((page.y_start - start).abs() < 1e-4);
            assert!((page.y_end - end).abs() < 1e-4);
        }
    }

    #[test]
    fn paginates_uniform_blocks_across_multiple_pages() {
        let mut doc = Doc::new(300.0);
        for index in 0..3 {
            let y = index as f32 * 100.0;
            doc.add_under(doc.2, BoxKind::Block, BoxStyle::default(), y, 100.0);
        }
        let plan = paginate_fragment_tree(&doc.0, &doc.1, 100.0);
        assert!((plan.page_height - 100.0).abs() < 1e-4);
        assert_pages(&plan, &[(0.0, 100.0), (100.0, 200.0), (200.0, 300.0)]);
    }

    #[test]
    fn forced_breaks_split_pages_cleanly() {
        let mut doc = Doc::new(300.0);
        let auto = BreakValue::Auto;
        let after = breaks(auto, BreakValue::Always, auto);
        let before = breaks(BreakValue::Page, auto, auto);
        doc.add_under(doc.2, BoxKind::Block, after, 0.0, 100.0);
        doc.add_under(doc.2, BoxKind::Block, before.clone(), 100.0, 100.0);
        doc.add_under(doc.2, BoxKind::Block, before, 200.0, 100.0);
        let plan = paginate_fragment_tree(&doc.0, &doc.1, 1000.0);
        assert_pages(&plan, &[(0.0, 100.0), (100.0, 200.0), (200.0, 300.0)]);
    }

    #[test]
    fn break_inside_avoid_moves_card_to_next_page() {
        let mut doc = Doc::new(250.0);
        let auto = BreakValue::Auto;
        let card = breaks(auto, auto, BreakValue::Avoid);
        doc.add_under(doc.2, BoxKind::Block, BoxStyle::default(), 0.0, 80.0);
        doc.add_under(doc.2, BoxKind::Block, card, 80.0, 100.0);
        doc.add_under(doc.2, BoxKind::Block, BoxStyle::default(), 180.0, 70.0);
        let plan = paginate_fragment_tree(&doc.0, &doc.1, 120.0);
        assert_pages(&plan, &[(0.0, 80.0), (80.0, 200.0), (200.0, 250.0)]);
    }

    #[test]
    fn oversized_monolithic_block_makes_forward_progress() {
        let mut doc = Doc::new(350.0);
        let auto = BreakValue::Auto;
        let block = breaks(auto, auto, BreakValue::Avoid);
        doc.add_under(doc.2, BoxKind::Block, block, 0.0, 350.0);
        let plan = paginate_fragment_tree(&doc.0, &doc.1, 100.0);
        assert_pages(
            &plan,
            &[(0.0, 100.0), (100.0, 200.0), (200.0, 300.0), (300.0, 350.0)],
        );
    }

    #[test]
    fn tall_avoid_block_moves_to_the_next_page_then_slices() {
        let mut doc = Doc::new(300.0);
        let auto = BreakValue::Auto;
        let block = breaks(auto, auto, BreakValue::Avoid);
        doc.add_under(doc.2, BoxKind::Block, BoxStyle::default(), 0.0, 50.0);
        doc.add_under(doc.2, BoxKind::Block, block, 50.0, 250.0);
        let plan = paginate_fragment_tree(&doc.0, &doc.1, 100.0);
        assert_pages(
            &plan,
            &[(0.0, 50.0), (50.0, 150.0), (150.0, 250.0), (250.0, 300.0)],
        );
    }

    #[test]
    fn inline_block_moves_to_the_next_page_instead_of_slicing() {
        let mut doc = Doc::new(200.0);
        doc.add_under(doc.2, BoxKind::Block, BoxStyle::default(), 0.0, 80.0);
        doc.add_under(doc.2, BoxKind::InlineBlock, BoxStyle::default(), 80.0, 40.0);
        doc.add_under(doc.2, BoxKind::Block, BoxStyle::default(), 120.0, 80.0);
        let plan = paginate_fragment_tree(&doc.0, &doc.1, 100.0);
        assert_pages(&plan, &[(0.0, 80.0), (80.0, 180.0), (180.0, 200.0)]);
    }

    #[test]
    fn orphans_moves_a_block_to_the_next_page() {
        let mut doc = Doc::new(200.0);
        let style = BoxStyle {
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.orphans = 2;
        });
        let (root_box, root_fragment) = doc.2;
        let block_box = doc.0.alloc_box_with_style(BoxKind::Block, None, style);
        doc.0.append_child(root_box, block_box);
        let lines: Vec<LineBox> = (0..4)
            .map(|index| LineBox {
                rect: PhysicalRect {
                    width: 200.0,
                    y: index as f32 * 20.0,
                    height: 20.0,
                    ..PhysicalRect::default()
                },
                ..LineBox::default()
            })
            .collect();
        let (start, len) = doc.1.push_lines(lines);
        let init = FragmentInit::new(
            block_box,
            None,
            PhysicalRect {
                width: 200.0,
                y: 80.0,
                height: 80.0,
                ..PhysicalRect::default()
            },
        )
        .payload(FragmentPayload::LineRange { start, len });
        let block_frag = doc.1.alloc_fragment(init);
        doc.1.append_child(root_fragment, block_frag);
        let plan = paginate_fragment_tree(&doc.0, &doc.1, 100.0);
        assert_pages(&plan, &[(0.0, 80.0), (80.0, 180.0), (180.0, 200.0)]);
    }

    #[test]
    fn nested_break_inside_avoid_uses_absolute_y() {
        let mut doc = Doc::new(300.0);
        let auto = BreakValue::Auto;
        let outer = doc.add_under(doc.2, BoxKind::Block, BoxStyle::default(), 80.0, 140.0);
        let card = breaks(auto, auto, BreakValue::Avoid);
        doc.add_under(outer, BoxKind::Block, card, 10.0, 100.0);
        let plan = paginate_fragment_tree(&doc.0, &doc.1, 120.0);
        assert_pages(&plan, &[(0.0, 90.0), (90.0, 210.0), (210.0, 300.0)]);
    }

    #[test]
    fn table_repeats_header_and_footer_across_pages() {
        let mut doc = Doc::new(200.0);
        let table = doc.add_under(doc.2, BoxKind::Table, BoxStyle::default(), 0.0, 200.0);
        let header = BoxKind::TableHeaderGroup;
        let (_, header_id) = doc.add_under(table, header, BoxStyle::default(), 0.0, 50.0);
        doc.add_under(table, BoxKind::TableRow, BoxStyle::default(), 50.0, 130.0);
        let footer = BoxKind::TableFooterGroup;
        let (_, footer_id) = doc.add_under(table, footer, BoxStyle::default(), 180.0, 20.0);
        let plan = paginate_fragment_tree(&doc.0, &doc.1, 100.0);
        assert_pages(&plan, &[(0.0, 100.0), (100.0, 200.0)]);
        assert!(plan.pages[0].repeated_headers.is_empty());
        assert_eq!(plan.pages[1].repeated_headers, vec![header_id]);
        assert!(plan.pages[1].repeated_footers.contains(&footer_id));
    }

    #[test]
    fn invalid_page_height_and_empty_tree_are_safe() {
        let doc = Doc::new(100.0);
        let zero = paginate_fragment_tree(&doc.0, &doc.1, 0.0);
        assert_eq!(zero.pages.len(), 1);
        assert!(zero.pages[0].y_start.abs() < 1e-4 && zero.pages[0].y_end.abs() < 1e-4);
        assert_eq!(paginate_fragment_tree(&doc.0, &doc.1, -10.0).pages.len(), 1);
        let empty = paginate_fragment_tree(&BoxTree::new(), &FragmentTree::new(), 100.0);
        assert!(empty.pages.is_empty());
    }

    #[test]
    fn nested_row_flex_propagates_item_breaks_without_border_slivers() {
        let mut doc = Doc::new(260.0);
        let auto = BreakValue::Auto;
        let before = breaks(BreakValue::Page, auto, auto);
        let after = breaks(auto, BreakValue::Page, auto);
        doc.add_under(doc.2, BoxKind::Block, BoxStyle::default(), 0.0, 20.0);
        let outer = doc.add_under(doc.2, BoxKind::Flex, BoxStyle::default(), 20.0, 220.0);
        let nested_a = doc.add_under(outer, BoxKind::Flex, BoxStyle::default(), 10.0, 100.0);
        doc.add_under(nested_a, BoxKind::Block, BoxStyle::default(), 4.0, 46.0);
        doc.add_under(nested_a, BoxKind::Block, BoxStyle::default(), 4.0, 46.0);
        doc.add_under(nested_a, BoxKind::Block, after, 50.0, 46.0);
        doc.add_under(nested_a, BoxKind::Block, BoxStyle::default(), 50.0, 46.0);
        let nested_b = doc.add_under(outer, BoxKind::Flex, BoxStyle::default(), 110.0, 100.0);
        doc.add_under(nested_b, BoxKind::Block, before, 4.0, 46.0);
        doc.add_under(nested_b, BoxKind::Block, BoxStyle::default(), 4.0, 46.0);
        doc.add_under(nested_b, BoxKind::Block, BoxStyle::default(), 50.0, 46.0);
        doc.add_under(nested_b, BoxKind::Block, BoxStyle::default(), 50.0, 46.0);
        doc.add_under(doc.2, BoxKind::Block, BoxStyle::default(), 240.0, 20.0);
        let plan = paginate_fragment_tree(&doc.0, &doc.1, 500.0);
        assert_pages(&plan, &[(0.0, 130.0), (130.0, 260.0)]);
    }
}
