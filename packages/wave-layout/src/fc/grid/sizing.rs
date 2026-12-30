// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The CSS Grid track sizing algorithm.

use std::ops::Range;

use crate::style_extract::AlignValue;

use super::{
    base_total, covered, is_flexible, track_total, Axis, Item, ItemSet, Sizing, Track, EPSILON,
};

fn skipped_axis(i: &Item, axis: Axis) -> bool {
    match axis {
        Axis::Columns => i.skip_cols,
        Axis::Rows => i.skip_rows,
    }
}
pub(crate) fn size_tracks(
    mut tracks: Vec<Track>,
    items: ItemSet<'_>,
    axis: Axis,
    gap: f32,
    available: Option<f32>,
    intrinsic_max: bool,
    align: AlignValue,
) -> Vec<f32> {
    for i in items
        .items
        .iter()
        .chain(items.extra.iter())
        .filter(|i| span_of(i, axis) == 1 && !skipped_axis(i, axis))
    {
        let start = start_of(i, axis);
        let entry = covered(&tracks, start, start + 1).start;
        if let Some(t) = tracks.get_mut(entry) {
            update_single(t, i, axis, intrinsic_max, available.is_some());
        }
    }
    let total = track_total(&tracks);
    let next_span = |last: usize| {
        items
            .items
            .iter()
            .chain(items.extra.iter())
            .filter(|i| !skipped_axis(i, axis))
            .map(|i| span_of(i, axis))
            .filter(|&span| span > last && span <= total)
            .min()
    };
    let mut last_span = 1;
    while let Some(span) = next_span(last_span) {
        last_span = span;
        let mut spans: Vec<(Range<usize>, f32, f32, bool)> = Vec::new();
        for i in items
            .items
            .iter()
            .chain(items.extra.iter())
            .filter(|i| span_of(i, axis) == span && !skipped_axis(i, axis))
        {
            let start = start_of(i, axis);
            let end = start.saturating_add(span).min(total);
            if start >= end {
                continue;
            }
            let range = covered(&tracks, start, end);
            let own = &tracks[range.clone()];
            let (mut min, max) = contribution_of(i, axis);
            let gaps = gap * (end - start - 1) as f32;
            let has_flex = own.iter().any(is_flexible);
            let fixed_max = own.iter().all(|t| matches!(t.max, Sizing::Fixed(_)));
            if let (Some(edges), true) = (automatic_minimum(i, axis), fixed_max) {
                let maxima = own
                    .iter()
                    .map(|t| match t.max {
                        Sizing::Fixed(v) => t.times(v),
                        _ => 0.0,
                    })
                    .sum::<f32>();
                min = min.min(maxima + gaps).max(edges);
            }
            let zero = automatic_minimum(i, axis);
            let floor = item_floor(i, axis, own);
            let min_contrib = match floor {
                Some(floor) if available.is_some() => floor.min(min),
                _ if has_flex && available.is_some() => zero.unwrap_or(min),
                _ => min,
            };
            spans.push((
                range,
                (min_contrib - gaps).max(0.0),
                (max - gaps).max(0.0),
                has_flex,
            ));
        }
        // The four steps of the spec, each across every item of the span.
        let of_kind = |flex: bool| spans.iter().filter(move |item| item.3 == flex);
        let minimums = |flex| of_kind(flex).map(|item| (item.0.clone(), item.1));
        let maximums = |flex| of_kind(flex).map(|item| (item.0.clone(), item.2));
        grow_together(&mut tracks, minimums(true), grow_flex_base);
        grow_together(&mut tracks, minimums(false), |own, required| {
            grow_base(own, required, |t| !matches!(t.min, Sizing::Fixed(_)))
        });
        if intrinsic_max {
            grow_together(&mut tracks, maximums(true), grow_flex_limit);
        }
        grow_together(&mut tracks, maximums(false), |own, required| {
            grow_base(own, required, |t| matches!(t.min, Sizing::MaxContent))
        });
        grow_together(&mut tracks, minimums(false), |own, required| {
            grow_limit(own, required, intrinsic_max, |t| {
                matches!(
                    t.max,
                    Sizing::MinContent | Sizing::MaxContent | Sizing::Auto | Sizing::FitContent(_)
                )
            })
        });
        grow_together(&mut tracks, maximums(false), |own, required| {
            grow_limit(own, required, intrinsic_max, |t| {
                matches!(
                    t.max,
                    Sizing::MaxContent | Sizing::Auto | Sizing::FitContent(_)
                )
            })
        });
    }
    for t in &mut tracks {
        if let Sizing::Fixed(max) = t.max {
            if let Sizing::Fixed(min) = t.min {
                t.base = t.base.min(max.max(min));
            }
        }
        t.limit = t.limit.max(t.base);
    }
    let Some(available) = available else {
        if intrinsic_max {
            let fraction = tracks
                .iter()
                .filter(|t| is_flexible(t) && t.limit.is_finite())
                .map(|t| t.limit / t.fr.max(1.0))
                .fold(0.0_f32, f32::max);
            for t in &mut tracks {
                if is_flexible(t) {
                    t.base = t.base.max(fraction * t.fr);
                } else {
                    t.base = t.base.max(t.limit);
                }
            }
        }
        return base_sizes(&tracks, total);
    };
    maximize(&mut tracks, gap, available);
    expand_fr(&mut tracks, gap, available);
    if matches!(align, AlignValue::Normal | AlignValue::Stretch) {
        stretch(&mut tracks, gap, available);
    }
    base_sizes(&tracks, total)
}

