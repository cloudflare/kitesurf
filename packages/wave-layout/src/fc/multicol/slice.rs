// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Break collection and fragment slicing for multi-column layout.

use core::cmp::Ordering;

use rustc_hash::{FxHashMap, FxHashSet};

use crate::box_tree::{BoxKind, BoxTree};
use crate::fragment::{ColumnInfo, Fragment, FragmentInit, FragmentPayload, FragmentTree, LineBox};
use crate::geometry::{ceil_to_layout_unit, Direction, PhysicalEdges, PhysicalRect, WritingMode};
use crate::style_extract::{BoxSizing, BoxStyle, BreakValue, DisplayMode, OverflowMode, PositionKind};
use crate::sort::stable_by;
use crate::FragmentId;

use super::extents::{reversed_x, reversed_y, Extents};
use super::{starts_column, EPS};

/// Depth limit for recursive slicing; deeper boxes are left unsplit.
const MAX_SLICE_DEPTH: usize = 512;

#[derive(Default)]
pub(super) struct Breaks {
    pub(super) cuts: Vec<f32>,
    pub(super) forced: Vec<f32>,
    pub(super) avoid: Vec<(f32, f32)>,
    pub(super) monolithic: Vec<(f32, f32)>,
    pub(super) avoid_before: Vec<f32>,
    /// The cuts that nothing avoids, in order.
    open_cuts: Vec<f32>,
    /// Borders and paddings of boxes at their start and end. None of them is cut.
    pub(super) edges: Vec<(f32, f32)>,
    /// Block size of the tallest line, uncut box or box edge. Balanced columns are as tall.
    pub(super) tallest: f32,
    /// Where content touches the edges of its box. Balanced columns are not cut there.
    glued: Vec<f32>,
    /// Where lines, uncut boxes and box edges end.
    bottoms: Vec<f32>,
    pub(super) first_top: Option<f32>,
    pub(super) end: f32,
    /// The margin after the last box. It takes part in the height, but no column starts in it.
    pub(super) end_margin: f32,
    pub(super) paragraphs: Vec<Paragraph>,
    pub(super) overflow: Overflow,
    pub(super) made_cuts: Cuts,
    /// Block margins between boxes. The rest of a margin does not continue in the next column.
    margins: Vec<(f32, f32)>,
    /// Whether a multi-column box is among the content.
    pub(super) holds_columns: bool,
    /// Where the content of boxes ends that have a border or padding after it.
    content_ends: Vec<f32>,
    /// Lines, which overflow a column that is too low for them instead of being cut.
    lines: Vec<(f32, f32)>,
    /// Boxes whose edges come back in each column, an outer box before those inside it.
    clones: Vec<ClonedEdges>,
}

/// A box with `box-decoration-break: clone`, in flow coordinates.
struct ClonedEdges {
    top: f32,
    bottom: f32,
    /// Border and padding at the start and at the end.
    start: f32,
    end: f32,
}

impl ClonedEdges {
    fn is_cut_at(&self, cut: f32) -> bool {
        self.top < cut - EPS && self.bottom > cut + EPS
    }
}

/// What fits in a column.
struct Room {
    /// Where the content starts, behind the edges that come back in every column.
    first: f32,
    /// The last place to cut at.
    last: f32,
}

/// The lines of a box, which prefers to keep some of them together on both sides of a cut.
pub(super) struct Paragraph {
    tops: Vec<f32>,
    end: f32,
    orphans: usize,
    widows: usize,
}

impl Paragraph {
    /// Where to cut instead of at `cut`, in a column from `start`. `None` when too few lines
    /// would stay in the column. Lines that cannot be kept together after the cut are split.
    fn cut(&self, start: f32, cut: f32) -> Option<f32> {
        let first = self.tops.partition_point(|&top| top < start - EPS);
        let next = self.tops.partition_point(|&top| top < cut - EPS);
        let rest = self.tops.len() - next;
        if rest == 0 || next == first {
            return Some(cut);
        }
        let kept = next - first;
        if kept < self.orphans {
            return None;
        }
        let missing = self.widows.saturating_sub(rest);
        if missing > 0 && kept >= self.orphans + missing {
            return Some(self.tops[next - missing]);
        }
        Some(cut)
    }

    fn is_cut_at(&self, cut: f32) -> bool {
        self.end > cut + EPS && self.tops.first().is_some_and(|&top| top < cut - EPS)
    }
}

/// Lowest content of the boxes whose content runs past their own bottom, in flow coordinates.
/// Collected once, so a cut does not have to walk a subtree again at every level.
#[derive(Default)]
pub(super) struct Overflow(FxHashMap<FragmentId, f32>);

/// Where the content of a box went that a column break cut.
#[derive(Clone, Copy)]
struct Cut {
    rest: FragmentId,
    at: f32,
    /// Where the content of the rest starts in it.
    lead: f32,
    old_extent: f32,
    first_extent: f32,
}

/// The cuts of the boxes in some columns, by the piece before the cut.
#[derive(Default)]
pub(super) struct Cuts {
    cuts: FxHashMap<FragmentId, Cut>,
    fresh: FxHashSet<FragmentId>,
    /// The first piece of a cut text without lines, and how far its lines are moved in this one.
    strips: FxHashMap<FragmentId, (FragmentId, f32)>,
}

impl Cuts {
    /// The piece that has the place `point` of a box, and the place in that piece.
    pub(super) fn find(
        &self,
        mut piece: FragmentId,
        mut point: (f32, f32),
        axis: BlockAxis,
    ) -> (FragmentId, (f32, f32)) {
        while let Some(cut) = self.cuts.get(&piece) {
            let place = if axis.vertical {
                &mut point.0
            } else {
                &mut point.1
            };
            let is_reversed = axis.vertical && axis.reversed;
            let along = if is_reversed {
                cut.old_extent - *place
            } else {
                *place
            };
            if along < cut.at - EPS {
                // Places count from the left edge, which moved to the right in this piece.
                *place -= if is_reversed {
                    cut.old_extent - cut.first_extent
                } else {
                    0.0
                };
                break;
            }
            *place -= if is_reversed { 0.0 } else { cut.at - cut.lead };
            piece = cut.rest;
        }
        (piece, point)
    }
}

impl Overflow {
    pub(super) fn bottom_of(&self, id: FragmentId, own_bottom: f32) -> f32 {
        self.0
            .get(&id)
            .map_or(own_bottom, |deepest| deepest.max(own_bottom))
    }
}

/// Maps physical rectangles onto a multicol container's block axis.
#[derive(Clone, Copy)]
pub(super) struct BlockAxis {
    pub(super) vertical: bool,
    /// The block-start edge is the physical right edge.
    pub(super) reversed: bool,
    /// Physical coordinate of the container content box block-start edge.
    pub(super) origin: f32,
}

impl BlockAxis {
    pub(super) fn new(mode: WritingMode, origin: f32) -> Self {
        Self {
            vertical: mode.is_vertical(),
            reversed: mode.starts_right(),
            origin,
        }
    }

    /// Block offset of `rect`'s block-start edge from the axis origin.
    pub(super) fn flow(self, rect: PhysicalRect) -> f32 {
        if self.vertical {
            if self.reversed {
                self.origin - (rect.x + rect.width)
            } else {
                rect.x - self.origin
            }
        } else {
            rect.y - self.origin
        }
    }

    pub(super) fn extent(self, rect: PhysicalRect) -> f32 {
        if self.vertical {
            rect.width
        } else {
            rect.height
        }
    }

    /// Put `rect`'s block-start edge at `flow` from the axis origin.
    pub(super) fn place(self, rect: &mut PhysicalRect, flow: f32) {
        if self.vertical {
            rect.x = if self.reversed {
                self.origin - flow - rect.width
            } else {
                self.origin + flow
            };
        } else {
            rect.y = self.origin + flow;
        }
    }

    /// Block offset of a child rectangle from its parent fragment's block-start edge.
    pub(super) fn child_offset(self, parent_extent: f32, rect: PhysicalRect) -> f32 {
        if self.vertical {
            if self.reversed {
                parent_extent - (rect.x + rect.width)
            } else {
                rect.x
            }
        } else {
            rect.y
        }
    }

