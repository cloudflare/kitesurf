// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use std::borrow::Cow;

use crate::box_tree::BoxKind;
use crate::fc::grid::shared_baselines::inline_baseline_group;
use crate::fc::grid::{
    add, apply_auto_fit_collapse, area_extent, auto_count, auto_margins, auto_repeat_iterations,
    auto_tracks, axis_line_names, axis_max, axis_min, axis_value, clamp, collapsed_auto_fit,
    content_align_offset, content_size, covered, effective_safe, expanded_tracks,
    fit_content_inline, is_flexible, item_row_tracks, logical, logical_margins, offsets, place,
    positions_aligned, relative_offset, resolve_axis, resolve_non_pct, row_span_basis,
    rows_are_fixed, run_starts, size_tracks, span_size, track_pct, tracks_from_defs,
    tracks_of_runs, Axis, Contribution, Item, ItemSet, OptMargins, Placement, Sizing, Track,
    MAX_TRACKS,
};
use crate::geometry::{Direction, LogicalEdges, PhysicalEdges, PhysicalRect, WritingMode};
use crate::style_extract::{
    AlignValue, BoxStyle, GridTrackList, LengthPct, LengthPctAuto, OverflowMode, PositionKind,
    TrackSize,
};
use crate::BoxId;

#[derive(Debug)]
pub(super) enum Refusal {
    Direction,
    Position,
    Multicol,
    Subgrid,
    ContainerRatio,
    ContainerLimits,
    ItemPosition,
    ItemDirection,
    ItemSize,
    AspectRatio,
    Replaced,
    TableItem,
    Baseline,
    Missing,
    Overflow,
}

#[derive(Clone, Copy)]
pub(super) struct ItemSize {
    pub inline: f32,
    pub block: f32,
    pub first: f32,
    pub last: f32,
}
pub(super) trait ItemSizes {
    fn style(&self, item: usize) -> &BoxStyle;
    fn kind(&self, item: usize) -> BoxKind;
    fn is_replaced(&self, item: usize) -> bool {
        self.kind(item) == BoxKind::Replaced
    }
    fn is_table(&self, item: usize) -> bool {
        matches!(
            self.kind(item),
            BoxKind::Table | BoxKind::AnonymousTableWrapper
        )
    }
    fn is_grid(&self, item: usize) -> bool {
        self.kind(item) == BoxKind::Grid
    }
    fn reads_height(&self, _item: usize) -> bool {
        false
    }
    /// Intrinsic content sizes with the percentage block basis the old contribution uses.
    fn intrinsic(&mut self, item: usize, block: Option<f32>) -> (f32, f32);
    /// Widest content max-content of a table item, when the caller can measure it.
    fn table_widest(&mut self, item: usize, block: Option<f32>) -> Option<f32> {
        if self.is_table(item) {
            Some(self.intrinsic(item, block).1)
        } else {
            None
        }
    }
    /// Layout at a content inline size, grid area, content block size and whether it is definite.
    fn at(
        &mut self,
        _item: usize,
        _inline: f32,
        _area: (f32, f32),
        _block: Option<f32>,
        _block_definite: bool,
    ) -> Option<ItemSize> {
        None
    }
}

/// One placed item, in the order of `items`, so `finish` indexes `rects` by position.
#[derive(Clone, Copy)]
struct Laid {
    row: u32,
    last_row: u32,
    col: u32,
    last_col: u32,
    align_i: AlignValue,
    align_b: AlignValue,
    auto_bm: bool,
    x: f32,
    y: f32,
    inline: f32,
    block: f32,
    im: [f32; 2],
    bm: [f32; 2],
    baseline: f32,
    last_baseline: f32,
    inline_baseline: f32,
    inline_end_group: bool,
    area_end: f32,
    area_inline_end: f32,
    rel_x: f32,
    rel_y: f32,
    rect_width: f32,
    rect_height: f32,
}

#[derive(Clone, Copy)]
struct TrialInfo {
    inline: f32,
    area_inline: f32,
    outer: f32,
    size: ItemSize,
}

/// Absent baseline group value; the old tables gave 0 for a missing group.
const NO_BASE: f32 = f32::NEG_INFINITY;

#[derive(Default)]
pub(super) struct Grid {
    items: Vec<Item>,
    trials: Vec<Option<TrialInfo>>,
    laid: Vec<Laid>,
    col_groups: Vec<[f32; 4]>,
    row_groups: Vec<[f32; 4]>,
    col_bases: Vec<[f32; 2]>,
    row_bases: Vec<[f32; 2]>,
    pub rects: Vec<PhysicalRect>,
    pub margins: Vec<PhysicalEdges>,
    pub first: Option<f32>,
    pub last: Option<f32>,
}

pub(super) fn align_of(s: &BoxStyle, container: &BoxStyle) -> (AlignValue, bool, AlignValue, bool) {
    let (ja, ja_safe) = effective_safe(
        s.justify_self(),
        container.justify_items(),
        false,
        s.justify_self_safe(),
        container.justify_items_safe(),
    );
    let (aa, aa_safe) = effective_safe(
        s.align_self(),
        container.align_items(),
        false,
        s.align_self_safe(),
        container.align_items_safe(),
    );
    (ja, ja_safe, aa, aa_safe)
}

fn check(s: &BoxStyle, intrinsic: bool) -> Result<(), Refusal> {
    if s.writing_mode.is_vertical() {
        return Err(Refusal::Direction);
    }
    if matches!(s.position, PositionKind::Absolute | PositionKind::Fixed) {
        return Err(Refusal::Position);
    }
    if s.is_multicol() {
        return Err(Refusal::Multicol);
    }
    if matches!(s.grid_template_columns(), GridTrackList::Subgrid)
        || matches!(s.grid_template_rows(), GridTrackList::Subgrid)
    {
        return Err(Refusal::Subgrid);
    }
    if s.aspect_ratio().is_some() {
        return Err(Refusal::ContainerRatio);
    }
    if !intrinsic && (keyword(s.min_height()) || keyword(s.max_height())) {
        return Err(Refusal::ContainerLimits);
    }
    Ok(())
}

fn keyword(value: LengthPctAuto) -> bool {
    matches!(
        value,
        LengthPctAuto::MinContent
            | LengthPctAuto::MaxContent
            | LengthPctAuto::FitContent
            | LengthPctAuto::Stretch
            | LengthPctAuto::CalcSize { .. }
    )
}

fn check_item(s: &BoxStyle, replaced: bool, intrinsic: bool) -> Result<(), Refusal> {
    if replaced && !intrinsic {
        return Err(Refusal::Replaced);
    }
    if matches!(s.position, PositionKind::Absolute | PositionKind::Fixed) {
        return Err(Refusal::ItemPosition);
    }
    if s.writing_mode.is_vertical() {
        return Err(Refusal::ItemDirection);
    }
    if s.aspect_ratio().is_some() {
        return Err(Refusal::AspectRatio);
    }
    if keyword(s.width) || keyword(s.min_width()) || keyword(s.max_width()) {
        return Err(Refusal::ItemSize);
    }
    if !intrinsic && (keyword(s.height) || keyword(s.min_height()) || keyword(s.max_height())) {
        return Err(Refusal::ItemSize);
    }
    Ok(())
}

