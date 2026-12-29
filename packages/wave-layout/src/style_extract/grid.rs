// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Grid track, line and area style types.
use std::sync::OnceLock;

use thin_vec::ThinVec;

use super::length::LengthPct;

/// Grid track sizing function.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum TrackSize {
    Px(f32),
    Percent(f32),
    Calc {
        px: f32,
        pct: f32,
    },
    /// A `min()`, `max()` or `clamp()` that depends on a percentage.
    Math(LengthPct),
    Fr(f32),
    #[default]
    Auto,
    MinContent,
    MaxContent,
    MinMax(Box<TrackSize>, Box<TrackSize>),
    FitContent(LengthPct),
}

/// Grid line placement.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum GridLine {
    #[default]
    Auto,
    Line(i16),
    Span(u16),
}

/// Grid template track list.
#[derive(Clone, Debug, PartialEq, Hash)]
pub enum GridTrackList {
    Tracks(ThinVec<TrackSize>),
    AutoRepeat {
        auto_fit: bool,
        before: ThinVec<TrackSize>,
        repeated: ThinVec<TrackSize>,
        after: ThinVec<TrackSize>,
    },
    Subgrid,
}

impl Default for GridTrackList {
    fn default() -> Self {
        Self::Tracks(ThinVec::new())
    }
}

#[cfg(target_pointer_width = "32")]
const _: () = assert!(std::mem::size_of::<GridTrackList>() == 16);

/// One named grid area, with 1-based start/end line ranges.
#[derive(Clone, Debug, PartialEq, Hash)]
pub struct GridArea {
    pub name: String,
    pub col_start: u32,
    pub col_end: u32,
    pub row_start: u32,
    pub row_end: u32,
}

/// Line names for one grid axis, kept per repeat group until expanded.
#[derive(Clone, Debug, Default, PartialEq, Hash)]
pub struct GridLineNameList {
    pub auto_repeat: bool,
    pub auto_fit: bool,
    pub subgrid: bool,
    pub before: Vec<Vec<String>>,
    pub repeated: Vec<Vec<String>>,
    pub after: Vec<Vec<String>>,
}

/// A named grid line placement with an optional occurrence number or span.
#[derive(Clone, Debug, PartialEq, Hash)]
pub struct NamedGridLine {
    pub name: String,
    pub line_num: i16,
    pub is_span: bool,
}

/// Cold grid metadata kept out of line to keep [`BoxStyle`] small.
#[derive(Clone, Debug, Default, PartialEq, Hash)]
pub struct GridRareStyle {
    pub template_columns: GridTrackList,
    pub template_rows: GridTrackList,
    pub auto_column: TrackSize,
    pub auto_row: TrackSize,
    pub column_line: (GridLine, GridLine),
    pub row_line: (GridLine, GridLine),
    pub col_names: GridLineNameList,
    pub row_names: GridLineNameList,
    pub areas: Vec<GridArea>,
    /// Columns and rows of the area template, counting cells that name no area.
    pub area_extent: (u16, u16),
    pub auto_columns: Vec<TrackSize>,
    pub auto_rows: Vec<TrackSize>,
    pub col_start: Option<NamedGridLine>,
    pub col_end: Option<NamedGridLine>,
    pub row_start: Option<NamedGridLine>,
    pub row_end: Option<NamedGridLine>,
}

pub(super) fn empty_grid_track_list() -> &'static GridTrackList {
    static EMPTY: OnceLock<GridTrackList> = OnceLock::new();
    EMPTY.get_or_init(GridTrackList::default)
}

pub(super) fn auto_track_size() -> &'static TrackSize {
    static AUTO: OnceLock<TrackSize> = OnceLock::new();
    AUTO.get_or_init(|| TrackSize::Auto)
}