    /// Move a rectangle into a continuation fragment's local block coordinates.
    pub(super) fn shift_continuation(self, rect: &mut PhysicalRect, cut: f32) {
        if self.vertical {
            if !self.reversed {
                rect.x -= cut;
            }
        } else {
            rect.y -= cut;
        }
    }
}

impl Breaks {
    /// Block size of the edges that come back at the start of a column from `start`.
    pub(super) fn lead(&self, start: f32) -> f32 {
        let cut = self.clones.iter().filter(|clone| clone.is_cut_at(start));
        cut.map(|clone| clone.start).sum()
    }

    /// Block size of the edges that come after the content of a column cut at `cut`.
    pub(super) fn trail(&self, cut: f32) -> f32 {
        let cut = self.clones.iter().filter(|clone| clone.is_cut_at(cut));
        cut.map(|clone| clone.end).sum()
    }

    /// Room for content from `start` in a column of `height`, without the edges that come back in
    /// it. Content behind such an edge gets at least one pixel, so that it can advance.
    fn room(&self, start: f32, height: f32) -> Room {
        let mut first = start;
        let mut last = start - self.lead(start) + height;
        for clone in &self.clones {
            if !clone.is_cut_at(last) {
                continue;
            }
            last -= clone.end;
            let content_top = clone.top + clone.start;
            if clone.top > first + EPS {
                if last <= content_top + EPS {
                    last = clone.top;
                    break;
                }
                continue;
            }
            first = first.max(content_top);
            if last < first + 1.0 {
                let is_done = first + 1.0 >= clone.bottom - clone.end - EPS;
                last = if is_done { clone.bottom } else { first + 1.0 };
            }
        }
        Room { first, last }
    }

    pub(super) fn is_forced(&self, y: f32) -> bool {
        has_position(&self.forced, y)
    }

    /// Whether only the end border and padding of a box go to the next column. The pieces in
    /// this column then end with the content.
    pub(super) fn ends_content(&self, cut: f32) -> bool {
        has_position(&self.content_ends, cut)
    }

    /// Where the next column starts after a cut at `cut`: behind the margin it falls into.
    pub(super) fn after_margin(&self, cut: f32) -> f32 {
        let next = self
            .margins
            .partition_point(|&(start, _)| start <= cut + EPS);
        match next.checked_sub(1).map(|index| self.margins[index].1) {
            Some(end) if end > cut + EPS && !self.is_forced(cut) => end,
            _ => cut,
        }
    }

    fn is_glued(&self, cut: f32) -> bool {
        has_position(&self.glued, cut)
    }

    /// Height of `count` columns that share out the content from `start` to `end` with no regard
    /// for what cannot be cut. Columns that no forced break asks for go where they help the most.
    pub(super) fn even_height(&self, start: f32, end: f32, count: usize) -> f32 {
        let first = self.forced.partition_point(|&y| y <= start + EPS);
        let mut runs: Vec<(f32, u16)> = Vec::new();
        let mut from = start;
        for &forced in self.forced[first..].iter().take_while(|&&y| y <= end + EPS) {
            runs.push((forced - from, 1));
            from = forced;
        }
        runs.push((end - from, 1));
        let share = |&(size, columns): &(f32, u16)| size / f32::from(columns);
        for _ in runs.len()..count {
            let largest = runs.iter_mut().max_by(|a, b| share(a).total_cmp(&share(b)));
            let Some((_, columns)) = largest else { break };
            *columns += 1;
        }
        ceil_to_layout_unit(runs.iter().map(share).fold(0.0, f32::max))
    }

    /// How much taller `count` columns of `height` from `start` have to be for more to fit in one
    /// of them, or `None` when everything fits.
    pub(super) fn shortage(&self, mut start: f32, height: f32, count: usize) -> Option<f32> {
        let mut least: Option<f32> = None;
        // With edges that come back, the columns that are too many count as well.
        let columns = if self.clones.is_empty() {
            count
        } else {
            usize::MAX
        };
        for _ in 0..columns {
            let bottom = start - self.lead(start) + height;
            let end = self.room(start, height).last;
            if end >= self.end - EPS {
                break;
            }
            let cut = next_cut(self, start, height);
            let next = self.bottoms.partition_point(|&bottom| bottom <= end + EPS);
            if let Some(&next) = self.bottoms.get(next).filter(|_| !self.is_forced(cut)) {
                let more = next + self.trail(next) - bottom;
                least = Some(least.map_or(more, |least| least.min(more)));
            }
            let after = self.after_margin(cut.min(self.end));
            if after <= start {
                break;
            }
            start = after;
        }
        least
    }

    /// End of the last piece of content from `start` to `end`, also of content that is taller than
    /// the box around it.
    pub(super) fn last_bottom(&self, start: f32, end: f32) -> Option<f32> {
        let next = self.bottoms.partition_point(|&bottom| bottom <= end + EPS);
        let bottom = *self.bottoms.get(next.checked_sub(1)?)?;
        (bottom > start).then_some(bottom)
    }

    /// A forced break before a box at `top`. It comes right after the box before, so that the
    /// margin of the box is at the top of its column.
    fn force_before(&mut self, previous: Option<f32>, top: f32) {
        self.forced.push(previous.unwrap_or(top));
    }

    fn note_margin(&mut self, start: Option<f32>, end: f32) {
        if let Some(start) = start.filter(|&start| end > start + EPS) {
            self.margins.push((start, end));
        }
    }
}

fn has_position(sorted: &[f32], y: f32) -> bool {
    let next = sorted.partition_point(|&position| position < y - EPS);
    sorted
        .get(next)
        .is_some_and(|&position| position <= y + EPS)
}

/// How a box takes part in the margins between its siblings.
#[derive(PartialEq)]
enum FlowPlace {
    InFlow,
    /// In the flow, but drawn away from its place in it.
    Moved,
    OutOfFlow,
}

fn flow_place(boxes: &BoxTree, fragment: &Fragment) -> FlowPlace {
    let position = boxes
        .get(fragment.box_id)
        .map(|node| boxes.style_by_id(node.style_id).position);
    match position {
        _ if fragment.is_float() => FlowPlace::OutOfFlow,
        Some(PositionKind::Static) => FlowPlace::InFlow,
        Some(PositionKind::Relative | PositionKind::Sticky) => FlowPlace::Moved,
        _ => FlowPlace::OutOfFlow,
    }
}

fn is_scroll_container(overflow: OverflowMode) -> bool {
    matches!(
        overflow,
        OverflowMode::Hidden | OverflowMode::Scroll | OverflowMode::Auto
    )
}

fn is_monolithic(kind: BoxKind, style: &BoxStyle) -> bool {
    let is_atomic_inline = matches!(
        style.display,
        DisplayMode::InlineBlock
            | DisplayMode::InlineFlex
            | DisplayMode::InlineGrid
            | DisplayMode::InlineTable
    );
    kind == BoxKind::Replaced
        || is_atomic_inline
        || style.has_size_containment()
        || is_scroll_container(style.overflow_x)
        || is_scroll_container(style.overflow_y)
}

/// Sort one list of break positions and drop the ones within `EPS` of their neighbour.
fn sort_positions(values: &mut Vec<f32>, dedup: bool) {
    if values.len() < 2 {
        return;
    }
    let ordered = values
        .windows(2)
        .all(|pair| pair[0].total_cmp(&pair[1]) != Ordering::Greater);
    if !ordered {
        values.sort_unstable_by(f32::total_cmp);
    }
    if dedup {
        values.dedup_by(|a, b| (*a - *b).abs() < EPS);
    }
}

/// Sort pairs by their start, keeping equal starts in the order they came.
fn sort_by_start(values: &mut [(f32, f32)]) {
    if values.len() < 2 {
        return;
    }
    let ordered = values
        .windows(2)
        .all(|pair| pair[0].0.total_cmp(&pair[1].0) != Ordering::Greater);
    if !ordered {
        stable_by(values, &mut |a: &(f32, f32), b: &(f32, f32)| {
            a.0.total_cmp(&b.0)
        });
    }
}