fn contribution(
    s: &BoxStyle,
    min_content: f32,
    max_content: f32,
    block_basis: Option<f32>,
    mode: WritingMode,
    dir: Direction,
    table: bool,
    widest: Option<f32>,
) -> Contribution {
    let p = s.padding().map(|v| v.resolve_or_zero(None).max(0.0));
    let b = s.border.map(|v| v.max(0.0));
    let pb = logical(add(p, b), mode, dir);
    let m = logical_margins(s.margin, None, mode, dir);
    let mi = m.inline_start.unwrap_or(0.0) + m.inline_end.unwrap_or(0.0);
    let mb = m.block_start.unwrap_or(0.0) + m.block_end.unwrap_or(0.0);
    let inset_i = pb.inline_start + pb.inline_end;
    let inset_b = pb.block_start + pb.block_end;
    let inline_value = axis_value(s, mode, Axis::Columns);
    let width_auto = inline_value.is_auto() || inline_value.has_percentage();
    let height_auto = axis_value(s, mode, Axis::Rows).is_auto()
        || axis_value(s, mode, Axis::Rows).has_percentage();
    let preferred_raw = inline_value.resolve(None).filter(|v| v.is_finite());
    let preferred_i = preferred_raw
        .map(|v| content_size(s, v.max(0.0), inset_i))
        .unwrap_or(0.0);
    let min_i_limit = axis_min(s, mode, Axis::Columns)
        .resolve(None)
        .map(|v| content_size(s, v.max(0.0), inset_i))
        .unwrap_or(0.0);
    let max_i_limit = axis_max(s, mode, Axis::Columns)
        .resolve(None)
        .map(|v| content_size(s, v.max(0.0), inset_i))
        .unwrap_or(f32::INFINITY)
        .max(min_i_limit);
    let (minc, maxc) = match inline_value {
        LengthPctAuto::MinContent => {
            let v = clamp(min_content, min_i_limit, max_i_limit);
            (v, v)
        }
        LengthPctAuto::MaxContent => {
            let v = clamp(max_content.max(min_content), min_i_limit, max_i_limit);
            (v, v)
        }
        _ if preferred_raw.is_some() => {
            let v = clamp(preferred_i, min_i_limit, max_i_limit);
            (v, v)
        }
        _ => {
            let minc = clamp(min_content.max(preferred_i), min_i_limit, max_i_limit);
            let maxc = clamp(
                max_content.max(preferred_i).max(minc),
                min_i_limit,
                max_i_limit,
            );
            (minc, maxc)
        }
    };
    let (minc, maxc) = if table {
        (minc.max(min_content), maxc.max(min_content))
    } else {
        (minc, maxc)
    };
    let preferred_b = axis_value(s, mode, Axis::Rows)
        .resolve(block_basis)
        .filter(|v| v.is_finite())
        .map(|v| content_size(s, v.max(0.0), inset_b));
    let (mut minb, mut maxb) = match preferred_b {
        Some(v) => (v, v),
        None => (0.0, 0.0),
    };
    let min_b_limit = resolve_non_pct(axis_min(s, mode, Axis::Rows))
        .map(|v| content_size(s, v.max(0.0), inset_b))
        .unwrap_or(0.0);
    let max_b_limit = resolve_non_pct(axis_max(s, mode, Axis::Rows))
        .map(|v| content_size(s, v.max(0.0), inset_b))
        .unwrap_or(f32::INFINITY)
        .max(min_b_limit);
    minb = clamp(minb, min_b_limit, max_b_limit);
    maxb = clamp(maxb.max(minb), min_b_limit, max_b_limit);
    let edges_i = inset_i + mi;
    let edges_b = inset_b + mb;
    let scrolls = matches!(
        s.overflow_x,
        OverflowMode::Hidden | OverflowMode::Scroll | OverflowMode::Auto
    );
    let has_floor = |axis: Axis| scrolls || !axis_min(s, mode, axis).is_auto();
    Contribution {
        floor_i: (width_auto && has_floor(Axis::Columns)).then_some(min_i_limit + edges_i),
        floor_b: (height_auto && has_floor(Axis::Rows)).then_some(min_b_limit + edges_b),
        min_i: minc + edges_i,
        max_i: maxc + edges_i,
        min_b: minb + edges_b,
        max_b: maxb + edges_b,
        natural_b: None,
        inline_auto: width_auto,
        block_auto: height_auto,
        zero_min_i: (width_auto && axis_min(s, mode, Axis::Columns).is_auto()).then_some(edges_i),
        zero_min_b: (height_auto && axis_min(s, mode, Axis::Rows).is_auto()).then_some(edges_b),
        baseline_i: 0.0,
        widest_i: widest.map(|widest| widest.max(maxc) + edges_i),
    }
}

fn has_percentage_edges(s: &BoxStyle) -> bool {
    s.margin.iter().any(|v| v.has_percentage())
        || s.padding().iter().any(|p| !matches!(p, LengthPct::Px(_)))
}

fn item_inline_width(
    s: &BoxStyle,
    item: &Item,
    ja: AlignValue,
    aw: f32,
    ii: f32,
    m: &OptMargins,
    mode: WritingMode,
) -> f32 {
    let own = [m.inline_start.unwrap_or(0.0), m.inline_end.unwrap_or(0.0)];
    let ic = auto_count(m.inline_start, m.inline_end);
    let ia = (aw - ii - own[0] - own[1]).max(0.0);
    let inline_min = axis_min(s, mode, Axis::Columns)
        .resolve(Some(aw))
        .map(|v| content_size(s, v.max(0.0), ii))
        .unwrap_or(0.0);
    let inline_max = axis_max(s, mode, Axis::Columns)
        .resolve(Some(aw))
        .map(|v| content_size(s, v.max(0.0), ii))
        .unwrap_or(f32::INFINITY);
    let iw = axis_value(s, mode, Axis::Columns)
        .resolve(Some(aw))
        .filter(|v| v.is_finite())
        .map(|v| content_size(s, v.max(0.0), ii))
        .map(|v| clamp(v, inline_min, inline_max));
    let auto_i = axis_value(s, mode, Axis::Columns).is_auto();
    let wi = iw.unwrap_or_else(|| {
        if ja == AlignValue::Stretch && ic == 0 && auto_i {
            ia
        } else {
            fit_content_inline(item, ii, own, ia)
        }
    });
    clamp(wi, inline_min, inline_max)
}

/// Content-box insets and margins of an item, resolved at an area inline size.
fn item_edges(
    s: &BoxStyle,
    basis: Option<f32>,
    mode: WritingMode,
    dir: Direction,
) -> (f32, f32, f32, f32, f32, f32) {
    let p = s.padding().map(|v| v.resolve_or_zero(basis).max(0.0));
    let b = s.border.map(|v| v.max(0.0));
    let pb = logical(add(p, b), mode, dir);
    let m = logical_margins(s.margin, basis, mode, dir);
    let ii = pb.inline_start + pb.inline_end;
    let ib = pb.block_start + pb.block_end;
    let ml = m.inline_start.unwrap_or(0.0);
    let mr = m.inline_end.unwrap_or(0.0);
    let mt = m.block_start.unwrap_or(0.0);
    let mb = m.block_end.unwrap_or(0.0);
    (ii, ib, ml, mr, mt, mb)
}