fn base_sizes(tracks: &[Track], total: usize) -> Vec<f32> {
    let mut sizes = Vec::with_capacity(total);
    for track in tracks {
        sizes.resize(sizes.len() + track.count, track.base);
    }
    sizes
}
/// The item's least size over tracks that all take an automatic minimum.
fn item_floor(item: &Item, axis: Axis, tracks: &[Track]) -> Option<f32> {
    let automatic = tracks
        .iter()
        .all(|t| matches!(t.min, Sizing::Auto | Sizing::Fixed(_)));
    let floor = match axis {
        Axis::Columns => item.contribution.floor_i,
        Axis::Rows => item.contribution.floor_b,
    };
    floor.filter(|_| automatic)
}
fn automatic_minimum(item: &Item, axis: Axis) -> Option<f32> {
    match axis {
        Axis::Columns => item.contribution.zero_min_i,
        Axis::Rows => item.contribution.zero_min_b,
    }
}
fn update_single(t: &mut Track, item: &Item, axis: Axis, intrinsic_max: bool, definite: bool) {
    let (mut min, max) = contribution_of(item, axis);
    if let (true, Some(floor)) = (definite, item_floor(item, axis, std::slice::from_ref(t))) {
        let group = if axis == Axis::Columns {
            item.contribution.baseline_i
        } else {
            0.0
        };
        min = min.min(floor.max(group));
    }
    // A fixed maximum limits an automatic minimum, but not below the item's own edges.
    if let (Some(edges), Sizing::Auto, Sizing::Fixed(limit)) =
        (automatic_minimum(item, axis), &t.min, &t.max)
    {
        min = min.min(limit.max(0.0)).max(edges);
    }
    update(t, (min, max), intrinsic_max);
}
fn update(t: &mut Track, (min, max): (f32, f32), intrinsic: bool) {
    let base = match t.min {
        Sizing::Fixed(_) => t.base,
        Sizing::MaxContent => max,
        _ => min,
    };
    t.base = t.base.max(base);
    let limit = match t.max {
        Sizing::Fixed(v) => v,
        Sizing::Auto | Sizing::MaxContent => max,
        Sizing::MinContent => min,
        Sizing::FitContent(v) => max.min(v),
        Sizing::Fr(_) if intrinsic => max,
        Sizing::Fr(_) => f32::INFINITY,
    };
    if matches!(t.max, Sizing::Fr(_)) && !intrinsic {
        t.limit = f32::INFINITY;
    } else if t.open_limit {
        t.limit = limit.max(t.base);
        t.open_limit = false;
    } else {
        t.limit = t.limit.max(limit).max(t.base);
    }
}
fn base_room(t: &Track) -> f32 {
    if t.open_limit || matches!(t.max, Sizing::Fr(_)) {
        f32::INFINITY
    } else {
        (t.limit - t.base).max(0.0)
    }
}
/// Room past the growth limit once every track is full. A fixed maximum caps the contribution
/// of an automatic minimum only.
fn unfreeze_room(t: &Track) -> f32 {
    match (&t.min, &t.max) {
        (Sizing::Auto, Sizing::Fixed(v)) => (v - t.base).max(0.0),
        _ => f32::INFINITY,
    }
}
/// Fills tracks toward required by water-filling extra over eligible tracks.
/// Each share is weighted per grid track and capped by room; with redistribute the leftover
/// from capped tracks is spread over the rest. fallback gives room once none is left.
#[allow(clippy::too_many_arguments)]
fn waterfill(
    ts: &mut [Track],
    mut extra: f32,
    passes: usize,
    min_room: f32,
    eligible: impl Fn(&Track) -> bool,
    weight: impl Fn(&Track) -> f32,
    room_of: impl Fn(&Track) -> f32,
    fallback_of: impl Fn(&Track) -> f32,
    mut apply: impl FnMut(&mut Track, f32),
) -> f32 {
    for _ in 0..passes {
        if extra <= EPSILON {
            return extra;
        }
        let mut total: f32 = ts
            .iter()
            .filter(|t| eligible(t) && room_of(t) > min_room)
            .map(|t| t.times(weight(t)))
            .sum();
        let mut use_fallback = false;
        if total <= 0.0 {
            use_fallback = true;
            total = ts
                .iter()
                .filter(|t| eligible(t) && fallback_of(t) > min_room)
                .map(|t| t.times(weight(t)))
                .sum();
        }
        if total <= 0.0 {
            return extra;
        }
        let share = extra / total;
        let mut distributed = 0.0;
        for t in ts.iter_mut() {
            if !eligible(t) {
                continue;
            }
            let room = if use_fallback {
                fallback_of(t)
            } else {
                room_of(t)
            };
            if room <= min_room {
                continue;
            }
            let amount = (share * weight(t)).min(room);
            if amount <= 0.0 {
                continue;
            }
            apply(t, amount);
            distributed += t.times(amount);
        }
        if distributed <= EPSILON && passes > 1 {
            return extra;
        }
        extra -= distributed;
    }
    extra
}
/// Grow the tracks of every item from the same starting sizes and keep the largest result of each
/// track, so that the order of the items does not matter.
/// <https://drafts.csswg.org/css-grid-2/#planned-increase>
fn grow_together(
    tracks: &mut [Track],
    items: impl Iterator<Item = (Range<usize>, f32)>,
    grow: impl Fn(&mut [Track], f32),
) {
    let mut items = items.peekable();
    let Some((range, required)) = items.next() else {
        return;
    };
    if items.peek().is_none() {
        grow(&mut tracks[range], required);
        return;
    }
    let before = tracks.to_vec();
    let mut own = Vec::new();
    for (range, required) in std::iter::once((range, required)).chain(items) {
        own.clear();
        own.extend_from_slice(&before[range.clone()]);
        grow(&mut own, required);
        for (track, grown) in tracks[range].iter_mut().zip(&own) {
            track.base = track.base.max(grown.base);
            if track.open_limit && !grown.open_limit {
                track.limit = grown.limit;
                track.open_limit = false;
            } else if track.open_limit == grown.open_limit {
                track.limit = track.limit.max(grown.limit);
            }
        }
    }
}
fn grow_base(ts: &mut [Track], required: f32, eligible: impl Fn(&Track) -> bool) {
    let extra = required - base_total(ts);
    if extra <= EPSILON {
        return;
    }
    let passes = ts.len();
    waterfill(
        ts,
        extra,
        passes,
        EPSILON,
        &eligible,
        |_| 1.0,
        base_room,
        unfreeze_room,
        |t, amount| {
            t.base += amount;
            t.limit = t.limit.max(t.base);
        },
    );
}
fn grow_limit(ts: &mut [Track], required: f32, intrinsic: bool, eligible: impl Fn(&Track) -> bool) {
    let used = ts
        .iter()
        .map(|t| t.times(if t.open_limit { t.base } else { t.limit }))
        .sum::<f32>();
    let extra = required - used;
    if extra <= EPSILON {
        return;
    }
    let cap = |t: &Track| growth_cap(t, intrinsic);
    let extra = waterfill(
        ts,
        extra,
        1,
        0.0,
        |t| eligible(t) && t.open_limit,
        |_| 1.0,
        |t| (cap(t) - t.base).max(0.0),
        |_| 0.0,
        |t, amount| {
            t.limit = t.base + amount;
            t.open_limit = false;
        },
    )
    .max(0.0);
    let passes = ts.len();
    waterfill(
        ts,
        extra,
        passes,
        0.0,
        &eligible,
        |_| 1.0,
        |t| (cap(t) - t.limit).max(0.0),
        |_| 0.0,
        |t, amount| t.limit += amount,
    );
}
fn grow_flex_base(ts: &mut [Track], required: f32) {
    let extra = required - base_total(ts);
    if extra <= EPSILON {
        return;
    }
    let eligible = |t: &Track| matches!(t.max, Sizing::Fr(_)) && !matches!(t.min, Sizing::Fixed(_));
    let factors: f32 = ts
        .iter()
        .filter(|t| eligible(t))
        .map(|t| t.times(t.fr))
        .sum();
    let weight = |t: &Track| if factors > 0.0 { t.fr } else { 1.0 };
    waterfill(
        ts,
        extra,
        1,
        0.0,
        &eligible,
        weight,
        |_| f32::INFINITY,
        |_| 0.0,
        |t, amount| {
            t.base += amount;
            if !t.open_limit {
                t.limit = t.limit.max(t.base);
            }
        },
    );
}
fn grow_flex_limit(ts: &mut [Track], required: f32) {
    let used = ts
        .iter()
        .map(|t| {
            t.times(if matches!(t.max, Sizing::Fr(_)) && !t.open_limit {
                t.limit
            } else {
                t.base
            })
        })
        .sum::<f32>();
    let extra = required - used;
    if extra <= EPSILON {
        return;
    }
    let eligible = |t: &Track| matches!(t.max, Sizing::Fr(_)) && growth_cap(t, true) > t.limit;
    let factors: f32 = ts
        .iter()
        .filter(|t| eligible(t))
        .map(|t| t.times(t.fr))
        .sum();
    let weight = |t: &Track| if factors > 0.0 { t.fr } else { 1.0 };
    waterfill(
        ts,
        extra,
        1,
        0.0,
        &eligible,
        weight,
        |t| (growth_cap(t, true) - t.limit).max(0.0),
        |_| 0.0,
        |t, amount| t.limit += amount,
    );
}

