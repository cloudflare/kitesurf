// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
//     https://opensource.org/licenses/Apache-2.0

//! The line names and the room for tracks that a grid gives to an item that is a subgrid.

use super::*;

/// The line names of a grid, and its writing mode.
#[derive(Clone, Copy)]
pub(super) struct ParentLines<'a> {
    pub(super) style: &'a BoxStyle,
    pub(super) mode: WritingMode,
    pub(super) dir: Direction,
    pub(super) cols: &'a [Vec<String>],
    pub(super) rows: &'a [Vec<String>],
}

/// The first track of an item and the number of tracks it spans, on each axis of its parent.
#[derive(Clone, Copy)]
pub(super) struct Lines {
    pub(super) col: (usize, usize),
    pub(super) row: (usize, usize),
}

/// The inherited line names of one subgrid. They are gone once this value is dropped.
pub(super) struct LentNames<'a> {
    names: &'a RefCell<FxHashMap<(BoxId, bool), Vec<Vec<String>>>>,
    id: BoxId,
    before: [Option<Option<Vec<Vec<String>>>>; 2],
}

impl Drop for LentNames<'_> {
    fn drop(&mut self) {
        let mut map = self.names.borrow_mut();
        for (rows, before) in [false, true].into_iter().zip(&mut self.before) {
            match before.take() {
                Some(Some(names)) => map.insert((self.id, rows), names),
                Some(None) => map.remove(&(self.id, rows)),
                None => None,
            };
        }
    }
}

/// Lend the names of the lines that `id` covers. Only its subgridded axes take any.
pub(super) fn lend_names<'a>(
    table: &'a RefCell<FxHashMap<(BoxId, bool), Vec<Vec<String>>>>,
    id: BoxId,
    style: &BoxStyle,
    parent: ParentLines<'_>,
    lines: Lines,
) -> LentNames<'a> {
    let lend = |list: &GridTrackList, own_axis: Axis| {
        if !matches!(list, GridTrackList::Subgrid) {
            return None;
        }
        let (axis, reversed) = map_axis(
            parent.mode,
            parent.dir,
            style.writing_mode,
            style.direction,
            own_axis,
        );
        let (names, (start, span)) = match axis {
            Axis::Columns => (parent.cols, lines.col),
            Axis::Rows => (parent.rows, lines.row),
        };
        let mut sliced = slice_line_names(names, parent.style, axis, start, span);
        if reversed {
            sliced.reverse();
        }
        let key = (id, own_axis == Axis::Rows);
        Some(table.borrow_mut().insert(key, sliced))
    };
    let before = [
        lend(style.grid_template_columns(), Axis::Columns),
        lend(style.grid_template_rows(), Axis::Rows),
    ];
    LentNames {
        names: table,
        id,
        before,
    }
}

/// The track sizes of a grid, with its column gap and its row gap.
#[derive(Clone, Copy)]
pub(super) struct ParentTracks<'a> {
    pub(super) cols: &'a [f32],
    pub(super) rows: &'a [f32],
    pub(super) gaps: (f32, f32),
}

/// The constraints to measure an item with while no track has a size. A subgrid still gets the
/// number of its tracks.
pub(super) fn unsized_tracks<'a>(
    style: &BoxStyle,
    parent: ParentLines<'_>,
    lines: Lines,
    gaps: (f32, f32),
    space: &'a ConstraintSpace,
) -> Cow<'a, ConstraintSpace> {
    let (cols, rows) = (&[][..], &[][..]);
    placed_tracks(
        style,
        parent,
        lines,
        ParentTracks { cols, rows, gaps },
        space,
    )
}

/// The constraints to measure a placed item with. A subgrid gets the tracks that it covers.
pub(super) fn placed_tracks<'a>(
    style: &BoxStyle,
    parent: ParentLines<'_>,
    lines: Lines,
    tracks: ParentTracks<'_>,
    space: &'a ConstraintSpace,
) -> Cow<'a, ConstraintSpace> {
    let slice = |list: &GridTrackList, own_axis: Axis| {
        if !matches!(list, GridTrackList::Subgrid) {
            return None;
        }
        let (axis, reversed) = map_axis(
            parent.mode,
            parent.dir,
            style.writing_mode,
            style.direction,
            own_axis,
        );
        let ((start, span), sizes, gutter) = match axis {
            Axis::Columns => (lines.col, tracks.cols, tracks.gaps.0),
            Axis::Rows => (lines.row, tracks.rows, tracks.gaps.1),
        };
        let size_of = |index: usize| sizes.get(start + index).copied().unwrap_or(0.0);
        let mut track_sizes: Vec<f32> = (0..span.max(1)).map(size_of).collect();
        if reversed {
            track_sizes.reverse();
        }
        Some(SubgridTracks {
            track_sizes,
            gutter,
        })
    };
    let cols = slice(style.grid_template_columns(), Axis::Columns);
    let rows = slice(style.grid_template_rows(), Axis::Rows);
    if cols.is_none() && rows.is_none() {
        return Cow::Borrowed(space);
    }
    let mut space = space.clone();
    space.set_subgrid_cols(cols.or(space.subgrid_cols.clone()));
    space.set_subgrid_rows(rows.or(space.subgrid_rows.clone()));
    Cow::Owned(space)
}