/// Two maxima of a baseline group, keyed by line and side; tables are reused between grids.
fn fill_group(table: &mut Vec<[f32; 4]>, line: usize, side: usize, a: f32, b: f32) {
    if table.len() <= line {
        table.resize(line + 1, [NO_BASE; 4]);
    }
    let Some(slot) = table.get_mut(line) else {
        return;
    };
    if side == 0 {
        slot[0] = slot[0].max(a);
        slot[1] = slot[1].max(b);
    } else {
        slot[2] = slot[2].max(a);
        slot[3] = slot[3].max(b);
    }
}

fn merge_base(table: &mut [[f32; 2]], line: usize, side: usize, value: f32) {
    let Some(slot) = table.get_mut(line) else {
        return;
    };
    let slot = if side == 0 {
        &mut slot[0]
    } else {
        &mut slot[1]
    };
    *slot = slot.max(value);
}

fn base_at(table: &[[f32; 2]], line: usize, side: usize) -> f32 {
    let Some(slot) = table.get(line) else {
        return 0.0;
    };
    let value = if side == 0 { slot[0] } else { slot[1] };
    if value != NO_BASE {
        value
    } else {
        0.0
    }
}

fn tracks_fixed(tracks: &[Track]) -> bool {
    !tracks.is_empty()
        && tracks
            .iter()
            .all(|t| matches!(t.min, Sizing::Fixed(_)) && matches!(t.max, Sizing::Fixed(_)))
}

/// Inline baseline group of an item: line, end side, and the two group values.
fn inline_group(
    item: &Item,
    s: &BoxStyle,
    container: &BoxStyle,
    mode: WritingMode,
    dir: Direction,
) -> Option<(usize, bool, f32, f32)> {
    let (ja, _, _, _) = align_of(s, container);
    if !matches!(ja, AlignValue::Baseline | AlignValue::LastBaseline) {
        return None;
    }
    if axis_value(s, mode, Axis::Columns).has_percentage() {
        return None;
    }
    let last = ja == AlignValue::LastBaseline;
    let ai = (item.contribution.max_i - item.inset_i).max(0.0);
    let m = logical_margins(s.margin, Some(ai), mode, dir);
    let im0 = m.inline_start.unwrap_or(0.0);
    let im1 = m.inline_end.unwrap_or(0.0);
    let outer = item.contribution.max_i.max(item.contribution.min_i);
    let border_i = outer - im0 - im1;
    let (end, inline_baseline) =
        inline_baseline_group(None, s.writing_mode, mode, dir, border_i, last);
    let base = if end {
        im1 + (border_i - inline_baseline)
    } else {
        im0 + inline_baseline
    };
    let rest = (outer - base).max(0.0);
    let line = if end {
        item.x + item.col.span.max(1) - 1
    } else {
        item.x
    };
    Some((line, end, base, rest))
}

fn area_span(sizes: &[f32], positions: &[f32], start: usize, span: usize, gap: f32) -> (f32, f32) {
    let origin = positions.get(start).copied().unwrap_or(0.0);
    let end = start.saturating_add(span).min(sizes.len());
    if start >= end {
        return (origin, 0.0);
    }
    let mut size = 0.0;
    for i in start..end {
        size += sizes[i];
        if i + 1 < end {
            let step = positions
                .get(i + 1)
                .map_or(sizes[i] + gap, |&next| next - positions[i]);
            size += (step - sizes[i]).max(0.0);
        }
    }
    (origin, size.max(0.0))
}

/// Values the layout steps hand to each other.
struct State<'s> {
    mode: WritingMode,
    dir: Direction,
    width: f32,
    height: Option<f32>,
    cg: f32,
    rg: f32,
    col_defs: Cow<'s, [TrackSize]>,
    row_defs: Cow<'s, [TrackSize]>,
    /// Where each run of equal columns or rows starts.
    col_runs: Vec<usize>,
    row_runs: Vec<usize>,
    fixed_rows: Vec<Option<f32>>,
    ro: usize,
    co: usize,
    cols_n: usize,
    rows_n: usize,
    cols: Vec<f32>,
    rows: Vec<f32>,
    xs: Vec<f32>,
    ys: Vec<f32>,
    content_b: f32,
    final_gap_r: f32,
}

/// Below this many tracks, finding the runs costs more than sizing each track.
const MIN_RUN_TRACKS: usize = 16;

impl State<'_> {
    /// Find the runs of equal tracks, once the items have their final places.
    fn find_runs(&mut self, s: &BoxStyle, items: &[Item]) {
        let runs = |defs, count, offset, axis| {
            if count < MIN_RUN_TRACKS {
                return Vec::new();
            }
            run_starts(defs, auto_tracks(s, axis), count, offset, items, axis)
        };
        self.col_runs = runs(&self.col_defs, self.cols_n, self.co, Axis::Columns);
        self.row_runs = runs(&self.row_defs, self.rows_n, self.ro, Axis::Rows);
    }

    fn tracks(&self, s: &BoxStyle, axis: Axis, basis: Option<f32>) -> Vec<Track> {
        let (defs, count, offset, runs) = match axis {
            Axis::Columns => (&self.col_defs, self.cols_n, self.co, &self.col_runs),
            Axis::Rows => (&self.row_defs, self.rows_n, self.ro, &self.row_runs),
        };
        let auto = auto_tracks(s, axis);
        if runs.is_empty() {
            return tracks_from_defs(defs, auto, count, offset, basis);
        }
        tracks_of_runs(defs, auto, count, offset, basis, runs)
    }
}

/// The track list with its repeats written out. A plain list is borrowed.
fn track_defs<'s>(
    list: &'s GridTrackList,
    basis: Option<f32>,
    max_basis: Option<f32>,
    min_basis: Option<f32>,
    gap: f32,
) -> Cow<'s, [TrackSize]> {
    match list {
        GridTrackList::Tracks(tracks) => Cow::Borrowed(tracks),
        _ => Cow::Owned(expanded_tracks(list, basis, max_basis, min_basis, gap)),
    }
}

/// Resolved sizes and alignment of one item inside its grid area.
struct ItemBox {
    ii: f32,
    ib: f32,
    own_i: [f32; 2],
    own_b: [f32; 2],
    ic: usize,
    bc: usize,
    ja: AlignValue,
    ja_safe: bool,
    aa: AlignValue,
    aa_safe: bool,
    m: OptMargins,
    auto_i: bool,
    auto_b: bool,
    inline_min: f32,
    inline_max: f32,
    block_min: f32,
    block_max: f32,
    iw: Option<f32>,
    bh: Option<f32>,
}

/// Bases for the track definitions: the content size for layout, none for intrinsic sizing.
#[derive(Clone, Copy)]
struct Bases {
    inline: Option<f32>,
    col_max: Option<f32>,
    col_min: Option<f32>,
    block: Option<f32>,
    row_max: Option<f32>,
    row_min: Option<f32>,
}

/// Track bases for intrinsic sizing and the container's own inline limits.
struct IntrinsicBases {
    bases: Bases,
    col_definite: Option<f32>,
    col_min: Option<f32>,
    col_max: Option<f32>,
}

