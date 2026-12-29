// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Twins of the Web Animations timing helpers and the transition phase and
//! occurrence helpers, plus the queries the tick loop needs from a Sand
//! `AnimationSet`.

use std::collections::HashMap;

use sand::animation_set::{AnimationSet, TransitionPhase};
use sand::cssom::easing::Easing;
use sand::cssom::timing::{Computed, Direction, Fill, Phase, Timing};
use sand::dom::NodeId;
use sand::limits::StyleLimits;

/// Twin of `style::waapi::parse_easing`.
pub(crate) fn parse_easing(text: &str) -> Result<Easing, String> {
    Easing::parse(text, &StyleLimits::default())
        .ok_or_else(|| format!("'{text}' is not a valid value for easing"))
}

/// Twin of `style::waapi::parse_timing`; `timing` is
/// `[delay, endDelay, duration, iterations, iterationStart, direction, fill]` in ms.
pub(crate) fn parse_timing(timing: &[f64], easing: &str) -> Result<Timing, String> {
    let &[delay, end_delay, duration, iterations, iteration_start, direction, fill] = timing else {
        return Err("effect timing needs 7 fields".into());
    };
    let direction = match direction as u8 {
        1 => Direction::Reverse,
        2 => Direction::Alternate,
        3 => Direction::AlternateReverse,
        _ => Direction::Normal,
    };
    let fill = match fill as u8 {
        1 => Fill::Forwards,
        2 => Fill::Backwards,
        3 => Fill::Both,
        _ => Fill::None,
    };
    Ok(Timing {
        delay,
        end_delay,
        duration,
        iterations,
        iteration_start,
        direction,
        fill,
        easing: parse_easing(easing)?,
    })
}

/// Twin of `style::waapi::computed_timing`.
pub(crate) fn computed_timing(t: &Timing, local_time: Option<f64>, rate: f64) -> Computed {
    t.compute(local_time, rate)
}

/// Twin of `style::waapi::Playback`.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Playback {
    pub start_epoch_ms: Option<f64>,
    pub hold_ms: Option<f64>,
    pub rate: f64,
}

impl Playback {
    pub(crate) fn local_time(&self, now_ms: f64) -> Option<f64> {
        self.hold_ms.or_else(|| {
            self.start_epoch_ms
                .map(|start| (now_ms - start) * self.rate)
        })
    }
}

/// Twin of `style::transitions::phase_at`.
pub(crate) fn phase_at(now: f64, start_time: f64, duration: f64) -> TransitionPhase {
    if now >= start_time + duration {
        TransitionPhase::Finished
    } else if now >= start_time {
        TransitionPhase::Running
    } else {
        TransitionPhase::Pending
    }
}

/// Twin of `style::transitions::occurrence_ordinals`; duplicate names count
/// from the end, because CSS matches duplicates right to left.
pub(crate) fn occurrence_ordinals<'a>(animations: impl IntoIterator<Item = &'a str>) -> Vec<usize> {
    let animations: Vec<&str> = animations.into_iter().collect();
    let mut seen: HashMap<&str, usize> = HashMap::new();
    let mut ordinals = vec![0; animations.len()];
    for (index, name) in animations.iter().enumerate().rev() {
        let count = seen.entry(*name).or_insert(0);
        ordinals[index] = *count;
        *count += 1;
    }
    ordinals
}

/// Whether any animation or transition of `set` still changes as the clock
/// advances, so the isolate must keep resolving.
pub(crate) fn needs_ticks(set: &AnimationSet, now: f64) -> bool {
    let ticking = set.animations().any(|(_, animation)| {
        let moving =
            animation.hold.is_none() && animation.start_time.is_some() && animation.rate != 0.0;
        let phase = animation.computed(now).phase;
        moving && matches!(phase, Phase::Before | Phase::Active)
    });
    ticking
        || set
            .transitions()
            .any(|(_, transition)| transition.phase(now) != TransitionPhase::Finished)
}

/// The nodes (first seen, animations before transitions) with an animation
/// or transition that is not finished at `now`.
pub(crate) fn active_nodes(set: &AnimationSet, now: f64) -> Vec<NodeId> {
    let mut nodes: Vec<NodeId> = Vec::new();
    let mut push = |node: NodeId| {
        if !nodes.contains(&node) {
            nodes.push(node);
        }
    };
    for (key, animation) in set.animations() {
        let phase = animation.computed(now).phase;
        if matches!(phase, Phase::Before | Phase::Active) {
            push(key.0);
        }
    }
    for (key, transition) in set.transitions() {
        if transition.phase(now) != TransitionPhase::Finished {
            push(key.0);
        }
    }
    nodes
}

#[cfg(test)]
mod tests;
