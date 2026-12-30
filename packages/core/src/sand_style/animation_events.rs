// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Sand twins of `style::transitions`: CSS animation and transition events,
//! with the same elapsed times and ordering as the Stylo-driven version.

use std::collections::{HashMap, HashSet};

use sand::animation_set::{AnimationSet, ElementKey};
use sand::cssom::timing::Phase as SandPhase;
use sand::dom::NodeId;
use sand::properties::{property_meta, PropertyId};
use sand::selectors::PseudoElement;
use wave_dom::flat_tree;
use wave_dom::Document;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
#[repr(u8)]
enum Phase {
    Pending = 1,
    Running = 2,
    Finished = 3,
}

fn phase_at(now: f64, start_time: f64, duration: f64) -> Phase {
    if now >= start_time + duration {
        Phase::Finished
    } else if now >= start_time {
        Phase::Running
    } else {
        Phase::Pending
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Tracked {
    node_id: u32,
    phase: Phase,
    start_time: f64,
    duration: f64,
}

#[derive(Clone, Debug)]
pub(crate) struct TrackedAnimation {
    node_id: u32,
    name: String,
    position: usize,
    rank: usize,
    start_time: f64,
    delay: f64,
    duration: f64,
    total_duration: Option<f64>,
    end_time: Option<f64>,
    paused_elapsed: Option<f64>,
    phase: Phase,
    iteration: f64,
}

pub(crate) type AnimationStates =
    HashMap<(NodeId, Option<PseudoElement>, String, usize), TrackedAnimation>;
pub(crate) type TransitionStates = HashMap<(NodeId, Option<PseudoElement>, PropertyId), Tracked>;

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub(crate) struct TransitionEvent {
    #[serde(rename = "nodeId")]
    pub node_id: u32,
    #[serde(rename = "type")]
    pub kind: &'static str,
    #[serde(rename = "propertyName")]
    pub property_name: String,
    #[serde(rename = "elapsedTime")]
    pub elapsed_time: f64,
    #[serde(
        rename = "pseudoElement",
        serialize_with = "serialize_pseudo",
        skip_serializing_if = "Option::is_none"
    )]
    pub pseudo: Option<PseudoElement>,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub(crate) struct AnimationEvent {
    #[serde(rename = "nodeId")]
    pub node_id: u32,
    #[serde(rename = "type")]
    pub kind: &'static str,
    #[serde(rename = "animationName")]
    pub animation_name: String,
    #[serde(rename = "elapsedTime")]
    pub elapsed_time: f64,
    #[serde(
        rename = "pseudoElement",
        serialize_with = "serialize_pseudo",
        skip_serializing_if = "Option::is_none"
    )]
    pub pseudo: Option<PseudoElement>,
}

fn pseudo_text(pseudo: PseudoElement) -> &'static str {
    match pseudo {
        PseudoElement::Before => "::before",
        PseudoElement::After => "::after",
        PseudoElement::Marker => "::marker",
        PseudoElement::FirstLine => "::first-line",
        PseudoElement::FirstLetter => "::first-letter",
        PseudoElement::Placeholder => "::placeholder",
        PseudoElement::Selection => "::selection",
        PseudoElement::Backdrop => "::backdrop",
        PseudoElement::Slotted => "::slotted",
        PseudoElement::Part => "::part",
        PseudoElement::FileSelectorButton => "::file-selector-button",
        PseudoElement::Cue => "::cue",
        PseudoElement::DetailsContent => "::details-content",
        PseudoElement::TargetText => "::target-text",
        PseudoElement::SearchText => "::search-text",
        PseudoElement::GrammarError => "::grammar-error",
        PseudoElement::SpellingError => "::spelling-error",
        PseudoElement::ViewTransition => "::view-transition",
        PseudoElement::Highlight => "::highlight",
        PseudoElement::Checkmark => "::checkmark",
        PseudoElement::PickerIcon => "::picker-icon",
        PseudoElement::Never => "",
    }
}

fn serialize_pseudo<S: serde::Serializer>(
    pseudo: &Option<PseudoElement>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match pseudo {
        Some(value) => serializer.serialize_str(pseudo_text(*value)),
        None => serializer.serialize_none(),
    }
}