pub(super) fn sort_breaks(breaks: &mut Breaks) {
    sort_positions(&mut breaks.cuts, true);
    sort_positions(&mut breaks.forced, true);
    sort_positions(&mut breaks.avoid_before, true);
    sort_positions(&mut breaks.glued, false);
    sort_positions(&mut breaks.content_ends, false);
    sort_positions(&mut breaks.bottoms, false);
    sort_by_start(&mut breaks.edges);
    sort_by_start(&mut breaks.margins);
    breaks.open_cuts = if breaks.cuts.is_empty() {
        Vec::new()
    } else {
        open_cuts(breaks)
    };
}

/// Where the rows of a table are, in order, with the space around them left out.
fn row_spans(
    boxes: &BoxTree,
    tree: &FragmentTree,
    id: FragmentId,
    top: f32,
    axis: BlockAxis,
    spans: &mut Vec<(f32, f32)>,
) {
    let Some(extent) = tree.get(id).map(|parent| axis.extent(parent.border_rect)) else {
        return;
    };
    for child in tree.children(id) {
        let Some(fragment) = tree.get(child) else {
            continue;
        };
        let child_top = top + axis.child_offset(extent, fragment.border_rect);
        match boxes.get(fragment.box_id).map(|node| node.kind) {
            Some(BoxKind::TableRow) => {
                spans.push((child_top, child_top + axis.extent(fragment.border_rect)));
            }
            Some(
                BoxKind::TableRowGroup | BoxKind::TableHeaderGroup | BoxKind::TableFooterGroup,
            ) => row_spans(boxes, tree, child, child_top, axis, spans),
            _ => {}
        }
    }
}

/// The space above the first row of a table stays with that row. The space between rows and after
/// the last one is dropped at a cut, like a margin. Returns the end of the last row.
fn note_row_spacing(
    boxes: &BoxTree,
    tree: &FragmentTree,
    id: FragmentId,
    (top, bottom): (f32, f32),
    axis: BlockAxis,
    breaks: &mut Breaks,
) -> Option<f32> {
    let mut spans = Vec::new();
    row_spans(boxes, tree, id, top, axis, &mut spans);
    sort_by_start(&mut spans);
    let (first, last) = (spans.first()?.0, spans.last()?.1);
    if first > top + EPS {
        breaks.edges.push((top, first));
        breaks.avoid_before.push(first);
    }
    for pair in spans.windows(2) {
        breaks.note_margin(Some(pair[0].1), pair[1].0);
    }
    breaks.note_margin(Some(last), bottom);
    Some(last)
}

/// Collect break opportunities in block flow coordinates relative to `origin_flow`.
pub(super) fn collect_breaks(
    boxes: &BoxTree,
    tree: &FragmentTree,
    children: &[FragmentId],
    axis: BlockAxis,
    origin_flow: f32,
    breaks: &mut Breaks,
) {
    let mut previous = None;
    for &child in children {
        let Some(fragment) = tree.get(child) else {
            continue;
        };
        let top = axis.flow(fragment.border_rect) - origin_flow;
        if starts_column(boxes, fragment.box_id) {
            breaks.force_before(previous, top);
        }
        visit_breaks(boxes, tree, child, top, axis, breaks, 0);
        match flow_place(boxes, fragment) {
            FlowPlace::InFlow => {
                breaks.note_margin(previous, top);
                previous = Some(top + axis.extent(fragment.border_rect));
            }
            FlowPlace::Moved => previous = None,
            FlowPlace::OutOfFlow => {}
        }
    }
}

/// Collect the spacing between the rows of a table, which does not continue in the next column.
/// Returns where the first row starts and the last one ends.
fn note_rows(
    boxes: &BoxTree,
    tree: &FragmentTree,
    table: FragmentId,
    top: f32,
    axis: BlockAxis,
    breaks: &mut Breaks,
) -> Option<(f32, f32)> {
    // Cells count too: one that spans rows also covers the spacing between them.
    let mut spans: Vec<(f32, f32)> = Vec::new();
    let mut stack = vec![(table, top)];
    while let Some((id, top)) = stack.pop() {
        let Some(extent) = tree.get(id).map(|f| axis.extent(f.border_rect)) else {
            continue;
        };
        for child in tree.children(id) {
            let Some(fragment) = tree.get(child) else {
                continue;
            };
            let Some(kind) = boxes.get(fragment.box_id).map(|node| node.kind) else {
                continue;
            };
            let is_group = matches!(
                kind,
                BoxKind::TableRowGroup | BoxKind::TableHeaderGroup | BoxKind::TableFooterGroup
            );
            if !is_group && !matches!(kind, BoxKind::TableRow | BoxKind::TableCell) {
                continue;
            }
            let child_top = top + axis.child_offset(extent, fragment.border_rect);
            let child_extent = axis.extent(fragment.border_rect);
            if !is_group && child_extent > EPS {
                spans.push((child_top, child_top + child_extent));
            }
            if kind != BoxKind::TableCell {
                stack.push((child, child_top));
            }
        }
    }
    sort_by_start(&mut spans);
    let &(first, mut last) = spans.first()?;
    for &(start, end) in &spans {
        breaks.note_margin(Some(last), start);
        last = last.max(end);
    }
    Some((first, last))
}

