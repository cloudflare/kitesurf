// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Wrappers that feed Sand's animation and transition events to the DOM event queue.

use crate::sand_style::animation_events::{
    collect_animation_events as sand_collect_animation_events,
    collect_events as sand_collect_events,
};
pub(crate) use crate::sand_style::animation_events::{
    AnimationEvent, AnimationStates, TransitionEvent, TransitionStates,
};
use wave_dom::Document;

pub(crate) fn refresh_tracked_ranks(doc: &Document, states: &mut AnimationStates) {
    crate::sand_style::animation_events::refresh_tracked_ranks(doc, states);
}

pub(crate) fn collect_animation_events(
    doc: &Document,
    now: f64,
    prev: &mut AnimationStates,
    need_ranks: bool,
    has_construct_damage: bool,
    out: &mut Vec<AnimationEvent>,
    mut external_node_id: impl FnMut(usize) -> Option<u32>,
) {
    let set = doc.sand_animations();
    let map = |node: sand::dom::NodeId| {
        let wave = crate::style::waapi::wave_node(doc, node)?;
        external_node_id(wave.raw() as usize)
    };
    let first = out.len();
    sand_collect_animation_events(
        &set,
        doc,
        now * 1000.0,
        prev,
        need_ranks,
        has_construct_damage,
        out,
        map,
    );
    for event in &mut out[first..] {
        event.elapsed_time /= 1000.0;
    }
}

pub(crate) fn collect_events(
    doc: &Document,
    now: f64,
    prev: &mut TransitionStates,
    out: &mut Vec<TransitionEvent>,
    mut external_node_id: impl FnMut(usize) -> Option<u32>,
) {
    let set = doc.sand_animations();
    let map = |node: sand::dom::NodeId| {
        let wave = crate::style::waapi::wave_node(doc, node)?;
        external_node_id(wave.raw() as usize)
    };
    let first = out.len();
    sand_collect_events(&set, doc, now * 1000.0, prev, out, map);
    for event in &mut out[first..] {
        event.elapsed_time /= 1000.0;
    }
}
