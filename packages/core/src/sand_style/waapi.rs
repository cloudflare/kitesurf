// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Sand twins of `style::waapi`: keyframe parsing and script animation sampling.

use std::sync::Arc;

use sand::animation_set::{AnimationSet, ElementKey};
use sand::cascade::damage::is_paint_only;
use sand::cssom::animation::KeyframeStop;
use sand::cssom::timing::Timing;
use sand::cssom::DeclarationBlock;
use sand::dom::NodeId;
use sand::limits::StyleLimits;
use sand::properties::{lookup_property, property_meta, shorthand_longhands, PropertyId};
use serde::Deserialize;

pub(crate) use super::animations::{computed_timing, parse_easing, parse_timing, Playback};

/// The animation key of a non-pseudo element node.
pub(crate) fn set_key(node: NodeId) -> ElementKey {
    (node, None)
}

#[derive(Deserialize)]
struct KeyframeIn {
    offset: Option<f64>,
    easing: Option<String>,
    composite: Option<String>,
    #[serde(default)]
    props: Vec<(String, String)>,
}

/// Spread missing offsets as web-animations-1 §5.3.3, then clamp to 0..1.
fn fill_offsets(frames: &mut [KeyframeIn]) {
    let mut computed: Vec<Option<f64>> = frames.iter().map(|f| f.offset).collect();
    if computed.is_empty() {
        return;
    }
    if computed.len() > 1 && computed[0].is_none() {
        computed[0] = Some(0.0);
    }
    let last = computed.len() - 1;
    if computed[last].is_none() {
        computed[last] = Some(1.0);
    }
    let mut prev = 0usize;
    for i in 1..computed.len() {
        let Some(end) = computed[i] else { continue };
        let start = computed[prev].unwrap_or(0.0);
        let span = (i - prev) as f64;
        for j in (prev + 1)..i {
            computed[j] = Some(start + (end - start) * ((j - prev) as f64) / span);
        }
        prev = i;
    }
    for (frame, offset) in frames.iter_mut().zip(computed) {
        frame.offset = offset;
    }
}

fn add_decl(name: &str, value: &str, limits: &StyleLimits, decls: &mut Vec<(String, String)>) {
    let block = DeclarationBlock::parse(&format!("{name}: {value}"), limits);
    for index in 0..block.len() {
        let Some(item) = block.item(index) else {
            continue;
        };
        let Some(text) = block.value(item) else {
            continue;
        };
        decls.retain(|(stored, _)| stored != item);
        decls.push((item.to_owned(), text.into_owned()));
    }
}

/// Twin of `style::waapi::parse_keyframes`; returns what `AnimationSet::set_script` takes.
/// A bad declaration drops only its own property; an invalid easing is an error.
pub(crate) fn parse_keyframes(json: &str) -> Result<Vec<KeyframeStop>, String> {
    let mut frames: Vec<KeyframeIn> = serde_json::from_str(json).map_err(|e| e.to_string())?;
    fill_offsets(&mut frames);
    let limits = StyleLimits::default();
    let mut stops = Vec::with_capacity(frames.len());
    for frame in frames {
        let mut decls = Vec::new();
        for (name, value) in &frame.props {
            add_decl(name, value, &limits, &mut decls);
        }
        if let Some(easing) = &frame.easing {
            parse_easing(easing)?;
            add_decl("animation-timing-function", easing, &limits, &mut decls);
        }
        if let Some(composite) = &frame.composite {
            if !composite.eq_ignore_ascii_case("auto") {
                add_decl("animation-composition", composite, &limits, &mut decls);
            }
        }
        let offset = frame.offset.unwrap_or(0.0).clamp(0.0, 1.0) as f32;
        stops.push(KeyframeStop {
            offset,
            decls: Arc::from(decls),
        });
    }
    Ok(stops)
}

/// Whether animating `id` changes layout; conservative like `cascade::damage`.
fn property_changes_layout(id: PropertyId) -> bool {
    !is_paint_only(property_meta(id).name())
}

fn keyframes_change_layout(keyframes: &[KeyframeStop]) -> bool {
    keyframes.iter().any(|stop| {
        stop.decls.iter().any(|(name, _)| {
            if let Some(id) = lookup_property(name) {
                return property_changes_layout(id);
            }
            shorthand_longhands(name).is_some_and(|(_, longhands)| {
                longhands.iter().any(|&id| property_changes_layout(id))
            })
        })
    })
}

#[cfg(test)]
thread_local! {
    static KEYFRAME_RESOLVES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

struct Effect {
    target: Option<NodeId>,
    raw: u32,
    keyframes: Option<Arc<[KeyframeStop]>>,
    timing: Timing,
    playback: Playback,
    attached: Option<(NodeId, Arc<[KeyframeStop]>)>,
    dirty: bool,
    sampled: Option<Option<f64>>,
    layout: bool,
}

/// Every live `Animation` with a keyframe effect, by id, in composite order.
#[derive(Default)]
pub(crate) struct Waapi {
    effects: Vec<(u32, Effect)>,
    detached: Vec<(u32, NodeId, bool)>,
}

/// One script animation's sampled progress, for the Stylo feed.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ScriptSample {
    pub node: NodeId,
    pub id: u32,
    pub progress: Option<f64>,
}

/// What one sample asks the caller to restyle, what of that needs layout,
/// whether any effect still advances, and the script entries to feed.
#[derive(Default, Debug, PartialEq)]
pub(crate) struct SampleReport {
    pub restyle: Vec<NodeId>,
    pub layout: Vec<NodeId>,
    pub running: bool,
    pub scripts: Vec<ScriptSample>,
    pub removed: Vec<(NodeId, u32)>,
}