fn visit_breaks(
    boxes: &BoxTree,
    tree: &FragmentTree,
    id: FragmentId,
    top: f32,
    axis: BlockAxis,
    breaks: &mut Breaks,
    depth: usize,
) -> f32 {
    if crate::fc::stack_is_low() || depth >= MAX_SLICE_DEPTH {
        return tree
            .get(id)
            .map_or(top, |fragment| top + axis.extent(fragment.border_rect));
    }
    let Some(fragment) = tree.get(id) else {
        return top;
    };
    let height = axis.extent(fragment.border_rect);
    let bottom = top + height;
    if let FragmentPayload::Columns(index) = fragment.payload() {
        breaks.holds_columns = true;
        if tree
            .column_info(index)
            .is_some_and(|info| info.starts_next_column)
        {
            breaks.forced.push(top);
        }
    }
    breaks.end = breaks.end.max(bottom);
    if height > EPS {
        breaks.cuts.push(top);
        breaks.cuts.push(bottom);
        breaks.first_top = Some(breaks.first_top.map_or(top, |first| first.min(top)));
    }
    let node = boxes.get(fragment.box_id);
    let style = node.map(|n| boxes.style_by_id(n.style_id));
    let mode = style.map_or(WritingMode::HorizontalTb, |s| s.writing_mode);
    let dir = style.map_or(Direction::Ltr, |s| s.direction);
    let border = fragment.border(tree).to_logical(mode, dir);
    let padding = fragment.padding(tree).to_logical(mode, dir);
    let block_start_bp = border.block_start + padding.block_start;
    let block_end_bp = border.block_end + padding.block_end;
    if height > EPS {
        if block_start_bp > EPS {
            breaks.edges.push((top, top + block_start_bp));
        }
        let rows = node
            .filter(|node| node.kind == BoxKind::Table && mode.is_vertical() == axis.vertical)
            .and_then(|_| note_rows(boxes, tree, id, top, axis, breaks));
        if let Some((first, _)) = rows.filter(|&(first, _)| first > top + block_start_bp + EPS) {
            breaks.avoid.push((top, first));
            breaks.avoid_before.push(first);
        }
        let content_end = bottom - block_end_bp;
        if let Some((_, last)) = rows.filter(|&(_, last)| content_end > last + EPS) {
            // The spacing after the last row gives way when that makes room for the end edge.
            breaks.margins.push((last, content_end));
            breaks.margins.push((last + block_end_bp, bottom));
            if block_end_bp > EPS {
                breaks.edges.push((last, last + block_end_bp));
                breaks.content_ends.push(last);
            }
        } else if block_end_bp > EPS {
            breaks.edges.push((content_end, bottom));
            if block_start_bp + block_end_bp < height - EPS {
                breaks.content_ends.push(content_end);
            }
        }
        if block_start_bp + block_end_bp > height - EPS && tree.children(id).next().is_none() {
            breaks.avoid.push((top, bottom));
        }
        let comes_back = style.is_some_and(|style| style.clones_decoration());
        if comes_back && block_start_bp + block_end_bp > EPS {
            breaks.clones.push(ClonedEdges {
                top,
                bottom,
                start: block_start_bp,
                end: block_end_bp,
            });
        }
    }
    if fragment.is_float() {
        let margin = fragment.margin(tree).to_logical(mode, dir);
        let margin_bottom = bottom + margin.block_end;
        breaks.end = breaks.end.max(margin_bottom);
        let uncut = node
            .zip(style)
            .is_some_and(|(node, style)| is_monolithic(node.kind, style));
        if uncut && height > EPS {
            breaks
                .monolithic
                .push((top - margin.block_start, margin_bottom));
        }
    }
    let is_table = node.is_some_and(|n| n.kind == BoxKind::Table);
    let last_row_end = (is_table && height > EPS && block_end_bp <= EPS)
        .then(|| note_row_spacing(boxes, tree, id, (top, bottom), axis, breaks))
        .flatten();
    let mut is_uncut = false;
    if let Some(style) = style {
        if style.break_after().is_forced_in_columns() {
            breaks.forced.push(bottom);
        }
        if style.break_before() == BreakValue::Avoid {
            breaks.avoid_before.push(top);
            if height > EPS {
                breaks.avoid.push((top, bottom));
            }
        }
        if style.break_after() == BreakValue::Avoid {
            breaks.avoid_before.push(bottom);
        }
        let monolithic = node.is_some_and(|n| is_monolithic(n.kind, style)) && height > EPS;
        is_uncut = monolithic || style.break_inside() == BreakValue::Avoid;
        if monolithic {
            breaks.monolithic.push((top, bottom));
        } else if style.break_inside() == BreakValue::Avoid && height > EPS {
            breaks.avoid.push((top, bottom));
        }
    }
    let bottoms_before = breaks.bottoms.len();
    // Start of the first and end of the last piece of content.
    let mut content: Option<(f32, f32)> = None;
    let paragraphs_before = breaks.paragraphs.len();
    let mut tops = Vec::new();
    let mut lines_end = top;
    let kept = tree.lines_for(fragment);
    let layout = tree.evicted_layout(id).filter(|_| kept.is_empty());
    let shift = tree.evicted_shift(id).unwrap_or_default();
    let shift = if axis.vertical { shift.0 } else { shift.1 };
    let kept = kept.iter().map(|line| {
        let line_top = top + axis.child_offset(height, line.rect);
        (line_top, line_top + axis.extent(line.rect))
    });
    // Text without lines is cut where its lines were, as it would be with them.
    let recorded = layout.map_or(&[][..], |_| {
        tree.evicted_lines
            .get(&id)
            .map_or(&[][..], |lines| &lines[..])
    });
    let is_crosswise = mode.is_vertical() != axis.vertical;
    let recorded = recorded.iter().map(|line| {
        // These lines run along the columns, so no cut goes between two of them.
        if is_crosswise {
            return (top, bottom);
        }
        let (start, end) = (line.start + shift, line.end + shift);
        let reversed = axis.vertical && axis.reversed;
        let line_top = top + if reversed { height - end } else { start };
        (line_top, line_top + end - start)
    });
    for (line_top, line_bottom) in kept.chain(recorded) {
        if line_bottom - line_top > EPS {
            breaks.cuts.push(line_top);
            breaks.cuts.push(line_bottom);
            breaks.avoid.push((line_top, line_bottom));
            breaks.lines.push((line_top, line_bottom));
            tops.push(line_top);
            lines_end = line_bottom;
            breaks.bottoms.push(line_bottom);
            breaks.tallest = breaks.tallest.max(line_bottom - line_top);
            content = Some((content.map_or(line_top, |content| content.0), line_bottom));
        }
    }
    let holds_blocks = tops.is_empty()
        && node.is_some_and(|n| matches!(n.kind, BoxKind::Block | BoxKind::AnonymousBlock));
    if let Some(style) = style.filter(|_| tops.len() > 1) {
        let orphans = usize::from(style.orphans().max(1)).min(tops.len());
        let widows = usize::from(style.widows().max(1));
        if orphans > 1 || widows > 1 {
            breaks.paragraphs.push(Paragraph {
                tops,
                end: lines_end,
                orphans,
                widows,
            });
        }
    }
    let clips = fragment.clips_overflow();
    let mut deepest = bottom;
    let mut previous = holds_blocks.then_some(top + block_start_bp);
    let mut is_first = true;
    for child in tree.children(id) {
        let Some(child_fragment) = tree.get(child) else {
            continue;
        };
        let child_top = top + axis.child_offset(height, child_fragment.border_rect);
        let place = flow_place(boxes, child_fragment);
        // A break before the first child of a block comes before the block.
        let counts_for_parent = holds_blocks && is_first && place != FlowPlace::OutOfFlow;
        if !counts_for_parent && starts_column(boxes, child_fragment.box_id) {
            let end = previous.filter(|_| place != FlowPlace::OutOfFlow);
            breaks.force_before(end, child_top);
        }
        let child_bottom = visit_breaks(boxes, tree, child, child_top, axis, breaks, depth + 1);
        if !clips {
            deepest = deepest.max(child_bottom);
        }
        if holds_blocks
            && place != FlowPlace::OutOfFlow
            && axis.extent(child_fragment.border_rect) > EPS
        {
            let end = child_top + axis.extent(child_fragment.border_rect);
            content = Some((content.map_or(child_top, |content| content.0), end));
        }
        if place == FlowPlace::Moved {
            (previous, is_first) = (None, false);
        }
        if holds_blocks && place == FlowPlace::InFlow {
            // A box is not cut before its first child when it can move to the next column.
            if is_first && child_top > top + block_start_bp + EPS {
                breaks.avoid.push((top, child_top));
            }
            is_first = false;
            breaks.note_margin(previous, child_top);
            previous = Some(child_top + axis.extent(child_fragment.border_rect));
        }
    }
    let is_auto = style.is_some_and(|style| {
        let (size, min) = if axis.vertical {
            (style.width, style.min_width())
        } else {
            (style.height, style.min_height())
        };
        size.is_auto() && min.is_auto()
    });
    if is_auto && tree.children(id).next().is_some() {
        breaks.note_margin(previous, bottom - block_end_bp);
    }
    // Columns share out their own lines, for whatever height they get here.
    if matches!(fragment.payload(), FragmentPayload::Columns(_)) {
        breaks.paragraphs.truncate(paragraphs_before);
    }
    if deepest > bottom + EPS {
        breaks.overflow.0.insert(id, deepest);
    }
    let (content_top, content_end) = (top + block_start_bp, bottom - block_end_bp);
    if is_uncut {
        breaks.bottoms.truncate(bottoms_before);
        breaks.tallest = breaks.tallest.max(height);
    } else {
        breaks.tallest = breaks.tallest.max(block_start_bp).max(block_end_bp);
        if content.is_some_and(|content| block_start_bp > EPS && content.0 <= content_top + EPS) {
            breaks.glued.push(content_top);
            if node.is_some_and(|n| n.kind == BoxKind::TableCell) {
                // The row moves on as a whole instead.
                breaks.avoid_before.push(content_top);
            }
        }
        if content.is_some_and(|content| block_end_bp > EPS && content.1 >= content_end - EPS) {
            breaks.glued.push(content_end);
            breaks.avoid.push((content_end, bottom));
        }
    }
    if height > EPS {
        breaks.bottoms.push(last_row_end.unwrap_or(bottom));
    }
    deepest
}

fn is_avoided(breaks: &Breaks, y: f32) -> bool {
    has_position(&breaks.avoid_before, y)
}

/// Last allowed cut between `start` and `avoided`.
fn earlier_cut(breaks: &Breaks, start: f32, avoided: f32) -> Option<f32> {
    let index = breaks.open_cuts.partition_point(|&cut| cut < avoided - EPS);
    let cut = *breaks.open_cuts.get(index.checked_sub(1)?)?;
    (cut > start + EPS).then_some(cut)
}

