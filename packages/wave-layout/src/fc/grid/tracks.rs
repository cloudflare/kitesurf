// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Building grid tracks from track definitions.

use std::ops::Range;

use crate::context::SubgridTracks;
use crate::style_extract::{layout_length, GridTrackList, TrackSize};

use super::{expanded_tracks, finite, percent_length, Sizing, Track, AUTO_TRACK};

#[allow(clippy::too_many_arguments)]
fn auto_def(
    auto: &[TrackSize],
    grid_index: usize,
    offset: usize,
    explicit_defs: usize,
) -> &TrackSize {
    let index = if grid_index < offset {
        grid_index
    } else {
        grid_index.saturating_sub(offset.saturating_add(explicit_defs))
    };
    if auto.is_empty() {
        return &AUTO_TRACK;
    }
    auto.get(index % auto.len()).unwrap_or(&AUTO_TRACK)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn tracks(
    list: &GridTrackList,
    auto: &[TrackSize],
    count: usize,
    offset: usize,
    explicit: usize,
    basis: Option<f32>,
    max_basis: Option<f32>,
    min_basis: Option<f32>,
    inherited: Option<&SubgridTracks>,
    gap: f32,
) -> Vec<Track> {
    if matches!(list, GridTrackList::Subgrid) {
        if let Some(parent) = inherited {
            return parent
                .track_sizes
                .iter()
                .enumerate()
                .map(|(start, v)| Track {
                    start,
                    ..inherited_track(*v)
                })
                .collect();
        }
    }
    let expanded = expanded_tracks(list, basis, max_basis, min_basis, gap);
    let defs = expanded.as_slice();
    (0..count)
        .map(|i| {
            let def = i
                .checked_sub(offset)
                .filter(|n| *n < explicit)
                .and_then(|n| defs.get(n))
                .unwrap_or_else(|| auto_def(auto, i, offset, defs.len()));
            Track::new(def, basis, i)
        })
        .collect()
}

fn def_at<'d>(
    defs: &'d [TrackSize],
    auto: &'d [TrackSize],
    offset: usize,
    i: usize,
) -> &'d TrackSize {
    i.checked_sub(offset)
        .and_then(|n| defs.get(n))
        .unwrap_or_else(|| auto_def(auto, i, offset, defs.len()))
}

pub(crate) fn tracks_from_defs(
    defs: &[TrackSize],
    auto: &[TrackSize],
    count: usize,
    offset: usize,
    basis: Option<f32>,
) -> Vec<Track> {
    (0..count)
        .map(|i| Track::new(def_at(defs, auto, offset, i), basis, i))
        .collect()
}
pub(crate) fn is_flexible(t: &Track) -> bool {
    matches!(t.max, Sizing::Fr(_))
}
impl Track {
    pub(super) fn new(size: &TrackSize, basis: Option<f32>, start: usize) -> Self {
        let min = min_func(size, basis);
        let max = max_func(size, basis);
        let base = if let Sizing::Fixed(v) = min { v } else { 0.0 };
        let limit = match max {
            Sizing::Fixed(v) => v.max(base),
            _ => base,
        };
        let fr = if let Sizing::Fr(v) = max {
            v.max(0.0)
        } else {
            0.0
        };
        Self {
            base,
            limit,
            open_limit: matches!(
                max,
                Sizing::Auto | Sizing::MinContent | Sizing::MaxContent | Sizing::FitContent(_)
            ),
            min,
            max,
            fr,
            stretch: matches!(max, Sizing::Auto),
            start,
            count: 1,
        }
    }

    /// The total of a value that each of the equal tracks has.
    pub(super) fn times(&self, value: f32) -> f32 {
        value * self.count as f32
    }
}

pub(super) fn track_total(tracks: &[Track]) -> usize {
    tracks.iter().map(|t| t.count).sum()
}

pub(super) fn base_total(tracks: &[Track]) -> f32 {
    tracks.iter().map(|t| t.times(t.base)).sum()
}