fn growth_cap(t: &Track, intrinsic: bool) -> f32 {
    match t.max {
        Sizing::Auto | Sizing::MinContent | Sizing::MaxContent => f32::INFINITY,
        Sizing::FitContent(v) => v,
        Sizing::Fixed(v) => v,
        Sizing::Fr(_) if intrinsic => f32::INFINITY,
        Sizing::Fr(_) => t.limit,
    }
}
fn maximize(ts: &mut [Track], gap: f32, avail: f32) {
    let mut extra = avail - base_total(ts) - gap * track_total(ts).saturating_sub(1) as f32;
    for _ in 0..ts.len() {
        if extra <= EPSILON {
            return;
        }
        let n: usize = ts
            .iter()
            .filter(|t| !is_flexible(t) && t.limit > t.base)
            .map(|t| t.count)
            .sum();
        if n == 0 {
            return;
        }
        let share = extra / n as f32;
        let mut used = 0.0;
        for t in ts
            .iter_mut()
            .filter(|t| !is_flexible(t) && t.limit > t.base)
        {
            let d = share.min(t.limit - t.base);
            t.base += d;
            used += t.times(d);
        }
        if used <= EPSILON {
            return;
        }
        extra -= used;
    }
}
fn expand_fr(ts: &mut [Track], gap: f32, avail: f32) {
    let gaps = gap * track_total(ts).saturating_sub(1) as f32;
    let mut frozen = vec![false; ts.len()];
    for _ in 0..ts.len() {
        let factors = ts
            .iter()
            .enumerate()
            .filter(|(i, t)| !frozen[*i] && is_flexible(t) && t.fr > 0.0)
            .map(|(_, t)| t.times(t.fr))
            .sum::<f32>();
        if factors <= 0.0 {
            return;
        }
        let fixed = ts
            .iter()
            .enumerate()
            .filter(|(i, t)| frozen[*i] || !is_flexible(t) || t.fr <= 0.0)
            .map(|(_, t)| t.times(t.base))
            .sum::<f32>();
        let unit = (avail - gaps - fixed).max(0.0) / factors.max(1.0);
        let mut changed = false;
        for (i, t) in ts.iter_mut().enumerate() {
            if frozen[i] || !is_flexible(t) || t.fr <= 0.0 {
                continue;
            }
            let target = unit * t.fr;
            if t.base > target {
                t.base = t.base.max(target);
                frozen[i] = true;
                changed = true;
            }
        }
        if !changed {
            for (i, t) in ts.iter_mut().enumerate() {
                if !frozen[i] && is_flexible(t) && t.fr > 0.0 {
                    t.base = (unit * t.fr).max(t.base);
                }
            }
            return;
        }
    }
}
pub(super) fn stretch(ts: &mut [Track], gap: f32, avail: f32) {
    let used = base_total(ts) + gap * track_total(ts).saturating_sub(1) as f32;
    let n: usize = ts.iter().filter(|t| t.stretch).map(|t| t.count).sum();
    if n > 0 && avail > used {
        let share = (avail - used) / n as f32;
        for t in ts.iter_mut().filter(|t| t.stretch) {
            t.base += share;
        }
    }
}
pub(crate) fn rows_are_fixed(item: &Item, tracks: &[Track]) -> bool {
    let start = item.y;
    let rows = covered(tracks, start, start.saturating_add(item.row.span));
    !rows.is_empty()
        && tracks[rows]
            .iter()
            .all(|t| matches!(t.min, Sizing::Fixed(_)) && matches!(t.max, Sizing::Fixed(_)))
}
fn span_of(i: &Item, a: Axis) -> usize {
    if a == Axis::Columns {
        i.col.span
    } else {
        i.row.span
    }
}
fn start_of(i: &Item, a: Axis) -> usize {
    if a == Axis::Columns {
        i.x
    } else {
        i.y
    }
}
fn contribution_of(i: &Item, a: Axis) -> (f32, f32) {
    if a == Axis::Columns {
        let group = i.contribution.baseline_i;
        (
            i.contribution.min_i.max(group),
            i.contribution.max_i.max(group),
        )
    } else {
        (i.contribution.min_b, i.contribution.max_b)
    }
}