/// The cuts that no box avoids and that are not inside of an unbreakable range.
fn open_cuts(breaks: &Breaks) -> Vec<f32> {
    let ranges = breaks.avoid.iter().chain(&breaks.monolithic);
    let mut ranges: Vec<(f32, f32)> = ranges.chain(&breaks.edges).copied().collect();
    sort_by_start(&mut ranges);
    let mut ranges = ranges.into_iter().peekable();
    let mut covered_to = f32::NEG_INFINITY;
    let is_open = |cut: &f32| {
        while let Some((_, end)) = ranges.next_if(|range| range.0 < cut - EPS) {
            covered_to = covered_to.max(end);
        }
        covered_to <= cut + EPS && !is_avoided(breaks, *cut)
    };
    breaks.cuts.iter().copied().filter(is_open).collect()
}

/// The nearest end of a column from `start`. It is always further, also where positions are so
/// large that a pixel more is the same number.
fn least_cut(start: f32) -> f32 {
    (start + EPS).max(start.next_up())
}

/// Break position for a column of `height` that gets further than `start`.
pub(super) fn next_cut(breaks: &Breaks, start: f32, height: f32) -> f32 {
    choose_cut(breaks, start, height).max(least_cut(start))
}

/// Break position for a column of `height`: the column bottom, moved before any
/// break-inside:avoid box that straddles it, or split when the box starts the column.
fn choose_cut(breaks: &Breaks, start: f32, height: f32) -> f32 {
    let end = breaks.end;
    if start >= end - EPS {
        return end;
    }
    let Room {
        first,
        last: bottom,
    } = breaks.room(start, height);
    if let Some(forced) = breaks
        .forced
        .iter()
        .copied()
        .filter(|&y| y > start + EPS && y <= bottom + EPS)
        .min_by(f32::total_cmp)
    {
        return forced.min(end);
    }
    if bottom >= end - EPS {
        return end;
    }
    let uncut = breaks
        .monolithic
        .iter()
        .find(|&&(a, b)| a <= first + EPS && b > bottom + EPS);
    // The line around an uncut box can end below it.
    let line = breaks
        .lines
        .iter()
        .find(|&&(a, b)| (a - first).abs() <= EPS && b > bottom + EPS);
    let ends = uncut.into_iter().chain(line).map(|&(_, b)| b);
    if let Some(tall) = ends.max_by(f32::total_cmp) {
        return tall.min(end);
    }
    let mut before = bottom;
    for &(a, b) in &breaks.edges {
        if a < before - EPS && b > before + EPS {
            if a <= first + EPS {
                before = before.max(b.min(end));
            } else {
                before = before.min(a);
            }
        }
    }
    for &(a, b) in breaks.avoid.iter().chain(breaks.monolithic.iter()) {
        if a < before - EPS && b > before + EPS && a > first + EPS {
            before = before.min(a);
        }
    }
    for paragraph in &breaks.paragraphs {
        if paragraph.is_cut_at(before) {
            let top = paragraph.tops[0];
            match paragraph.cut(start, before) {
                Some(cut) => before = cut,
                None if top > first + EPS => before = top,
                None => {}
            }
        }
    }
    if is_avoided(breaks, before) {
        if let Some(cut) = earlier_cut(breaks, start, before) {
            before = cut;
        }
    }
    before.min(end)
}

/// Columns a column height needs when no break-inside:avoid box is split.
pub(super) fn columns_needed_strict(breaks: &Breaks, height: f32) -> usize {
    if breaks.end <= EPS {
        return 0;
    }
    let Some((_, count)) = fill_strict(breaks, 0.0, height, usize::MAX) else {
        return usize::MAX;
    };
    let ends_forced = breaks.forced.iter().any(|&f| (f - breaks.end).abs() <= EPS);
    count + usize::from(ends_forced)
}

/// Fill up to `max_columns` columns of `height` from `start`. Returns where the last one ends and
/// how many were used, or `None` when a box that may not be split does not fit.
pub(super) fn fill_strict(
    breaks: &Breaks,
    mut start: f32,
    height: f32,
    max_columns: usize,
) -> Option<(f32, usize)> {
    let mut count = 0usize;
    while start < breaks.end - EPS && count < max_columns {
        let Room {
            first,
            last: bottom,
        } = breaks.room(start, height);
        let mut cut = if let Some(forced) = breaks
            .forced
            .iter()
            .copied()
            .filter(|&f| f > start + EPS && f <= bottom + EPS)
            .min_by(f32::total_cmp)
        {
            forced
        } else if bottom >= breaks.end - EPS {
            breaks.end
        } else {
            let mut candidate = bottom;
            if let Some(&(a, _)) = breaks
                .edges
                .iter()
                .filter(|&&(a, b)| a < candidate - EPS && b > candidate + EPS)
                .min_by(|x, y| x.0.total_cmp(&y.0))
            {
                if a <= first + EPS {
                    return None;
                }
                candidate = candidate.min(a);
            }
            if let Some(&(a, _)) = breaks
                .avoid
                .iter()
                .chain(breaks.monolithic.iter())
                .filter(|&&(a, b)| a < candidate - EPS && b > candidate + EPS)
                .min_by(|x, y| x.0.total_cmp(&y.0))
            {
                if a <= first + EPS {
                    return None;
                }
                candidate = candidate.min(a);
            }
            for paragraph in &breaks.paragraphs {
                candidate = match paragraph.cut(start, candidate) {
                    _ if !paragraph.is_cut_at(candidate) => candidate,
                    Some(cut) => cut,
                    None if paragraph.tops[0] > first + EPS => paragraph.tops[0],
                    None => return None,
                };
            }
            if is_avoided(breaks, candidate) {
                match earlier_cut(breaks, start, candidate) {
                    Some(earlier) => candidate = earlier,
                    None => return None,
                }
            }
            if candidate < breaks.end - EPS
                && breaks.first_top.is_some_and(|top| candidate <= top + EPS)
            {
                return None;
            }
            if breaks.is_glued(candidate) {
                return None;
            }
            candidate
        };
        cut = breaks.after_margin(cut.max(least_cut(start)).min(breaks.end));
        start = cut;
        count += 1;
    }
    Some((start, count))
}

fn slice_edges(
    edges: PhysicalEdges,
    mode: WritingMode,
    dir: Direction,
    keep_start: bool,
    keep_end: bool,
) -> PhysicalEdges {
    let mut logical = edges.to_logical(mode, dir);
    if !keep_start {
        logical.block_start = 0.0;
    }
    if !keep_end {
        logical.block_end = 0.0;
    }
    logical.to_physical(mode, dir)
}

fn axis_offset(axis: BlockAxis, delta: f32) -> (f32, f32) {
    if axis.vertical {
        (delta, 0.0)
    } else {
        (0.0, delta)
    }
}

fn line_payload(start: u32, len: u32) -> FragmentPayload {
    if len == 0 {
        return FragmentPayload::None;
    }
    FragmentPayload::LineRange { start, len }
}

/// Count the lines above the cut, or `None` if they are not a prefix.
fn split_line_index(
    lines: &[LineBox],
    old_extent: f32,
    cut_local: f32,
    axis: BlockAxis,
) -> Option<usize> {
    let mut top = 0usize;
    let mut seen_bottom = false;
    for (index, line) in lines.iter().enumerate() {
        let line_top = axis.child_offset(old_extent, line.rect);
        let line_bottom = line_top + axis.extent(line.rect);
        if line_bottom <= cut_local + EPS {
            if seen_bottom {
                return None;
            }
            top = index + 1;
        } else {
            seen_bottom = true;
        }
    }
    Some(top)
}

fn push_lines(
    tree: &mut FragmentTree,
    lines: &[LineBox],
    delta: f32,
    axis: BlockAxis,
) -> FragmentPayload {
    if lines.is_empty() {
        return FragmentPayload::None;
    }
    let (dx, dy) = axis_offset(axis, delta);
    let mut copied_lines = Vec::with_capacity(lines.len());
    for line in lines {
        let (item_start, item_len) = tree.copy_line_items_shifted(line, dx, dy);
        let mut copied = *line;
        copied.rect.x += dx;
        copied.rect.y += dy;
        copied.item_start = item_start;
        copied.item_len = item_len;
        copied_lines.push(copied);
    }
    let (start, len) = tree.push_lines(copied_lines);
    FragmentPayload::LineRange { start, len }
}

pub(super) fn count_splits(
    tree: &FragmentTree,
    overflow: &Overflow,
    frag_id: FragmentId,
    frag_flow: f32,
    cut_flow: f32,
    axis: BlockAxis,
) -> usize {
    count_splits_at(tree, overflow, frag_id, frag_flow, cut_flow, axis, 0)
}

