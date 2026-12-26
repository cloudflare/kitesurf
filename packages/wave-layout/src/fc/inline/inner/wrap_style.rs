// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Second line-breaking pass for `text-wrap-style: balance` and `pretty`.

use super::super::baseline::AlignGroup;
use super::{
    after_end_edges, item_width_soa, make_plans, Alignment, ExclusionSpace, LineFloat, Plan,
    PlanInput, TextWrapStyle, FIT_SLACK,
};

const SEARCH_STEPS: u32 = 24;
/// Longer blocks are not balanced.
const MAX_BALANCED_LINES: usize = 6;
/// Lines at the end of a block that change to give its last line more than one word.
const PRETTY_LINES: usize = 4;
/// Places to break in those lines beyond which they stay as they are.
const MAX_PRETTY_STOPS: usize = 256;

/// Redistribute the lines of a block that asks to balance them or to avoid an orphan.
pub(super) fn apply(
    input: PlanInput<'_>,
    alignment: &mut Alignment,
    floats: &mut [LineFloat],
    exclusions: &mut ExclusionSpace,
    plans: &mut Vec<Plan>,
) {
    if input.style.text_wrap == TextWrapStyle::Auto
        || input.inline <= 0.0
        || !floats.is_empty()
        || !exclusions.is_empty()
    {
        return;
    }
    let lines = plans.iter().filter(|plan| plan.visible).count();
    if lines <= 1 {
        return;
    }
    if input.style.text_wrap == TextWrapStyle::Pretty {
        if let Some(ends) = ends_without_orphan(input, plans) {
            let input = PlanInput {
                line_ends: &ends,
                ..input
            };
            let mut trial_alignment = Alignment::default();
            trial_lines(
                input,
                &mut trial_alignment,
                alignment.groups(),
                input.inline,
                plans,
            );
        }
        return;
    }
    if lines > MAX_BALANCED_LINES {
        return;
    }
    if let Some(mut balanced) = narrowest_width(input, alignment, lines) {
        // The lines still align in the whole width of the block.
        let band = plans[0].band;
        for plan in &mut balanced {
            plan.band = band;
        }
        *plans = balanced;
    }
}

/// The least number of words in lines that are changed for the sake of the last one.
const MIN_PRETTY_WORDS: usize = 4;

/// A last line of one short word is as bad as this much more of squared free space.
const ORPHAN_COST: f32 = 50_000.0;

/// The items at which the lines have to end so that the last one is not a single word: the breaks
/// that leave the least room in the last lines. `None` if it has more words or cannot get them.
fn ends_without_orphan(input: PlanInput<'_>, plans: &[Plan]) -> Option<Vec<usize>> {
    let last = plans.iter().rposition(|plan| plan.visible)?;
    let before = plans[..last].iter().rev().take_while(|plan| plan.wrapped);
    let first = last - before.take(PRETTY_LINES - 1).count();
    let end = plans[last].end;
    let stops = line_stops(input, plans[first].start, end)?;
    let is_orphan = stops[..stops.len() - 1].iter().all(|stop| {
        let before = input.items.get(plans[last].start..stop.item);
        !before.is_some_and(|items| items.iter().any(|item| item.visible(input.edges)))
    });
    if first == last || !is_orphan || stops.len() <= MIN_PRETTY_WORDS {
        return None;
    }
    let room = |line: usize| input.inline - plans[first + line].indent + FIT_SLACK;
    let lines = last - first;
    let word = stops[stops.len() - 1].width_from(&stops[stops.len() - 2]);
    if word * 3.0 >= room(lines) - FIT_SLACK {
        return None;
    }
    // What the lines cost as they are.
    let mut cost_now = 0.0;
    let mut start = 0;
    for line in 0..lines {
        let line_end = plans[first + line].end;
        let at = stops
            .partition_point(|stop| stop.item < line_end)
            .min(stops.len() - 1);
        let left = room(line) - stops[at].width_from(&stops[start]);
        cost_now += left * left;
        start = at;
    }
    // The least cost of the lines before each stop, and the stop where the last of them starts.
    let count = stops.len();
    let mut costs = vec![f32::INFINITY; count];
    costs[0] = 0.0;
    let mut next = vec![f32::INFINITY; count];
    let mut starts = vec![0usize; lines * count];
    for line in 0..lines {
        next.fill(f32::INFINITY);
        let from = &mut starts[line * count..(line + 1) * count];
        for (start, &cost) in costs
            .iter()
            .enumerate()
            .filter(|(_, cost)| cost.is_finite())
        {
            for (at, stop) in stops.iter().enumerate().skip(start + 1) {
                let left = room(line) - stop.width_from(&stops[start]);
                if left < 0.0 {
                    break;
                }
                let total = cost + left * left;
                if total < next[at] {
                    (next[at], from[at]) = (total, start);
                }
            }
        }
        std::mem::swap(&mut costs, &mut next);
    }
    let whole = stops.last()?;
    let fits = |at: &usize| whole.width_from(&stops[*at]) <= room(lines);
    let candidates = (0..stops.len().saturating_sub(2)).filter(fits);
    let mut at = candidates.min_by(|&a, &b| costs[a].total_cmp(&costs[b]))?;
    if !costs[at].is_finite() || costs[at] > cost_now + ORPHAN_COST {
        return None;
    }
    let mut ends: Vec<usize> = plans.iter().map(|plan| plan.end).collect();
    for line in (0..lines).rev() {
        ends[first + line] = stops[at].item;
        at = starts[line * count + at];
    }
    Some(ends)
}