/// The entries that hold the grid tracks from `start` to `end`. An item edge always
/// starts an entry.
pub(crate) fn covered(tracks: &[Track], start: usize, end: usize) -> Range<usize> {
    let entry = |line: usize| match tracks.get(line) {
        Some(track) if track.start == line => line,
        _ => tracks.partition_point(|track| track.start < line),
    };
    let first = entry(start);
    first..entry(end).max(first)
}
fn fixed(value: f32) -> Track {
    let v = finite(value);
    Track {
        base: v,
        limit: v,
        open_limit: false,
        min: Sizing::Fixed(v),
        max: Sizing::Fixed(v),
        fr: 0.0,
        stretch: false,
        start: 0,
        count: 1,
    }
}
/// A subgrid's edge insets may exceed its edge track. The negative remainder keeps the tracks
/// after it at the parent's positions.
fn inherited_track(value: f32) -> Track {
    let size = if value.is_finite() { value } else { 0.0 };
    Track {
        base: size,
        limit: size,
        min: Sizing::Fixed(size),
        max: Sizing::Fixed(size),
        ..fixed(0.0)
    }
}
/// The column of an item in a subgrid that only takes over the rows of its grid.
#[derive(Clone)]
pub(crate) struct OwnColumn {
    pub(super) track: TrackSize,
    /// The smallest and the largest width of the item.
    pub(super) content: (f32, f32),
}

impl OwnColumn {
    pub(super) fn width(&self, available: f32) -> f32 {
        let (least, most) = self.content;
        let basis = Some(available);
        let base = match min_func(&self.track, basis) {
            Sizing::Fixed(size) => size.max(0.0),
            Sizing::MaxContent => most.max(least),
            _ => least,
        };
        match max_func(&self.track, basis) {
            Sizing::Fixed(size) => size.max(0.0),
            Sizing::MaxContent => most.max(base),
            Sizing::MinContent => base.max(least),
            Sizing::Fr(_) => available.max(base),
            _ => most.min(available).max(base),
        }
    }
}

fn min_func(s: &TrackSize, b: Option<f32>) -> Sizing {
    match s {
        TrackSize::Px(v) => Sizing::Fixed(finite(*v)),
        TrackSize::Percent(v) => b.map_or(Sizing::Auto, |basis| {
            Sizing::Fixed(finite(percent_length(basis, *v)))
        }),
        TrackSize::Calc { px, pct } => {
            if *pct != 0.0 && b.is_none() {
                Sizing::Auto
            } else {
                Sizing::Fixed(finite(layout_length(px + b.unwrap_or(0.0) * pct)))
            }
        }
        TrackSize::Math(math) => b.map_or(Sizing::Auto, |basis| {
            Sizing::Fixed(finite(math.resolve(basis)))
        }),
        TrackSize::Fr(_) | TrackSize::Auto | TrackSize::FitContent(_) => Sizing::Auto,
        TrackSize::MinContent => Sizing::MinContent,
        TrackSize::MaxContent => Sizing::MaxContent,
        TrackSize::MinMax(a, _) => min_func(a, b),
    }
}
fn max_func(s: &TrackSize, b: Option<f32>) -> Sizing {
    match s {
        TrackSize::Px(v) => Sizing::Fixed(finite(*v)),
        TrackSize::Percent(v) => b.map_or(Sizing::Auto, |basis| {
            Sizing::Fixed(finite(percent_length(basis, *v)))
        }),
        TrackSize::Calc { px, pct } => {
            if *pct != 0.0 && b.is_none() {
                Sizing::Auto
            } else {
                Sizing::Fixed(finite(layout_length(px + b.unwrap_or(0.0) * pct)))
            }
        }
        TrackSize::Math(math) => b.map_or(Sizing::Auto, |basis| {
            Sizing::Fixed(finite(math.resolve(basis)))
        }),
        TrackSize::Fr(v) => Sizing::Fr(finite(*v)),
        TrackSize::Auto => Sizing::Auto,
        TrackSize::MinContent => Sizing::MinContent,
        TrackSize::MaxContent => Sizing::MaxContent,
        TrackSize::MinMax(_, a) => max_func(a, b),
        TrackSize::FitContent(v) => Sizing::FitContent(finite(v.resolve_or_zero(b))),
    }
}