fn count_splits_at(
    tree: &FragmentTree,
    overflow: &Overflow,
    frag_id: FragmentId,
    frag_flow: f32,
    cut_flow: f32,
    axis: BlockAxis,
    depth: usize,
) -> usize {
    if crate::fc::stack_is_low() || depth >= MAX_SLICE_DEPTH {
        return 0;
    }
    let Some(fragment) = tree.get(frag_id) else {
        return 0;
    };
    let cut_local = cut_flow - frag_flow;
    let old_extent = axis.extent(fragment.border_rect);
    if cut_local <= EPS {
        return 0;
    }
    let mut count = 1;
    for child_id in tree.children(frag_id) {
        let Some(child) = tree.get(child_id) else {
            continue;
        };
        let child_top = frag_flow + axis.child_offset(old_extent, child.border_rect);
        let child_bottom = overflow.bottom_of(child_id, child_top + axis.extent(child.border_rect));
        if child_bottom <= cut_flow + EPS || child_top >= cut_flow - EPS {
            continue;
        }
        count += count_splits_at(
            tree,
            overflow,
            child_id,
            child_top,
            cut_flow,
            axis,
            depth + 1,
        );
    }
    count
}

/// Where a column ends: the flow position its content is cut at and the end of its box, which a
/// break before the end leaves empty.
#[derive(Clone, Copy)]
pub(super) struct ColumnCut {
    pub(super) flow: f32,
    pub(super) end: f32,
    pub(super) forced: bool,
    /// Block size of the edges that come back at the start of the next column.
    pub(super) lead: f32,
}

/// End a box with its column when only a margin or a table's spacing at its end runs past it.
pub(super) fn end_with_column(
    boxes: &BoxTree,
    tree: &mut FragmentTree,
    id: FragmentId,
    top: f32,
    cut: ColumnCut,
    axis: BlockAxis,
) {
    end_with_column_at(boxes, tree, id, top, cut, axis, 0);
}

fn end_with_column_at(
    boxes: &BoxTree,
    tree: &mut FragmentTree,
    id: FragmentId,
    top: f32,
    cut: ColumnCut,
    axis: BlockAxis,
    depth: usize,
) {
    if crate::fc::stack_is_low() || depth >= MAX_SLICE_DEPTH {
        return;
    }
    let Some(fragment) = tree.get(id).copied() else {
        return;
    };
    let extent = axis.extent(fragment.border_rect);
    let bottom = top + extent;
    let runs_past = bottom > cut.end + EPS && bottom <= cut.flow + EPS && top < cut.end - EPS;
    if !runs_past
        || flow_place(boxes, &fragment) == FlowPlace::OutOfFlow
        || !tree.lines_for(&fragment).is_empty()
    {
        return;
    }
    let Some(node) = boxes.get(fragment.box_id) else {
        return;
    };
    let style = boxes.style_by_id(node.style_id);
    let is_auto = if axis.vertical {
        style.width.is_auto() && style.min_width().is_auto()
    } else {
        style.height.is_auto() && style.min_height().is_auto()
    };
    let can_end = match node.kind {
        BoxKind::Table => true,
        BoxKind::Block | BoxKind::AnonymousBlock | BoxKind::AnonymousTableWrapper => is_auto,
        _ => false,
    };
    if !can_end {
        return;
    }
    let children: Vec<FragmentId> = tree.children(id).collect();
    let shorter = cut.end - top;
    for child in children {
        let Some(rect) = tree.get(child).map(|child| child.border_rect) else {
            continue;
        };
        let child_top = top + axis.child_offset(extent, rect);
        end_with_column_at(boxes, tree, child, child_top, cut, axis, depth + 1);
        // Positions count from the left edge, which moves with lines from right to left.
        if let Some(child) = tree
            .get_mut(child)
            .filter(|_| axis.vertical && axis.reversed)
        {
            child.border_rect.x += shorter - extent;
        }
    }
    if let Some(fragment) = tree.get_mut(id) {
        let rect = &mut fragment.border_rect;
        if axis.vertical {
            if axis.reversed {
                rect.x += extent - shorter;
            }
            rect.width = shorter;
        } else {
            rect.height = shorter;
        }
    }
}

/// Whether the box holds content that starts at or after a forced break at `cut`.
pub(super) fn continues_after(
    tree: &FragmentTree,
    id: FragmentId,
    top: f32,
    cut: f32,
    axis: BlockAxis,
) -> bool {
    let mut stack = vec![(id, top)];
    while let Some((id, top)) = stack.pop() {
        let Some(extent) = tree.get(id).map(|f| axis.extent(f.border_rect)) else {
            continue;
        };
        for child in tree.children(id) {
            let Some(rect) = tree.get(child).map(|child| child.border_rect) else {
                continue;
            };
            let child_top = top + axis.child_offset(extent, rect);
            if child_top >= cut - EPS {
                return true;
            }
            if child_top + axis.extent(rect) >= cut - EPS {
                stack.push((child, child_top));
            }
        }
    }
    false
}

/// The inline position where the first column of a multi-column box starts, in its border box,
/// and whether the columns run towards smaller positions.
pub(super) fn content_edge(
    border_rect: PhysicalRect,
    border: PhysicalEdges,
    padding: PhysicalEdges,
    axis: BlockAxis,
    dir: Direction,
    mode: WritingMode,
) -> (f32, bool) {
    let reversed = dir == Direction::Rtl || mode == WritingMode::SidewaysLr;
    let edge = match (axis.vertical, reversed) {
        (false, false) => border.left + padding.left,
        (false, true) => border_rect.width - border.right - padding.right,
        (true, false) => border.top + padding.top,
        (true, true) => border_rect.height - border.bottom - padding.bottom,
    };
    (edge, reversed)
}

/// The columns that one piece of a cut multi-column box has content in.
fn columns_of_piece(
    tree: &FragmentTree,
    index: u32,
    children: &[FragmentId],
    (edge, reversed): (f32, bool),
    vertical: bool,
) -> Option<ColumnInfo> {
    let info = *tree.column_info(index)?;
    let step = info.width + info.gap;
    if step <= 0.0 {
        return None;
    }
    let mut used = 1u32;
    for &child in children {
        let Some(rect) = tree.get(child).map(|child| child.border_rect) else {
            continue;
        };
        let (start, size) = if vertical {
            (rect.y, rect.height)
        } else {
            (rect.x, rect.width)
        };
        let offset = if reversed {
            edge - start - size
        } else {
            start - edge
        };
        used = used.max(((offset + EPS) / step).max(0.0) as u32 + 1);
    }
    Some(ColumnInfo {
        used_columns: used.min(info.used_columns),
        starts_next_column: false,
        ..info
    })
}