fn push_unique(list: &mut Vec<NodeId>, node: NodeId) {
    if !list.contains(&node) {
        list.push(node);
    }
}

impl Waapi {
    fn position(&self, id: u32) -> Result<usize, usize> {
        self.effects
            .binary_search_by_key(&id, |&(effect_id, _)| effect_id)
    }

    fn remove_at(&mut self, index: usize) -> Effect {
        let (id, effect) = self.effects.remove(index);
        if let Some((node, _)) = &effect.attached {
            self.detached.push((id, *node, effect.layout));
        }
        effect
    }

    pub(crate) fn set_effect(
        &mut self,
        id: u32,
        target: Option<NodeId>,
        keyframes_json: &str,
        timing: Timing,
    ) -> Result<(), String> {
        self.set_effect_raw(id, target.map(|node| (node, 0)), keyframes_json, timing)
    }

    /// Like `set_effect`, keeping the Wave node's raw id so a reused slot cannot alias it.
    pub(crate) fn set_effect_raw(
        &mut self,
        id: u32,
        target: Option<(NodeId, u32)>,
        keyframes_json: &str,
        timing: Timing,
    ) -> Result<(), String> {
        let keyframes = target
            .map(|_| parse_keyframes(keyframes_json).map(Arc::from))
            .transpose()?;
        let layout = keyframes.as_deref().is_some_and(keyframes_change_layout);
        let position = self.position(id);
        let playback = match position {
            Ok(index) => self.remove_at(index).playback,
            Err(_) => Playback::default(),
        };
        let at = position.unwrap_or_else(|index| index);
        let (target, raw) = match target {
            Some((node, raw)) => (Some(node), raw),
            None => (None, 0),
        };
        self.effects.insert(
            at,
            (
                id,
                Effect {
                    target,
                    raw,
                    keyframes,
                    timing,
                    playback,
                    attached: None,
                    dirty: false,
                    sampled: None,
                    layout,
                },
            ),
        );
        Ok(())
    }

    pub(crate) fn set_playback(&mut self, id: u32, playback: Playback) {
        if let Ok(index) = self.position(id) {
            let effect = &mut self.effects[index].1;
            effect.playback = playback;
            effect.dirty = true;
        }
    }

    pub(crate) fn remove(&mut self, id: u32) {
        if let Ok(index) = self.position(id) {
            self.remove_at(index);
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.effects.is_empty() && self.detached.is_empty()
    }

    /// The parsed keyframes of effect `id`, when it has a target.
    pub(crate) fn keyframes(&self, id: u32) -> Option<Arc<[KeyframeStop]>> {
        let index = self.position(id).ok()?;
        self.effects[index].1.keyframes.clone()
    }

    /// Twin of `style::waapi::Waapi::sample`: push effects into `set`, restyling
    /// targets whose output changed and laying out only layout-changing properties.
    pub(crate) fn sample(
        &mut self,
        set: &mut AnimationSet,
        now_ms: f64,
        in_document: impl Fn(NodeId) -> bool,
    ) -> SampleReport {
        self.sample_live(set, now_ms, |node, _| in_document(node))
    }

    /// Like `sample`, also rejecting a target whose Wave raw id no longer matches.
    pub(crate) fn sample_live(
        &mut self,
        set: &mut AnimationSet,
        now_ms: f64,
        is_live: impl Fn(NodeId, u32) -> bool,
    ) -> SampleReport {
        let mut report = SampleReport::default();
        for (id, node, layout) in self.detached.drain(..) {
            set.remove_script(set_key(node), id);
            report.removed.push((node, id));
            push_unique(&mut report.restyle, node);
            if layout {
                push_unique(&mut report.layout, node);
            }
        }
        for (id, effect) in self.effects.iter_mut() {
            let (Some(target), Some(keyframes)) = (effect.target, effect.keyframes.clone()) else {
                continue;
            };
            let key = set_key(target);
            if !is_live(target, effect.raw) {
                if effect.attached.take().is_some() {
                    set.remove_script(key, *id);
                    report.removed.push((target, *id));
                }
                continue;
            }
            let local = effect.playback.local_time(now_ms);
            let timing = computed_timing(&effect.timing, local, effect.playback.rate);
            report.scripts.push(ScriptSample {
                node: target,
                id: *id,
                progress: timing.progress,
            });
            let attached = effect
                .attached
                .as_ref()
                .is_some_and(|(n, k)| *n == target && Arc::ptr_eq(k, &keyframes));
            let fresh =
                !attached || effect.dirty || set.script_progress(key, *id, now_ms).is_none();
            if fresh {
                #[cfg(test)]
                KEYFRAME_RESOLVES.with(|count| count.set(count.get() + 1));
                set.set_script(
                    key,
                    *id,
                    &keyframes,
                    effect.timing.clone(),
                    effect.playback.start_epoch_ms,
                    effect.playback.hold_ms,
                    effect.playback.rate,
                );
                effect.attached = Some((target, keyframes));
                effect.dirty = false;
            }
            if fresh || effect.sampled != Some(timing.progress) {
                effect.sampled = Some(timing.progress);
                push_unique(&mut report.restyle, target);
                if effect.layout {
                    push_unique(&mut report.layout, target);
                }
            }
            let playing = effect.playback.hold_ms.is_none()
                && effect.playback.start_epoch_ms.is_some()
                && effect.playback.rate != 0.0;
            let ahead = local.is_some_and(|t| {
                if effect.playback.rate > 0.0 {
                    t < timing.end_time
                } else {
                    t > 0.0
                }
            });
            report.running |= playing && ahead;
        }
        report
    }
}

#[cfg(test)]
mod tests;