/// Refresh cached document-order ranks of tracked animations after a DOM reorder.
pub(crate) fn refresh_tracked_ranks(doc: &Document, states: &mut AnimationStates) {
    if states.is_empty() {
        return;
    }
    let needed: HashSet<NodeId> = states.keys().map(|key| key.0).collect();
    let ranks = tree_ranks(doc, &needed);
    for (key, tracked) in states.iter_mut() {
        tracked.rank = ranks.get(&key.0).copied().unwrap_or(tracked.rank);
    }
}

/// Twin of `style::transitions::tree_ranks`, walking the Sand flat tree.
pub(crate) fn tree_ranks(doc: &Document, needed: &HashSet<NodeId>) -> HashMap<NodeId, usize> {
    let mut ranks = HashMap::new();
    if needed.is_empty() {
        return ranks;
    }
    let mut counter = 0usize;
    let mut found = 0usize;
    let mut stack = vec![doc.root()];
    while let Some(id) = stack.pop() {
        let slot = NodeId(id.index());
        if needed.contains(&slot) {
            ranks.insert(slot, counter);
            found += 1;
            if found == needed.len() {
                break;
            }
        }
        counter += 1;
        stack.extend(flat_tree::flat_children(doc, id).into_iter().rev());
    }
    ranks
}

/// Whether a Sand node id still names a node connected to the document.
fn in_document(doc: &Document, node: NodeId) -> bool {
    doc.node_slot_generation(node.0)
        .and_then(|generation| wave_dom::NodeId::from_parts(node.0, generation))
        .is_some_and(|id| doc.is_in_document(id))
}

fn live_animations(
    set: &AnimationSet,
    doc: &Document,
    now: f64,
    prev: &AnimationStates,
    need_ranks: bool,
    has_construct_damage: bool,
    mut external_node_id: impl FnMut(NodeId) -> Option<u32>,
) -> (AnimationStates, HashMap<NodeId, usize>) {
    let mut live = HashMap::with_capacity(prev.len());
    let mut known_ranks: HashMap<NodeId, usize> = HashMap::new();
    let mut ranks = HashMap::new();
    if need_ranks {
        let mut needed: HashSet<NodeId> = set
            .animations()
            .filter(|(_, animation)| animation.id.is_none())
            .map(|(key, _)| key.0)
            .collect();
        needed.extend(prev.keys().map(|key| key.0));
        if needed.len() > 1 {
            for (key, tracked) in prev {
                if tracked.rank != usize::MAX {
                    known_ranks.entry(key.0).or_insert(tracked.rank);
                }
            }
            let needs_walk =
                has_construct_damage || needed.iter().any(|node| !known_ranks.contains_key(node));
            if needs_walk {
                ranks = tree_ranks(doc, &needed);
            }
        }
    }
    let mut positions: HashMap<ElementKey, usize> = HashMap::new();
    for (key, animation) in set.animations() {
        if animation.id.is_some() {
            continue;
        }
        if !in_document(doc, key.0) {
            continue;
        }
        let Some(external) = external_node_id(key.0) else {
            continue;
        };
        let position = positions.entry(key).or_insert(0);
        let pos = *position;
        *position += 1;
        let computed = animation.computed(now);
        let timing = &animation.timing;
        let start_time = animation.start_time.unwrap_or(now) + timing.delay;
        let total_duration = timing
            .iterations
            .is_finite()
            .then(|| timing.iterations.max(0.0) * timing.duration);
        let iteration = computed.current_iteration.unwrap_or(0.0);
        let paused_elapsed = animation.hold.map(|_| {
            (iteration + computed.progress.unwrap_or(0.0).max(0.0)).max(0.0) * timing.duration
        });
        let phase = match computed.phase {
            SandPhase::Before => Phase::Pending,
            SandPhase::Active => Phase::Running,
            SandPhase::After => Phase::Finished,
            SandPhase::Idle => Phase::Pending,
        };
        let animation_key = (key.0, key.1, animation.name.clone(), animation.occurrence());
        let cached_rank = prev
            .get(&animation_key)
            .map(|tracked| tracked.rank)
            .filter(|&rank| rank != usize::MAX)
            .or_else(|| known_ranks.get(&key.0).copied())
            .unwrap_or(usize::MAX);
        live.insert(
            animation_key,
            TrackedAnimation {
                node_id: external,
                name: animation.name.clone(),
                position: pos,
                rank: ranks.get(&key.0).copied().unwrap_or(cached_rank),
                start_time,
                delay: timing.delay,
                duration: timing.duration,
                total_duration,
                end_time: total_duration.map(|duration| start_time + duration),
                paused_elapsed,
                phase,
                iteration,
            },
        );
    }
    (live, ranks)
}