/// A new fragment at `rect` for the rest of a cut box. The block-end edges move there, and `id`
/// keeps those at the block start.
pub(super) fn continue_box(
    boxes: &BoxTree,
    tree: &mut FragmentTree,
    id: FragmentId,
    rect: PhysicalRect,
) -> Option<FragmentId> {
    let fragment = *tree.get(id)?;
    let style = boxes
        .get(fragment.box_id)
        .map(|node| boxes.style_by_id(node.style_id));
    let mode = style.map_or(WritingMode::HorizontalTb, |s| s.writing_mode);
    let dir = style.map_or(Direction::Ltr, |s| s.direction);
    let clone = style.is_some_and(|s| s.clones_decoration());
    let keep = |keep_start: bool, keep_end: bool| {
        if clone {
            (true, true)
        } else {
            (keep_start, keep_end)
        }
    };
    let padding = fragment.padding(tree);
    let border = fragment.border(tree);
    let margin = fragment.margin(tree);
    let (next_start, next_end) = keep(false, true);
    let init = FragmentInit::new(fragment.box_id, fragment.node_id, rect)
        .padding(slice_edges(padding, mode, dir, next_start, next_end))
        .border(slice_edges(border, mode, dir, next_start, next_end))
        .margin(slice_edges(margin, mode, dir, next_start, next_end))
        .baselines(fragment.first_baseline(), fragment.last_baseline())
        .z_index(fragment.z_index(tree))
        .stacking_context(fragment.is_stacking_context())
        .positioned(fragment.is_positioned())
        .float(fragment.is_float())
        .clips_overflow(fragment.clips_overflow())
        .fixed_position(fragment.is_fixed_position())
        .inline_level(fragment.is_inline_level());
    let fixed_cb = tree.fixed_cb(id);
    let next = tree.alloc_fragment(init);
    tree.set_visibility_hidden(next, fragment.visibility_hidden());
    tree.set_pointer_events_none(next, fragment.pointer_events_none());
    tree.set_offset_root(next, fragment.offset_root());
    tree.set_fixed_cb(next, fixed_cb);
    tree.set_is_body(next, fragment.is_body());
    tree.set_table_part(next, fragment.is_table_part());
    if let Some(transform) = tree.transform(id) {
        let origin = tree.transform_origin_pct(id);
        tree.set_transform(next, Some(transform), origin);
    }
    if let Some(perspective) = tree.perspective_transform(id) {
        tree.set_perspective_transform(next, Some(perspective.matrix), perspective.origin_pct);
    }
    tree.order_continuation(id, next);
    let (first_start, first_end) = keep(true, false);
    tree.set_padding(id, slice_edges(padding, mode, dir, first_start, first_end));
    tree.set_border(id, slice_edges(border, mode, dir, first_start, first_end));
    tree.set_margin(id, slice_edges(margin, mode, dir, first_start, first_end));
    Some(next)
}

/// Take the baselines of a piece from the lines or the boxes that are left in it.
fn update_piece_baselines(
    tree: &mut FragmentTree,
    id: FragmentId,
    mode: WritingMode,
    axis: BlockAxis,
) {
    let Some(piece) = tree.get(id).copied() else {
        return;
    };
    let extent = axis.extent(piece.border_rect);
    let of_line = |line: &LineBox| {
        let size = axis.extent(line.rect);
        let baseline = if mode.block_start_is_over() {
            line.baseline
        } else {
            size - line.baseline
        };
        axis.child_offset(extent, line.rect) + baseline
    };
    let lines = tree.lines_for(&piece);
    let of_lines = lines.first().map(of_line).zip(lines.last().map(of_line));
    let offset = |child: FragmentId| {
        let child = tree.get(child).filter(|child| !child.is_float())?;
        Some((child, axis.child_offset(extent, child.border_rect)))
    };
    let (mut first, mut last) = (None, None);
    if of_lines.is_none() {
        for (child, at) in tree.children(id).filter_map(offset) {
            first = first.or(child.first_baseline().map(|baseline| at + baseline));
            last = child.last_baseline().map(|baseline| at + baseline).or(last);
        }
    }
    let baselines = of_lines.or(first.zip(last));
    if let Some(piece) = tree.get_mut(id) {
        piece.set_first_baseline(baselines.map(|(first, _)| first));
        piece.set_last_baseline(baselines.map(|(_, last)| last));
    }
}

/// Take the baselines of both pieces of a text without lines from where its lines were. Only the
/// first piece of it knows that, so the others keep how far they are from there.
fn cut_evicted_baselines(
    tree: &mut FragmentTree,
    made: &mut Cuts,
    (top, bottom): (FragmentId, FragmentId),
    cut: f32,
    rest_at: f32,
) {
    let own_shift = tree.evicted_shift(top).unwrap_or_default().1;
    let (strip, shift) = *made.strips.get(&top).unwrap_or(&(top, own_shift));
    made.strips.insert(bottom, (strip, shift - rest_at));
    let Some(lines) = tree.evicted_lines.get(&strip) else {
        return;
    };
    let from = lines.partition_point(|line| line.start + shift < -EPS);
    let to = lines.partition_point(|line| line.end + shift <= cut + EPS);
    let ends = |range: std::ops::Range<usize>, shift: f32| {
        let lines = lines.get(range)?;
        let (first, last) = (lines.first()?, lines.last()?);
        Some((first.baseline + shift, last.baseline + shift))
    };
    let of_top = ends(from..to, shift);
    let of_bottom = ends(to..lines.len(), shift - rest_at);
    for (id, baselines) in [(top, of_top), (bottom, of_bottom)] {
        if let Some(piece) = tree.get_mut(id) {
            piece.set_first_baseline(baselines.map(|(first, _)| first));
            piece.set_last_baseline(baselines.map(|(_, last)| last));
        }
    }
}

/// Split `frag_id` where its column ends, returning the continuation fragment.
pub(super) fn split_fragment(
    boxes: &BoxTree,
    tree: &mut FragmentTree,
    (overflow, made): (&mut Overflow, &mut Cuts),
    frag_id: FragmentId,
    frag_flow: f32,
    cut: ColumnCut,
    axis: BlockAxis,
) -> Option<FragmentId> {
    split_fragment_at(
        boxes,
        tree,
        (overflow, made),
        frag_id,
        frag_flow,
        cut,
        axis,
        0,
    )
}