/// A place where a line can end: the item after it, the width up to it and the space before it.
struct Stop {
    item: usize,
    width: f32,
    tail: f32,
}

impl Stop {
    fn width_from(&self, start: &Self) -> f32 {
        self.width - self.tail - start.width
    }
}

/// The places from `start` to `end` where a line can end, or `None` when there are too many.
fn line_stops(input: PlanInput<'_>, start: usize, end: usize) -> Option<Vec<Stop>> {
    let (items, pool, atomics, edges) = (input.items, input.parts_pool, input.atomics, input.edges);
    let mut stops = vec![Stop {
        item: start,
        width: 0.0,
        tail: 0.0,
    }];
    let mut width = 0.0;
    let mut has_content = false;
    for index in start..end {
        let item = &items[index];
        width += item_width_soa(
            item,
            width,
            pool,
            atomics,
            edges,
            index,
            input.advances,
            input.flags,
        );
        has_content |= item.visible(edges);
        if index + 1 < end && !item.break_after(input.wrap, atomics, edges) {
            continue;
        }
        let (after, close) = after_end_edges(items, pool, edges, index + 1);
        if stops.len() > MAX_PRETTY_STOPS {
            return None;
        }
        if after >= end && index + 1 != end {
            continue;
        }
        let stop = Stop {
            item: after,
            width: width + close,
            tail: item.trailing(),
        };
        // A space of its own after a box stays on the line of the box.
        match stops
            .last_mut()
            .filter(|last| !has_content && last.item > start)
        {
            Some(last) => {
                *last = Stop {
                    tail: last.tail + stop.width - last.width,
                    ..stop
                }
            }
            None => stops.push(stop),
        }
        has_content = false;
    }
    Some(stops)
}

fn narrowest_width(input: PlanInput<'_>, alignment: &Alignment, lines: usize) -> Option<Vec<Plan>> {
    let groups = alignment.groups();
    let mut low = 0.0f32;
    let mut high = input.inline;
    let mut found: Option<Vec<Plan>> = None;
    let mut plans = Vec::new();
    let mut trial_alignment = Alignment::default();
    for _ in 0..SEARCH_STEPS {
        let mid = (low + high) * 0.5;
        let count = trial_lines(input, &mut trial_alignment, groups, mid, &mut plans);
        if count <= lines {
            high = mid;
            if count == lines {
                found = Some(plans.clone());
            }
        } else {
            low = mid;
        }
    }
    let count = trial_lines(input, &mut trial_alignment, groups, high, &mut plans);
    if count == lines {
        return Some(plans);
    }
    found
}

fn trial_lines(
    input: PlanInput<'_>,
    alignment: &mut Alignment,
    groups: &[AlignGroup],
    inline: f32,
    plans: &mut Vec<Plan>,
) -> usize {
    alignment.clear();
    alignment.restore(groups);
    let mut exclusions = ExclusionSpace::new();
    let mut floats: [LineFloat; 0] = [];
    let mut trial = input;
    trial.inline = inline;
    make_plans(trial, alignment, &mut floats[..], &mut exclusions, plans);
    plans.iter().filter(|plan| plan.visible).count()
}