type EventOrder = (usize, u8, usize, u32);

fn push_animation_event(
    out: &mut Vec<(EventOrder, AnimationEvent)>,
    pseudo: Option<PseudoElement>,
    animation: &TrackedAnimation,
    kind: &'static str,
    elapsed_time: f64,
) {
    let canceled_first = u8::from(kind != "animationcancel");
    out.push((
        (
            animation.rank,
            canceled_first,
            animation.position,
            animation.node_id,
        ),
        AnimationEvent {
            node_id: animation.node_id,
            kind,
            animation_name: animation.name.clone(),
            elapsed_time,
            pseudo,
        },
    ));
}

fn start_elapsed(animation: &TrackedAnimation) -> f64 {
    (-animation.delay)
        .max(0.0)
        .min(animation.total_duration.unwrap_or(f64::INFINITY))
}

fn emit_start(
    out: &mut Vec<(EventOrder, AnimationEvent)>,
    pseudo: Option<PseudoElement>,
    animation: &TrackedAnimation,
) {
    let elapsed = start_elapsed(animation);
    push_animation_event(out, pseudo, animation, "animationstart", elapsed);
}

fn emit_end(
    out: &mut Vec<(EventOrder, AnimationEvent)>,
    pseudo: Option<PseudoElement>,
    animation: &TrackedAnimation,
) {
    if let Some(elapsed) = animation.total_duration {
        push_animation_event(out, pseudo, animation, "animationend", elapsed);
    }
}

fn retire_animation(
    out: &mut Vec<(EventOrder, AnimationEvent)>,
    pseudo: Option<PseudoElement>,
    animation: &TrackedAnimation,
    now: f64,
) {
    if animation.phase == Phase::Finished {
        return;
    }
    if animation.paused_elapsed.is_none() && animation.end_time.is_some_and(|end| now >= end) {
        emit_end(out, pseudo, animation);
    } else {
        let elapsed = animation
            .paused_elapsed
            .unwrap_or(now - animation.start_time)
            .max(0.0)
            .min(animation.total_duration.unwrap_or(f64::INFINITY));
        push_animation_event(out, pseudo, animation, "animationcancel", elapsed);
    }
}

/// Walk live states against `prev`, calling `visit` for each pair and retirement.
fn advance<K: Eq + std::hash::Hash, T>(
    prev: &mut HashMap<K, T>,
    live: HashMap<K, T>,
    node_of: impl Fn(&T) -> u32,
    mut visit: impl FnMut(&K, Option<&T>, Option<&T>),
) {
    let mut next = HashMap::with_capacity(live.len());
    for (key, current) in live {
        let same = prev
            .get(&key)
            .is_some_and(|previous| node_of(previous) == node_of(&current));
        if !same {
            if let Some(old) = prev.get(&key) {
                visit(&key, Some(old), None);
            }
        }
        let previous = if same { prev.get(&key) } else { None };
        visit(&key, previous, Some(&current));
        next.insert(key, current);
    }
    for (key, previous) in prev.iter() {
        if !next.contains_key(key) {
            visit(key, Some(previous), None);
        }
    }
    *prev = next;
}

/// Twin of `style::transitions::collect_animation_events`.
pub(crate) fn collect_animation_events(
    set: &AnimationSet,
    doc: &Document,
    now: f64,
    prev: &mut AnimationStates,
    need_ranks: bool,
    has_construct_damage: bool,
    out: &mut Vec<AnimationEvent>,
    external_node_id: impl FnMut(NodeId) -> Option<u32>,
) {
    let (live, ranks) = live_animations(
        set,
        doc,
        now,
        prev,
        need_ranks,
        has_construct_damage,
        external_node_id,
    );
    let mut ordered: Vec<(EventOrder, AnimationEvent)> = Vec::new();
    let mut visit = |key: &(NodeId, Option<PseudoElement>, String, usize),
                     previous: Option<&TrackedAnimation>,
                     current: Option<&TrackedAnimation>| {
        let Some(current) = current else {
            let mut old = previous.expect("retire has state").clone();
            old.rank = ranks.get(&key.0).copied().unwrap_or(old.rank);
            retire_animation(&mut ordered, key.1, &old, now);
            return;
        };
        let (phase, iteration) = match previous {
            Some(previous) => (previous.phase, previous.iteration),
            None => (Phase::Pending, current.iteration),
        };
        if phase < Phase::Running && current.phase >= Phase::Running {
            emit_start(&mut ordered, key.1, current);
        }
        if current.phase == Phase::Running && current.iteration > iteration {
            let elapsed = current.iteration * current.duration;
            push_animation_event(&mut ordered, key.1, current, "animationiteration", elapsed);
        }
        if phase != Phase::Finished && current.phase == Phase::Finished {
            emit_end(&mut ordered, key.1, current);
        }
    };
    advance(prev, live, |tracked| tracked.node_id, &mut visit);
    ordered.sort_by_key(|(order, _)| *order);
    out.extend(ordered.into_iter().map(|(_, event)| event));
}