fn split_fragment_at(
    boxes: &BoxTree,
    tree: &mut FragmentTree,
    (overflow, made): (&mut Overflow, &mut Cuts),
    frag_id: FragmentId,
    frag_flow: f32,
    cut: ColumnCut,
    axis: BlockAxis,
    depth: usize,
) -> Option<FragmentId> {
    if crate::fc::stack_is_low() || depth >= MAX_SLICE_DEPTH {
        return None;
    }
    let cut_flow = cut.flow;
    let fragment = *tree.get(frag_id)?;
    let cut_local = cut_flow - frag_flow;
    let old_extent = axis.extent(fragment.border_rect);
    if cut_local <= EPS {
        return None;
    }
    let evicted = match fragment.payload() {
        FragmentPayload::EvictedInline { line_count } => Some(line_count),
        _ => None,
    };
    let node = boxes.get(fragment.box_id);
    let style = node.map(|n| boxes.style_by_id(n.style_id));
    let mode = style.map_or(WritingMode::HorizontalTb, |s| s.writing_mode);
    let dir = style.map_or(Direction::Ltr, |s| s.direction);
    let padding = fragment.padding(tree);
    let border = fragment.border(tree);
    let logical_padding = padding.to_logical(mode, dir);
    let logical_border = border.to_logical(mode, dir);
    let start_edge = logical_padding.block_start + logical_border.block_start;
    let end_edge = logical_padding.block_end + logical_border.block_end;
    let comes_back =
        cut_local < old_extent - EPS && style.is_some_and(|style| style.clones_decoration());
    let (cloned_start, cloned_end) = if comes_back {
        (start_edge, end_edge)
    } else {
        (0.0, 0.0)
    };
    // Where the box goes on, with the edges that come back before its content.
    let rest_at = cut_local - cut.lead;
    let inner_cut = ColumnCut {
        end: cut.end - cloned_end,
        lead: (cut.lead - cloned_start).max(0.0),
        ..cut
    };
    let line_range = match fragment.payload() {
        FragmentPayload::LineRange { start, len } if start.checked_add(len).is_some() => {
            Some((start, len))
        }
        _ => None,
    };
    let whole = PhysicalRect {
        x: 0.0,
        y: 0.0,
        ..fragment.border_rect
    };
    let (ink, scroll) = (fragment.ink_overflow(tree), fragment.scroll_overflow(tree));
    let had_overflow = ink != whole || scroll != fragment.border_size();
    let old_overflow = Extents::of_text(ink, scroll);
    let source_lines = tree.lines_for(&fragment);
    let split = match line_range {
        Some((_, len)) if len as usize == source_lines.len() => {
            split_line_index(source_lines, old_extent, cut_local, axis)
        }
        _ => None,
    };
    let reuse = line_range
        .zip(split)
        .filter(|_| made.fresh.contains(&frag_id))
        .map(|((start, len), top_count)| (start, len, top_count));
    let mut top_lines = Vec::new();
    let mut bottom_lines = Vec::new();
    if reuse.is_none() {
        for line in source_lines {
            let line = *line;
            let line_top = axis.child_offset(old_extent, line.rect);
            let line_bottom = line_top + axis.extent(line.rect);
            if line_bottom <= cut_local + EPS {
                top_lines.push(line);
            } else {
                bottom_lines.push(line);
            }
        }
    }
    let children: Vec<FragmentId> = tree.children(frag_id).collect();
    let mut top_children = Vec::new();
    let mut bottom_children = Vec::new();
    for child_id in children {
        let Some(child) = tree.get(child_id) else {
            continue;
        };
        let child_top = frag_flow + axis.child_offset(old_extent, child.border_rect);
        let child_bottom = overflow.bottom_of(child_id, child_top + axis.extent(child.border_rect));
        let at_break = cut.forced
            && (child_top >= cut_flow - EPS
                || continues_after(tree, child_id, child_top, cut_flow, axis));
        if child_bottom <= cut_flow + EPS && !at_break {
            end_with_column_at(boxes, tree, child_id, child_top, inner_cut, axis, depth + 1);
            top_children.push(child_id);
        } else if child_top >= cut_flow - EPS {
            if let Some(child) = tree.get_mut(child_id) {
                axis.shift_continuation(&mut child.border_rect, rest_at);
            }
            bottom_children.push(child_id);
        } else {
            top_children.push(child_id);
            if let Some(continuation) = split_fragment_at(
                boxes,
                tree,
                (overflow, made),
                child_id,
                child_top,
                inner_cut,
                axis,
                depth + 1,
            ) {
                if let Some(child) = tree.get_mut(continuation) {
                    axis.shift_continuation(&mut child.border_rect, rest_at);
                }
                bottom_children.push(continuation);
            }
        }
    }
    // A box that goes on in the next column fills this one down to its end.
    let goes_on = cut_local < old_extent - EPS
        || (cut.forced && cut_local <= old_extent + EPS && !bottom_children.is_empty());
    let own_extent = style.and_then(|s| {
        let (height, min, max) = if axis.vertical {
            (s.width, s.min_width(), s.max_width())
        } else {
            (s.height, s.min_height(), s.max_height())
        };
        if height.is_auto() || height.has_percentage() {
            return None;
        }
        let lo = min.resolve(None).unwrap_or(0.0);
        let hi = max.resolve(None).unwrap_or(f32::INFINITY);
        let value = height.resolve(None)?.clamp(lo, hi.max(lo)).max(0.0);
        Some(if s.box_sizing == BoxSizing::BorderBox {
            value
        } else {
            value + start_edge + end_edge
        })
    });
    let filled = (cut.end - frag_flow).max(0.0);
    let (top_extent, bottom_extent) = match (own_extent, goes_on) {
        (None, false) => (old_extent, 0.0),
        (None, true) => (filled, old_extent - rest_at),
        (Some(own), true) => {
            let own = own.min(old_extent);
            let rest = (own + cloned_end - filled).max(cloned_end) + cloned_start;
            (filled.min(own), rest)
        }
        (Some(own), false) => (own.min(old_extent), 0.0),
    };
    let bottom_extent = bottom_extent.max(0.0);
    let bottom_rect = if axis.vertical {
        if axis.reversed {
            PhysicalRect {
                x: fragment.border_rect.x,
                y: fragment.border_rect.y,
                width: bottom_extent,
                height: fragment.border_rect.height,
            }
        } else {
            PhysicalRect {
                x: fragment.border_rect.x + rest_at,
                y: fragment.border_rect.y,
                width: bottom_extent,
                height: fragment.border_rect.height,
            }
        }
    } else {
        PhysicalRect {
            x: fragment.border_rect.x,
            y: fragment.border_rect.y + rest_at,
            width: fragment.border_rect.width,
            height: bottom_extent,
        }
    };
    let bottom_id = continue_box(boxes, tree, frag_id, bottom_rect)?;
    let made_cut = Cut {
        rest: bottom_id,
        at: cut_local,
        lead: cut.lead,
        old_extent,
        first_extent: top_extent,
    };
    made.cuts.insert(frag_id, made_cut);
    if let Some(&deepest) = overflow.0.get(&frag_id) {
        overflow.0.insert(bottom_id, deepest);
    }
    // Positions count from the left edge. With lines from right to left, that edge moves in the
    // first piece and stays where it was in the second one.
    let (top_shift, bottom_shift) = if axis.vertical && axis.reversed {
        (top_extent - old_extent, 0.0)
    } else {
        (0.0, -rest_at)
    };
    if top_shift != 0.0 {
        for &child in &top_children {
            if let Some(child) = tree.get_mut(child) {
                child.border_rect.x += top_shift;
            }
        }
    }
    let (mut top_payload, mut bottom_payload) = match evicted {
        Some(line_count) => (
            FragmentPayload::EvictedInline { line_count },
            FragmentPayload::EvictedInline { line_count },
        ),
        None => match reuse {
            Some((start, len, top_count)) => {
                let top_len = top_count as u32;
                let bottom_len = len - top_len;
                let bottom_start = start + top_len;
                let (top_dx, top_dy) = axis_offset(axis, top_shift);
                let (bottom_dx, bottom_dy) = axis_offset(axis, bottom_shift);
                if top_shift != 0.0 {
                    tree.shift_line_range(start, top_len, top_dx, top_dy);
                }
                if bottom_shift != 0.0 {
                    tree.shift_line_range(bottom_start, bottom_len, bottom_dx, bottom_dy);
                }
                (
                    line_payload(start, top_len),
                    line_payload(bottom_start, bottom_len),
                )
            }
            None => (
                push_lines(tree, &top_lines, top_shift, axis),
                push_lines(tree, &bottom_lines, bottom_shift, axis),
            ),
        },
    };
    let no_lines = reuse.map_or(
        top_lines.is_empty() && bottom_lines.is_empty(),
        |(_, len, _)| len == 0,
    );
    if let FragmentPayload::Columns(index) = fragment.payload() {
        if no_lines {
            let start = content_edge(fragment.border_rect, border, padding, axis, dir, mode);
            let mut payload = |children: &[FragmentId]| {
                let info = columns_of_piece(tree, index, children, start, axis.vertical);
                info.map_or(FragmentPayload::Columns(index), |info| {
                    FragmentPayload::Columns(tree.push_column_info(info))
                })
            };
            top_payload = payload(&top_children);
            bottom_payload = payload(&bottom_children);
        }
    }
    if let Some(top) = tree.get_mut(frag_id) {
        top.mark_sliced();
        if axis.vertical {
            if axis.reversed {
                top.border_rect.x += old_extent - top_extent;
            }
            top.border_rect.width = top_extent;
        } else {
            top.border_rect.height = top_extent;
        }
    }
    tree.set_payload_above(frag_id, top_payload);
    tree.set_payload_above(bottom_id, bottom_payload);
    if matches!(bottom_payload, FragmentPayload::LineRange { .. }) {
        made.fresh.insert(bottom_id);
    }
    if let FragmentPayload::LineRange { start, len } = bottom_payload {
        tree.register_inline_extras_in_lines(start, len, bottom_id);
    }
    tree.set_children(frag_id, &top_children);
    tree.set_children(bottom_id, &bottom_children);
    if had_overflow {
        let (reverse_x, reverse_y) = (reversed_x(mode, dir), reversed_y(mode, dir));
        for id in [frag_id, bottom_id] {
            let Some(rect) = tree.get(id).map(|piece| piece.border_rect) else {
                continue;
            };
            let whole = PhysicalRect {
                x: 0.0,
                y: 0.0,
                ..rect
            };
            let extents = if no_lines && evicted.is_none() {
                Extents::of_children(tree, id, whole, (reverse_x, reverse_y))
            } else {
                let is_first = id == frag_id;
                let cut = if is_first {
                    (0.0, cut_local)
                } else {
                    (rest_at, f32::INFINITY)
                };
                old_overflow.cut(cut, old_extent, whole, axis)
            };
            tree.set_ink_overflow(id, extents.ink);
            tree.set_scroll_overflow(id, extents.scroll_size(whole));
        }
    }
    if fragment.last_baseline().is_some() {
        if evicted.is_none() {
            update_piece_baselines(tree, frag_id, mode, axis);
            update_piece_baselines(tree, bottom_id, mode, axis);
        } else if !axis.vertical && !mode.is_vertical() {
            cut_evicted_baselines(tree, made, (frag_id, bottom_id), cut_local, rest_at);
        }
    }
    Some(bottom_id)
}