fn intrinsic_bases(s: &BoxStyle) -> IntrinsicBases {
    let (mode, dir) = (s.writing_mode, s.direction);
    let p = s.padding().map(|v| v.resolve_or_zero(None).max(0.0));
    let b = s.border.map(|v| v.max(0.0));
    let pb = logical(add(p, b), mode, dir);
    let col_pb = pb.inline_start + pb.inline_end;
    let inset_b = pb.block_start + pb.block_end;
    let col_content = |v: f32| content_size(s, v.max(0.0), col_pb);
    let row_content = |v: f32| content_size(s, v.max(0.0), inset_b);
    let width = axis_value(s, mode, Axis::Columns);
    let col_definite = (!width.has_percentage())
        .then(|| width.resolve(None))
        .flatten()
        .map(col_content);
    let col_max = axis_max(s, mode, Axis::Columns)
        .resolve(None)
        .map(col_content);
    let col_min = axis_min(s, mode, Axis::Columns)
        .resolve(None)
        .map(col_content);
    let col_max_basis = col_definite.or(col_max);
    let col_min_basis = if col_max_basis.is_none() {
        col_min
    } else {
        None
    };
    let limit = |value: LengthPctAuto| {
        (!value.has_percentage())
            .then(|| value.resolve(None))
            .flatten()
            .map(row_content)
    };
    let row_max = limit(axis_max(s, mode, Axis::Rows));
    let row_min = limit(axis_min(s, mode, Axis::Rows));
    let block_basis = axis_value(s, mode, Axis::Rows)
        .resolve(None)
        .filter(|v| v.is_finite())
        .map(|v| content_size(s, v.max(0.0), inset_b));
    let row_max_basis = block_basis.or(row_max);
    let row_min_basis = if row_max_basis.is_none() {
        row_min
    } else {
        None
    };
    IntrinsicBases {
        bases: Bases {
            inline: None,
            col_max: col_max_basis,
            col_min: col_min_basis,
            block: None,
            row_max: row_max_basis,
            row_min: row_min_basis,
        },
        col_definite,
        col_min,
        col_max,
    }
}

/// Margin-box offsets of the item inside its area from its alignment and auto margins.
fn align_offsets(
    b: &ItemBox,
    area: (f32, f32, f32, f32),
    size: (f32, f32),
    mode: WritingMode,
    dir: Direction,
) -> (f32, f32, [f32; 2], [f32; 2]) {
    let (ax, aw, ay, ah) = area;
    let (wi, hb) = size;
    let (mi, fi) = auto_margins(
        b.m.inline_start,
        b.m.inline_end,
        aw - b.ii - b.own_i[0] - b.own_i[1] - wi,
    );
    let (mb, fb) = auto_margins(
        b.m.block_start,
        b.m.block_end,
        ah - b.ib - b.own_b[0] - b.own_b[1] - hb,
    );
    let x = ax
        + mi[0]
        + if b.ic == 0 && !matches!(b.ja, AlignValue::Baseline | AlignValue::LastBaseline) {
            content_align_offset(b.ja, fi, b.ja_safe, true, mode, dir).unwrap_or(0.0)
        } else {
            0.0
        };
    let y = ay
        + mb[0]
        + if matches!(b.aa, AlignValue::Baseline | AlignValue::LastBaseline) || b.bc > 0 {
            0.0
        } else {
            content_align_offset(b.aa, fb, b.aa_safe, false, mode, dir).unwrap_or(0.0)
        };
    (x, y, mi, mb)
}

fn grid_item(n: usize, col: Placement, row: Placement) -> Result<Item, Refusal> {
    Ok(Item {
        id: BoxId::from_index(n as u32).ok_or(Refusal::Overflow)?,
        col,
        row,
        x: 0,
        y: 0,
        contribution: Contribution::default(),
        skip_cols: false,
        skip_rows: false,
        overflow_line: None,
        inset_i: 0.0,
        extra_b: 0.0,
        frame_b: 0.0,
        frame_i: 0.0,
        inherited_rows: false,
        own_col: None,
        tried: None,
    })
}

/// Collapse empty auto-fit tracks and return the new track count of that axis.
fn collapse_auto_fit(
    items: &mut [Item],
    list: &GridTrackList,
    axis: Axis,
    offset: usize,
    defs: &mut Cow<'_, [TrackSize]>,
) -> Option<usize> {
    let keep = collapsed_auto_fit(list, offset, items, axis, defs.len())?;
    let max_end = apply_auto_fit_collapse(&keep, offset, items, axis);
    let mut index = 0;
    defs.to_mut().retain(|_| {
        let kept = keep.get(index).copied().unwrap_or(true);
        index += 1;
        kept
    });
    Some(max_end.max(offset + defs.len()).clamp(1, MAX_TRACKS))
}

/// Content inline and block sizes: a definite size wins, else stretch fills or content fits.
fn content_size_of(b: &ItemBox, item: &Item, ia: f32, ba: f32, natural_b: f32) -> (f32, f32) {
    let stretch_i = b.ja == AlignValue::Stretch && b.ic == 0 && b.auto_i;
    let stretch_b = b.aa == AlignValue::Stretch && b.bc == 0 && b.auto_b;
    let wi = b.iw.unwrap_or_else(|| {
        if stretch_i {
            ia
        } else {
            fit_content_inline(item, b.ii, b.own_i, ia)
        }
    });
    let hb = b.bh.unwrap_or_else(|| {
        if stretch_b {
            ba
        } else {
            (natural_b - b.ib - b.own_b[0] - b.own_b[1]).max(0.0)
        }
    });
    (
        clamp(wi, b.inline_min, b.inline_max),
        clamp(hb, b.block_min, b.block_max),
    )
}

fn item_box(
    c: &BoxStyle,
    aw: f32,
    ah: f32,
    mode: WritingMode,
    dir: Direction,
    align: (AlignValue, bool, AlignValue, bool),
) -> ItemBox {
    let (ja, ja_safe, aa, aa_safe) = align;
    let m = logical_margins(c.margin, Some(aw), mode, dir);
    let own_i = [m.inline_start.unwrap_or(0.0), m.inline_end.unwrap_or(0.0)];
    let own_b = [m.block_start.unwrap_or(0.0), m.block_end.unwrap_or(0.0)];
    let ic = auto_count(m.inline_start, m.inline_end);
    let bc = auto_count(m.block_start, m.block_end);
    let (ii, ib, _, _, _, _) = item_edges(c, Some(aw), mode, dir);
    let inline_min = axis_min(c, mode, Axis::Columns)
        .resolve(Some(aw))
        .map(|v| content_size(c, v.max(0.0), ii))
        .unwrap_or(0.0);
    let inline_max = axis_max(c, mode, Axis::Columns)
        .resolve(Some(aw))
        .map(|v| content_size(c, v.max(0.0), ii))
        .unwrap_or(f32::INFINITY);
    let iw = axis_value(c, mode, Axis::Columns)
        .resolve(Some(aw))
        .filter(|v| v.is_finite())
        .map(|v| content_size(c, v.max(0.0), ii))
        .map(|v| clamp(v, inline_min, inline_max));
    let bh = axis_value(c, mode, Axis::Rows)
        .resolve(Some(ah))
        .filter(|v| v.is_finite())
        .map(|v| content_size(c, v.max(0.0), ib));
    let block_min = axis_min(c, mode, Axis::Rows)
        .resolve(Some(ah))
        .map(|v| content_size(c, v.max(0.0), ib))
        .unwrap_or(0.0);
    let block_max = axis_max(c, mode, Axis::Rows)
        .resolve(Some(ah))
        .map(|v| content_size(c, v.max(0.0), ib))
        .unwrap_or(f32::INFINITY);
    ItemBox {
        ii,
        ib,
        own_i,
        own_b,
        ic,
        bc,
        ja,
        ja_safe,
        aa,
        aa_safe,
        m,
        auto_i: axis_value(c, mode, Axis::Columns).is_auto(),
        auto_b: axis_value(c, mode, Axis::Rows).is_auto(),
        inline_min,
        inline_max,
        block_min,
        block_max,
        iw,
        bh,
    }
}