fn push_transition(
    out: &mut Vec<TransitionEvent>,
    node_id: u32,
    kind: &'static str,
    key: &(NodeId, Option<PseudoElement>, PropertyId),
    elapsed_time: f64,
) {
    out.push(TransitionEvent {
        node_id,
        kind,
        property_name: property_meta(key.2).name().to_owned(),
        elapsed_time,
        pseudo: key.1,
    });
}

fn emit_span(
    out: &mut Vec<TransitionEvent>,
    node_id: u32,
    key: &(NodeId, Option<PseudoElement>, PropertyId),
    from: Option<Phase>,
    to: Phase,
    duration: f64,
) {
    let first = from.map_or(Phase::Pending as u8, |p| p as u8 + 1);
    for step in first..=(to as u8) {
        let (kind, elapsed) = match step {
            1 => ("transitionrun", 0.0),
            2 => ("transitionstart", 0.0),
            _ => ("transitionend", duration),
        };
        push_transition(out, node_id, kind, key, elapsed);
    }
}

fn live_transitions(
    set: &AnimationSet,
    doc: &Document,
    now: f64,
    mut external_node_id: impl FnMut(NodeId) -> Option<u32>,
) -> TransitionStates {
    let mut live: TransitionStates = HashMap::new();
    for (key, transition) in set.transitions() {
        if !in_document(doc, key.0) {
            continue;
        }
        let Some(external) = external_node_id(key.0) else {
            continue;
        };
        let map_key = (key.0, key.1, transition.property);
        let duration = transition.duration;
        let entry = live.entry(map_key).or_insert(Tracked {
            node_id: external,
            phase: phase_at(now, transition.start_time, duration),
            start_time: transition.start_time,
            duration,
        });
        if transition.start_time > entry.start_time {
            *entry = Tracked {
                node_id: external,
                phase: phase_at(now, transition.start_time, duration),
                start_time: transition.start_time,
                duration,
            };
        }
    }
    live
}

/// Twin of `style::transitions::collect_events`.
pub(crate) fn collect_events(
    set: &AnimationSet,
    doc: &Document,
    now: f64,
    prev: &mut TransitionStates,
    out: &mut Vec<TransitionEvent>,
    external_node_id: impl FnMut(NodeId) -> Option<u32>,
) {
    let live = live_transitions(set, doc, now, external_node_id);
    let mut visit = |key: &(NodeId, Option<PseudoElement>, PropertyId),
                     previous: Option<&Tracked>,
                     current: Option<&Tracked>| {
        let Some(current) = current else {
            retire(out, key, previous.expect("retire has state"), now);
            return;
        };
        let from = match previous {
            Some(previous) if previous.start_time == current.start_time => Some(previous.phase),
            Some(previous) => {
                retire(out, key, previous, now);
                None
            }
            None => None,
        };
        emit_span(
            out,
            current.node_id,
            key,
            from,
            current.phase,
            current.duration,
        );
    };
    advance(prev, live, |tracked| tracked.node_id, &mut visit);
}

fn retire(
    out: &mut Vec<TransitionEvent>,
    key: &(NodeId, Option<PseudoElement>, PropertyId),
    tracked: &Tracked,
    now: f64,
) {
    if phase_at(now, tracked.start_time, tracked.duration) == Phase::Finished {
        emit_span(
            out,
            tracked.node_id,
            key,
            Some(tracked.phase),
            Phase::Finished,
            tracked.duration,
        );
    } else {
        let active = (now - tracked.start_time).clamp(0.0, tracked.duration);
        push_transition(out, tracked.node_id, "transitioncancel", key, active);
    }
}

#[cfg(test)]
mod tests;