impl Grid {
    #[inline(never)]
    pub(super) fn run(
        &mut self,
        s: &BoxStyle,
        width: f32,
        height: Option<f32>,
        min_b: f32,
        max_b: f32,
        count: usize,
        q: &mut impl ItemSizes,
    ) -> Result<f32, Refusal> {
        let mut st = self.place_items(s, width, height, count, &mut *q)?;
        self.size_columns(&mut st, s, &mut *q);
        self.size_rows(&mut st, s, &mut *q, min_b, max_b)?;
        self.align_items(&mut st, s, &mut *q)?;
        // The trials are dead once the items are laid; release them before finish allocates.
        self.trials = Vec::new();
        self.apply_baselines(&st);
        self.finish(&st);
        Ok(st.content_b)
    }

    #[inline(never)]
    fn place_items<'s>(
        &mut self,
        s: &'s BoxStyle,
        width: f32,
        height: Option<f32>,
        count: usize,
        q: &mut impl ItemSizes,
    ) -> Result<State<'s>, Refusal> {
        check(s, false)?;
        let bases = Bases {
            inline: Some(width),
            col_max: Some(width),
            col_min: None,
            block: height,
            row_max: height,
            row_min: None,
        };
        let mut st = self.place(s, count, &mut *q, &bases, false)?;
        if let Some(n) = collapse_auto_fit(
            &mut self.items,
            s.grid_template_columns(),
            Axis::Columns,
            st.co,
            &mut st.col_defs,
        ) {
            st.cols_n = n;
        }
        if let Some(n) = collapse_auto_fit(
            &mut self.items,
            s.grid_template_rows(),
            Axis::Rows,
            st.ro,
            &mut st.row_defs,
        ) {
            st.rows_n = n;
        }
        st.find_runs(s, &self.items);
        Ok(st)
    }

    /// Check the container, place its items and build its track definitions.
    #[inline(never)]
    fn place<'s>(
        &mut self,
        s: &'s BoxStyle,
        count: usize,
        q: &mut dyn ItemSizes,
        bases: &Bases,
        intrinsic: bool,
    ) -> Result<State<'s>, Refusal> {
        self.items.clear();
        self.items.reserve(count);
        self.trials.clear();
        self.laid.clear();
        self.rects.clear();
        self.margins.clear();
        self.first = None;
        self.last = None;
        let (mode, dir) = (s.writing_mode, s.direction);
        let cg = s.column_gap().resolve(bases.inline.unwrap_or(0.0)).max(0.0);
        let rg = s.row_gap().resolve(bases.block.unwrap_or(0.0)).max(0.0);
        let col_defs = track_defs(
            s.grid_template_columns(),
            bases.inline,
            bases.col_max,
            bases.col_min,
            cg,
        );
        let nc = col_defs
            .len()
            .min(MAX_TRACKS)
            .max(area_extent(s, Axis::Columns));
        let row_defs = track_defs(
            s.grid_template_rows(),
            bases.block,
            bases.row_max,
            bases.row_min,
            rg,
        );
        let nr = row_defs
            .len()
            .min(MAX_TRACKS)
            .max(area_extent(s, Axis::Rows));
        // Line names matter only to an item that names a line.
        let is_named = (0..count).any(|n| {
            q.style(n).grid_rare().is_some_and(|g| {
                [&g.col_start, &g.col_end, &g.row_start, &g.row_end]
                    .into_iter()
                    .any(Option::is_some)
            })
        });
        let names = |axis, len| {
            if !is_named {
                return Vec::new();
            }
            axis_line_names(s, axis, len, auto_repeat_iterations(s, axis, len))
        };
        let col_names = names(Axis::Columns, col_defs.len());
        let row_names = names(Axis::Rows, row_defs.len());
        let fixed_rows = item_row_tracks(&row_defs, nr, rg, bases.block);
        for n in 0..count {
            let c = q.style(n);
            check_item(c, q.is_replaced(n), intrinsic)?;
            let col = resolve_axis(
                c.grid_column(),
                c.grid_rare(),
                Axis::Columns,
                &col_names,
                nc,
            );
            let row = resolve_axis(c.grid_row(), c.grid_rare(), Axis::Rows, &row_names, nr);
            self.items.push(grid_item(n, col, row)?);
        }
        let (ro, co) = offsets(&self.items);
        let size = place(&mut self.items, s, nr, nc, ro, co);
        Ok(State {
            mode,
            dir,
            width: bases.inline.unwrap_or(0.0),
            height: bases.block,
            cg,
            rg,
            col_defs,
            row_defs,
            col_runs: Vec::new(),
            row_runs: Vec::new(),
            fixed_rows,
            ro,
            co,
            cols_n: size.cols,
            rows_n: size.rows,
            cols: Vec::new(),
            rows: Vec::new(),
            xs: Vec::new(),
            ys: Vec::new(),
            content_b: 0.0,
            final_gap_r: 0.0,
        })
    }

    /// Min-content and max-content inline size of the container, without a layout.
    #[inline(never)]
    pub(super) fn intrinsic(
        &mut self,
        s: &BoxStyle,
        count: usize,
        q: &mut dyn ItemSizes,
    ) -> Result<(f32, f32), Refusal> {
        check(s, true)?;
        let ib = intrinsic_bases(s);
        let mut st = self.place(s, count, &mut *q, &ib.bases, true)?;
        st.find_runs(s, &self.items);
        for n in 0..self.items.len() {
            let (ja, _, _, _) = align_of(q.style(n), s);
            if matches!(ja, AlignValue::Baseline | AlignValue::LastBaseline) {
                return Err(Refusal::Baseline);
            }
        }
        let ctracks = st.tracks(s, Axis::Columns, None);
        self.column_contributions(&st, s, q, &ctracks);
        let min_tracks = ctracks.clone();
        let set = ItemSet {
            items: &self.items,
            extra: &[],
        };
        let min = size_tracks(
            min_tracks,
            set,
            Axis::Columns,
            st.cg,
            None,
            false,
            s.justify_content(),
        );
        let max = size_tracks(
            ctracks,
            ItemSet {
                items: &self.items,
                extra: &[],
            },
            Axis::Columns,
            st.cg,
            None,
            true,
            s.justify_content(),
        );
        let sum = |v: &[f32]| v.iter().sum::<f32>() + st.cg * v.len().saturating_sub(1) as f32;
        let (min_content, max_content) = if s.has_inline_size_containment() {
            let v = s.contain_intrinsic_inline(s.writing_mode);
            (v, v)
        } else {
            (sum(&min), sum(&max))
        };
        let min_w = ib.col_min.unwrap_or(0.0).max(0.0);
        let max_w = ib.col_max.unwrap_or(f32::INFINITY).max(min_w);
        let (mut min_c, mut max_c) = match ib.col_definite {
            Some(w) => (w, w),
            None => (min_content.max(0.0), max_content.max(min_content).max(0.0)),
        };
        min_c = min_c.max(min_w).min(max_w).max(0.0);
        max_c = max_c.max(min_c).max(min_w).min(max_w).max(min_c);
        Ok((min_c, max_c))
    }

    /// Fill each item's column contribution; fixed-size items ask no intrinsic size.
    #[inline(never)]
    fn column_contributions(
        &mut self,
        st: &State,
        s: &BoxStyle,
        q: &mut dyn ItemSizes,
        ctracks: &[Track],
    ) {
        let (mode, dir) = (st.mode, st.dir);
        let all_fixed = tracks_fixed(ctracks);
        for (n, item) in self.items.iter_mut().enumerate() {
            let row_start = item.row.start.map_or(0, |v| v.max(0) as usize);
            let base = row_span_basis(&st.fixed_rows, row_start, item.row.span, st.rg);
            let c = q.style(n);
            let inline_value = axis_value(c, mode, Axis::Columns);
            let preferred = inline_value
                .resolve(None)
                .filter(|v| v.is_finite())
                .is_some();
            let fixed_tracks = (all_fixed && item.x < st.cols_n) || {
                let columns = covered(ctracks, item.x, item.x.saturating_add(item.col.span));
                ctracks.get(columns).is_some_and(tracks_fixed)
            };
            let needs = !preferred
                && (!fixed_tracks || {
                    c.width.is_auto() && {
                        let (ja, _, _, _) = align_of(c, s);
                        let margin_opts = logical_margins(c.margin, None, mode, dir);
                        let ic = auto_count(margin_opts.inline_start, margin_opts.inline_end);
                        !(ja == AlignValue::Stretch && ic == 0)
                    }
                });
            let table = q.is_table(n);
            let (min_content, max_content) = if table || needs {
                q.intrinsic(n, base)
            } else {
                (0.0, 0.0)
            };
            let widest = if table { q.table_widest(n, base) } else { None };
            let c = q.style(n);
            item.contribution =
                contribution(c, min_content, max_content, base, mode, dir, table, widest);
        }
    }

    /// Size the columns from the item contributions and inline baselines.
    #[inline(never)]
    fn size_columns(&mut self, st: &mut State, s: &BoxStyle, q: &mut impl ItemSizes) {
        let ctracks = st.tracks(s, Axis::Columns, Some(st.width));
        self.column_contributions(st, s, &mut *q, &ctracks);
        self.trials.clear();
        self.trials.resize(self.items.len(), None);
        self.inline_baselines(s, q, st.mode, st.dir);
        st.cols = size_tracks(
            ctracks,
            ItemSet {
                items: &self.items,
                extra: &[],
            },
            Axis::Columns,
            st.cg,
            Some(st.width),
            false,
            s.justify_content(),
        );
    }

    /// Raise each item's inline baseline group to the largest of its line and side.
    fn inline_baselines(
        &mut self,
        s: &BoxStyle,
        q: &mut impl ItemSizes,
        mode: WritingMode,
        dir: Direction,
    ) {
        let mut used = false;
        for (n, item) in self.items.iter().enumerate() {
            let Some((line, end, base, rest)) = inline_group(item, q.style(n), s, mode, dir) else {
                continue;
            };
            if !used {
                self.col_groups.clear();
                used = true;
            }
            fill_group(&mut self.col_groups, line, usize::from(end), base, rest);
        }
        if !used {
            return;
        }
        for (n, item) in self.items.iter_mut().enumerate() {
            let Some((line, end, _, _)) = inline_group(item, q.style(n), s, mode, dir) else {
                continue;
            };
            let Some(slot) = self.col_groups.get(line) else {
                continue;
            };
            let (a, b) = if end {
                (slot[2], slot[3])
            } else {
                (slot[0], slot[1])
            };
            item.contribution.baseline_i = a + b;
        }
    }

    /// Size the rows from item trials, row baselines and percentage rows.
    #[inline(never)]
    fn size_rows(
        &mut self,
        st: &mut State,
        s: &BoxStyle,
        q: &mut impl ItemSizes,
        min_b: f32,
        max_b: f32,
    ) -> Result<(), Refusal> {
        let rtracks = st.tracks(s, Axis::Rows, st.height);
        let row_used = self.try_items(st, s, &mut *q, &rtracks)?;
        if row_used {
            self.row_baselines(st, s, &mut *q, &rtracks);
        }
        let mut rows = self.sized_rows(st, s, rtracks, min_b, max_b);
        let auto_b = rows.iter().sum::<f32>() + st.rg * rows.len().saturating_sub(1) as f32;
        let content_b = st.height.unwrap_or(auto_b).max(min_b).min(max_b.max(min_b));
        let final_gap_r = if st.height.is_none() {
            s.row_gap().resolve(content_b).max(0.0)
        } else {
            st.rg
        };
        if st.height.is_none() {
            let rows_have_pct = match s.grid_template_rows() {
                GridTrackList::Tracks(v) => v.iter().any(track_pct),
                GridTrackList::AutoRepeat {
                    before,
                    repeated,
                    after,
                    ..
                } => before.iter().chain(repeated).chain(after).any(track_pct),
                GridTrackList::Subgrid => false,
            };
            if rows_have_pct {
                let basis = Some(content_b);
                let pct_tracks = st.tracks(s, Axis::Rows, basis);
                rows = size_tracks(
                    pct_tracks,
                    ItemSet {
                        items: &self.items,
                        extra: &[],
                    },
                    Axis::Rows,
                    final_gap_r,
                    basis,
                    false,
                    s.align_content(),
                );
            }
        }
        st.rows = rows;
        st.content_b = content_b;
        st.final_gap_r = final_gap_r;
        Ok(())
    }

    /// Size the rows, then again against the container's min and max block size if needed.
    fn sized_rows(
        &self,
        st: &State,
        s: &BoxStyle,
        rtracks: Vec<Track>,
        min_b: f32,
        max_b: f32,
    ) -> Vec<f32> {
        let rows_have_flex = rtracks.iter().any(is_flexible);
        let rows = size_tracks(
            rtracks,
            ItemSet {
                items: &self.items,
                extra: &[],
            },
            Axis::Rows,
            st.rg,
            st.height,
            st.height.is_none(),
            s.align_content(),
        );
        let rows_used = rows.iter().sum::<f32>() + st.rg * rows.len().saturating_sub(1) as f32;
        let bound = if rows_used < min_b {
            Some(min_b)
        } else if rows_used > max_b {
            Some(max_b)
        } else {
            None
        };
        let stretch = matches!(s.align_content(), AlignValue::Normal | AlignValue::Stretch);
        let Some(available) = bound.filter(|_| rows_have_flex || (rows_used < min_b && stretch))
        else {
            return rows;
        };
        let tracks = st.tracks(s, Axis::Rows, st.height);
        size_tracks(
            tracks,
            ItemSet {
                items: &self.items,
                extra: &[],
            },
            Axis::Rows,
            st.rg,
            Some(available),
            st.height.is_none(),
            s.align_content(),
        )
    }

    /// Trial each item at its column area size and collect its row baseline group.
    #[inline(never)]
    fn try_items(
        &mut self,
        st: &State,
        s: &BoxStyle,
        q: &mut impl ItemSizes,
        rtracks: &[Track],
    ) -> Result<bool, Refusal> {
        let (mode, dir) = (st.mode, st.dir);
        let all_fixed = tracks_fixed(rtracks);
        let mut row_used = false;
        let Grid {
            items,
            trials,
            row_groups,
            ..
        } = self;
        for (n, (item, trial)) in items.iter_mut().zip(trials.iter_mut()).enumerate() {
            let aw = span_size(&st.cols, item.x, item.col.span, st.cg);
            let prepared = {
                let c = q.style(n);
                let (ja, _, aa, _) = align_of(c, s);
                let row_fixed = (all_fixed && item.y < st.rows_n) || rows_are_fixed(item, rtracks);
                let is_cyclic = axis_value(c, mode, Axis::Rows).has_percentage() && !row_fixed;
                let aligned =
                    !is_cyclic && matches!(aa, AlignValue::Baseline | AlignValue::LastBaseline);
                let explicit_block = resolve_non_pct(c.height).is_some();
                let stretched_fixed = row_fixed
                    && aa == AlignValue::Stretch
                    && c.height.is_auto()
                    && c.width.is_auto();
                let skip =
                    stretched_fixed || (explicit_block && !aligned && !has_percentage_edges(c));
                if skip {
                    None
                } else {
                    let m = logical_margins(c.margin, Some(aw), mode, dir);
                    let (ii, ib, _ml, _mr, mt, mb) = item_edges(c, Some(aw), mode, dir);
                    let content_inline = item_inline_width(c, item, ja, aw, ii, &m, mode);
                    let min_b = resolve_non_pct(axis_min(c, mode, Axis::Rows))
                        .map(|v| content_size(c, v.max(0.0), ib))
                        .unwrap_or(0.0)
                        .max(0.0);
                    let max_b = resolve_non_pct(axis_max(c, mode, Axis::Rows))
                        .map(|v| content_size(c, v.max(0.0), ib))
                        .unwrap_or(f32::INFINITY)
                        .max(min_b);
                    Some((content_inline, ib, mt, mb, min_b, max_b, aligned, aa, m))
                }
            };
            let Some((content_inline, ib, mt, mb, min_b, max_b, aligned, aa, m)) = prepared else {
                continue;
            };
            let size = q
                .at(n, content_inline, (aw, 0.0), None, false)
                .ok_or(Refusal::Missing)?;
            let content_h = (size.block - ib).max(0.0);
            let outer = content_h.max(min_b).min(max_b) + ib + mt + mb;
            *trial = Some(TrialInfo {
                inline: content_inline,
                area_inline: aw,
                outer,
                size,
            });
            let contrib = &mut item.contribution;
            contrib.min_b = contrib.min_b.max(outer);
            contrib.max_b = contrib.max_b.max(outer);
            contrib.natural_b = Some(outer);
            if aligned {
                let last = aa == AlignValue::LastBaseline;
                let base = if last { size.last } else { size.first };
                let from_margin = m.block_start.unwrap_or(0.0) + base;
                let own_outer = outer - item.frame_b;
                let descent = (own_outer - from_margin).max(0.0);
                let row = if last {
                    item.y + item.row.span.max(1) - 1
                } else {
                    item.y
                };
                if !row_used {
                    row_groups.clear();
                    row_used = true;
                }
                fill_group(row_groups, row, usize::from(last), from_margin, descent);
            }
        }
        Ok(row_used)
    }

    /// Raise each item's row baseline group to the largest of its row and side.
    fn row_baselines(
        &mut self,
        st: &State,
        s: &BoxStyle,
        q: &mut impl ItemSizes,
        rtracks: &[Track],
    ) {
        for (n, (item, trial)) in self.items.iter_mut().zip(self.trials.iter()).enumerate() {
            if trial.is_none() {
                continue;
            }
            let c = q.style(n);
            let (_, _, aa, _) = align_of(c, s);
            if !matches!(aa, AlignValue::Baseline | AlignValue::LastBaseline) {
                continue;
            }
            let is_cyclic = axis_value(c, st.mode, Axis::Rows).has_percentage()
                && !rows_are_fixed(item, rtracks);
            if is_cyclic {
                continue;
            }
            let last = aa == AlignValue::LastBaseline;
            let row = if last {
                item.y + item.row.span.max(1) - 1
            } else {
                item.y
            };
            let Some(slot) = self.row_groups.get(row) else {
                continue;
            };
            let (a, b) = if last {
                (slot[2], slot[3])
            } else {
                (slot[0], slot[1])
            };
            let required = a + b;
            let contrib = &mut item.contribution;
            contrib.min_b = contrib.min_b.max(required);
            contrib.max_b = contrib.max_b.max(required);
        }
    }

    /// Place every item inside its grid area at its final size.
    #[inline(never)]
    fn align_items(
        &mut self,
        st: &mut State,
        s: &BoxStyle,
        q: &mut impl ItemSizes,
    ) -> Result<(), Refusal> {
        st.xs = positions_aligned(
            &st.cols,
            st.cg,
            0.0,
            st.width,
            s.justify_content(),
            s.justify_content_safe(),
            true,
            st.mode,
            st.dir,
        );
        st.ys = positions_aligned(
            &st.rows,
            st.final_gap_r,
            0.0,
            st.content_b,
            s.align_content(),
            s.align_content_safe(),
            false,
            st.mode,
            st.dir,
        );
        let Grid {
            items,
            trials,
            laid,
            ..
        } = self;
        laid.clear();
        laid.reserve(items.len());
        let mut failure = None;
        laid.extend(items.iter().zip(trials.iter()).enumerate().filter_map(
            |(n, (item, trial))| {
                if failure.is_some() {
                    return None;
                }
                match Self::align_item(st, s, &mut *q, n, item, *trial) {
                    Ok(laid) => Some(laid),
                    Err(reason) => {
                        failure = Some(reason);
                        None
                    }
                }
            },
        ));
        match failure {
            Some(reason) => Err(reason),
            None => Ok(()),
        }
    }

    #[inline(never)]
    fn align_item(
        st: &State,
        s: &BoxStyle,
        q: &mut impl ItemSizes,
        n: usize,
        item: &Item,
        trial: Option<TrialInfo>,
    ) -> Result<Laid, Refusal> {
        let (ix, ispan, iy, rspan) = (item.x, item.col.span, item.y, item.row.span);
        let (ax, aw) = area_span(&st.cols, &st.xs, ix, ispan, st.cg);
        let (ay, ah) = area_span(&st.rows, &st.ys, iy, rspan, st.final_gap_r);
        let c = q.style(n);
        let (ja, ja_safe, mut aa, aa_safe) = align_of(c, s);
        let pct_block = match axis_value(c, st.mode, Axis::Rows) {
            LengthPctAuto::Percent(pct) => pct != 0.0,
            LengthPctAuto::Calc { pct, .. } | LengthPctAuto::MinConstPct { pct, .. } => pct != 0.0,
            _ => false,
        };
        let row_definite = row_span_basis(&st.fixed_rows, iy, rspan, st.final_gap_r).is_some();
        if pct_block
            && !row_definite
            && matches!(aa, AlignValue::Baseline | AlignValue::LastBaseline)
        {
            aa = AlignValue::Start;
        }
        let b = item_box(c, aw, ah, st.mode, st.dir, (ja, ja_safe, aa, aa_safe));
        let ia = (aw - b.ii - b.own_i[0] - b.own_i[1]).max(0.0);
        let ba = (ah - b.ib - b.own_b[0] - b.own_b[1]).max(0.0);
        let natural_b = item
            .contribution
            .natural_b
            .unwrap_or(item.contribution.max_b);
        let (wi, hb) = content_size_of(&b, item, ia, ba, natural_b);
        let (x, y, mi, mb) = align_offsets(&b, (ax, aw, ay, ah), (wi, hb), st.mode, st.dir);
        let stretched_block = b.bh.is_none() && aa == AlignValue::Stretch && b.bc == 0 && b.auto_b;
        let height_definite = b.bh.is_some() || stretched_block;
        let kept = if b.auto_b && !q.reads_height(n) {
            trial
                .filter(|t| {
                    t.inline == wi && t.area_inline == aw && (!stretched_block || t.outer == ah)
                })
                .map(|t| t.size)
        } else {
            None
        };
        let laid = match kept {
            Some(size) => size,
            None => q
                .at(n, wi, (aw, ah), Some(hb), height_definite)
                .ok_or(Refusal::Missing)?,
        };
        let c = q.style(n);
        let border_i = wi + b.ii;
        let last = ja == AlignValue::LastBaseline;
        let (inline_end_group, inline_baseline) =
            inline_baseline_group(None, c.writing_mode, st.mode, st.dir, border_i, last);
        let (rel_x, rel_y) = relative_offset(c, aw, Some(ah));
        let block = hb + b.ib;
        Ok(Laid {
            row: iy as u32,
            last_row: (iy + rspan.max(1) - 1) as u32,
            col: ix as u32,
            last_col: (ix + ispan.max(1) - 1) as u32,
            align_i: ja,
            align_b: aa,
            auto_bm: b.bc > 0,
            x,
            y,
            inline: border_i,
            block,
            im: mi,
            bm: mb,
            baseline: laid.first,
            last_baseline: laid.last,
            inline_baseline,
            inline_end_group,
            area_end: ay + ah,
            area_inline_end: ax + aw,
            rel_x,
            rel_y,
            rect_width: if q.is_grid(n) { laid.inline } else { border_i },
            rect_height: if q.is_grid(n) { laid.block } else { block },
        })
    }

    /// Move items to the baseline of their row or column group.
    fn apply_baselines(&mut self, st: &State) {
        let any_baseline = self.laid.iter().any(|l| {
            matches!(l.align_b, AlignValue::Baseline | AlignValue::LastBaseline)
                || matches!(l.align_i, AlignValue::Baseline | AlignValue::LastBaseline)
        });
        if !any_baseline {
            return;
        }
        self.row_bases.clear();
        self.row_bases.resize(st.rows.len(), [NO_BASE; 2]);
        self.col_bases.clear();
        self.col_bases.resize(st.cols.len(), [NO_BASE; 2]);
        for l in &self.laid {
            if matches!(l.align_b, AlignValue::Baseline | AlignValue::LastBaseline) {
                let last = l.align_b == AlignValue::LastBaseline;
                let (row, value) = if last {
                    (l.last_row, l.block - l.last_baseline + l.bm[1])
                } else {
                    (l.row, l.bm[0] + l.baseline)
                };
                merge_base(&mut self.row_bases, row as usize, usize::from(last), value);
            }
            if matches!(l.align_i, AlignValue::Baseline | AlignValue::LastBaseline) {
                let end = l.inline_end_group;
                let col = if end { l.last_col } else { l.col };
                let value = if end {
                    l.inline - l.inline_baseline + l.im[1]
                } else {
                    l.im[0] + l.inline_baseline
                };
                merge_base(&mut self.col_bases, col as usize, usize::from(end), value);
            }
        }
        for l in &mut self.laid {
            if matches!(l.align_b, AlignValue::Baseline | AlignValue::LastBaseline) {
                let last = l.align_b == AlignValue::LastBaseline;
                let row = if last { l.last_row } else { l.row };
                let base = base_at(&self.row_bases, row as usize, usize::from(last));
                if last {
                    l.y = l.area_end - base - l.last_baseline;
                } else {
                    l.y += base - l.baseline - l.bm[0];
                }
            }
            if matches!(l.align_i, AlignValue::Baseline | AlignValue::LastBaseline) {
                let end = l.inline_end_group;
                let col = if end { l.last_col } else { l.col };
                let base = base_at(&self.col_bases, col as usize, usize::from(end));
                if end {
                    l.x = l.area_inline_end - base - l.inline_baseline;
                } else {
                    l.x += base - l.inline_baseline - l.im[0];
                }
            }
        }
    }

    /// Turn the placed items into rects and take the container's own baselines.
    fn finish(&mut self, st: &State) {
        let rtl = st.dir == Direction::Rtl;
        self.margins.reserve(self.laid.len());
        self.rects.reserve(self.laid.len());
        for l in &self.laid {
            self.margins.push(
                LogicalEdges {
                    inline_start: l.im[0],
                    inline_end: l.im[1],
                    block_start: l.bm[0],
                    block_end: l.bm[1],
                }
                .to_physical(st.mode, st.dir),
            );
            let x = if rtl {
                st.width - (l.x + l.rect_width)
            } else {
                l.x
            };
            self.rects.push(PhysicalRect {
                x: x + l.rel_x,
                y: l.y + l.rel_y,
                width: l.rect_width,
                height: l.rect_height,
            });
        }
        if self.laid.is_empty() {
            return;
        }
        let first_row = self.laid.iter().map(|l| l.row).min().unwrap_or(0);
        let last_row = self.laid.iter().map(|l| l.row).max().unwrap_or(0);
        let mut aligned_pos: Option<f32> = None;
        let mut fallback: Option<f32> = None;
        for (i, l) in self
            .laid
            .iter()
            .enumerate()
            .filter(|(_, l)| l.row == first_row)
        {
            let pos = self.rects[i].y + l.baseline;
            if l.align_b == AlignValue::Baseline && !l.auto_bm {
                aligned_pos = Some(aligned_pos.map_or(pos, |v| v.max(pos)));
            }
            fallback.get_or_insert(pos);
        }
        self.first = aligned_pos.or(fallback);
        let mut aligned_pos: Option<f32> = None;
        let mut fallback: Option<f32> = None;
        for (i, l) in self
            .laid
            .iter()
            .enumerate()
            .filter(|(_, l)| l.row == last_row)
        {
            let pos = self.rects[i].y + l.last_baseline;
            if l.align_b == AlignValue::LastBaseline && !l.auto_bm {
                aligned_pos = Some(aligned_pos.map_or(pos, |v| v.max(pos)));
            }
            fallback = Some(pos);
        }
        self.last = aligned_pos.or(fallback);
    }
}
