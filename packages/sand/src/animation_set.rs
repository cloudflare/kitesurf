// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Per-element CSS animations, transitions and script animations.

use std::slice::from_ref;

use rustc_hash::FxHashMap;

use crate::computed::{ExtStyle, StylePool};
use crate::cssom::animation::{KeyframeStop, KeyframesRule};
use crate::cssom::easing::Easing;
use crate::cssom::interpolate::interpolate;
use crate::cssom::timing::{Computed, Direction, Fill, Timing};
use crate::cssom::DeclarationBlock;
use crate::dom::NodeId;
use crate::limits::StyleLimits;
use crate::properties::ext::ExtValue;
use crate::properties::{
    lookup_property, lookup_shorthand, property_meta, shorthand_longhands, PropertyId,
};
use crate::selectors::PseudoElement;

pub type ElementKey = (NodeId, Option<PseudoElement>);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TransitionPhase {
    Pending,
    Running,
    Finished,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct KeySample {
    pub key: ElementKey,
    pub animations: Vec<(PropertyId, String)>,
    pub transitions: Vec<(PropertyId, String)>,
}

#[derive(Clone, Debug)]
struct Stop {
    offset: f32,
    easing: Option<Easing>,
    decls: Vec<(PropertyId, String)>,
}

#[derive(Clone, Debug)]
pub struct Animation {
    pub name: String,
    pub id: Option<u32>,
    occurrence: usize,
    pub timing: Timing,
    keyframe_easing: Easing,
    frames: Vec<Stop>,
    pub start_time: Option<f64>,
    pub hold: Option<f64>,
    pub rate: f64,
}

impl Animation {
    pub fn computed(&self, now: f64) -> Computed {
        let local = self
            .hold
            .or_else(|| self.start_time.map(|start| (now - start) * self.rate));
        self.timing.compute(local, self.rate)
    }

    pub fn occurrence(&self) -> usize {
        self.occurrence
    }
}

#[derive(Clone, Debug)]
pub struct Transition {
    pub property: PropertyId,
    pub from: String,
    pub to: String,
    pub easing: Easing,
    pub start_time: f64,
    pub duration: f64,
    reversing_adjusted_start: String,
    reversing_shortening_factor: f64,
}

struct TransitionConfig {
    duration: f64,
    delay: f64,
    easing: Easing,
}

impl Transition {
    fn start(p: PropertyId, from: String, to: &str, cfg: &TransitionConfig, now: f64) -> Self {
        Self {
            property: p,
            from: from.clone(),
            to: to.to_owned(),
            easing: cfg.easing.clone(),
            start_time: now + cfg.delay,
            duration: cfg.duration,
            reversing_adjusted_start: from,
            reversing_shortening_factor: 1.0,
        }
    }

    pub fn phase(&self, now: f64) -> TransitionPhase {
        if now >= self.start_time + self.duration {
            TransitionPhase::Finished
        } else if now >= self.start_time {
            TransitionPhase::Running
        } else {
            TransitionPhase::Pending
        }
    }
}

#[derive(Default)]
struct ElementEntry {
    animations: Vec<Animation>,
    transitions: Vec<Transition>,
}

#[derive(Default)]
pub struct AnimationSet {
    entries: FxHashMap<ElementKey, ElementEntry>,
}

impl AnimationSet {
    pub fn update_css_animations<'a>(
        &mut self,
        key: ElementKey,
        values: &ExtStyle,
        pool: &StylePool,
        keyframes: impl Fn(&str) -> Option<&'a KeyframesRule>,
        now: f64,
    ) {
        let names = computed(values, pool, PropertyId::AnimationName);
        let running = self
            .entries
            .get(&key)
            .is_some_and(|entry| !entry.animations.is_empty());
        if !running && !items(&names).iter().any(|value| name_text(value).is_some()) {
            return;
        }
        let specs = css_specs(values, pool);
        let entry = self.entries.entry(key).or_default();
        let (mut old, mut scripts): (Vec<_>, Vec<_>) = entry
            .animations
            .drain(..)
            .partition(|animation| animation.id.is_none());
        let mut animations = Vec::with_capacity(specs.len());
        for spec in specs {
            let found = old
                .iter()
                .position(|a| a.name == spec.name && a.occurrence == spec.occurrence);
            let rule = keyframes(&spec.name);
            let mut animation = match found {
                Some(index) => {
                    let Some(rule) = rule else {
                        continue;
                    };
                    let mut animation = old.remove(index);
                    animation.frames = resolve_stops(&rule.stops);
                    animation
                }
                None => {
                    let Some(rule) = rule else {
                        continue;
                    };
                    let hold = spec.paused.then_some(0.0);
                    Animation {
                        name: spec.name.clone(),
                        id: None,
                        occurrence: spec.occurrence,
                        timing: spec.timing.clone(),
                        keyframe_easing: spec.easing.clone(),
                        frames: resolve_stops(&rule.stops),
                        start_time: Some(now),
                        hold,
                        rate: 1.0,
                    }
                }
            };
            animation.timing = spec.timing;
            animation.keyframe_easing = spec.easing;
            if spec.paused {
                if animation.hold.is_none() {
                    animation.hold = Some(animation.start_time.map_or(0.0, |start| now - start));
                }
            } else if let Some(hold) = animation.hold.take() {
                animation.start_time = Some(now - hold);
            }
            animations.push(animation);
        }
        entry.animations = animations;
        entry.animations.append(&mut scripts);
        self.prune(key);
    }

    pub fn update_transitions(
        &mut self,
        key: ElementKey,
        old: &[(PropertyId, &str)],
        new: &[(PropertyId, &str)],
        values: &ExtStyle,
        pool: &StylePool,
        now: f64,
    ) {
        let property_value = computed(values, pool, PropertyId::TransitionProperty);
        let properties: &[ExtValue] = if matches!(&property_value, ExtValue::Keyword("none")) {
            &[]
        } else {
            items(&property_value)
        };
        let durations = computed(values, pool, PropertyId::TransitionDuration);
        let delays = computed(values, pool, PropertyId::TransitionDelay);
        let easings = computed(values, pool, PropertyId::TransitionTimingFunction);
        let mut ids: Vec<PropertyId> = Vec::new();
        for &(id, _) in old.iter().chain(new.iter()) {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        if ids.is_empty() && !self.entries.contains_key(&key) {
            return;
        }
        let entry = self.entries.entry(key).or_default();
        for id in ids {
            let index = properties
                .iter()
                .enumerate()
                .rev()
                .find_map(|(index, value)| transition_matches(value, id).then_some(index));
            let Some(index) = index else {
                entry.transitions.retain(|t| t.property != id);
                continue;
            };
            let config = TransitionConfig {
                duration: time_ms(pick(&durations, index)).unwrap_or(0.0).max(0.0),
                delay: time_ms(pick(&delays, index)).unwrap_or(0.0),
                easing: easing_of(pick(&easings, index), pool),
            };
            let existing = entry
                .transitions
                .iter()
                .position(|t| t.property == id)
                .map(|i| entry.transitions.remove(i));
            let updated = update_one(
                existing,
                id,
                lookup_text(old, id),
                lookup_text(new, id),
                &config,
                now,
            );
            if let Some(transition) = updated {
                entry.transitions.push(transition);
            }
        }
        entry
            .transitions
            .retain(|t| new.iter().any(|(id, _)| *id == t.property));
        self.prune(key);
    }
    #[allow(clippy::too_many_arguments)]
    pub fn set_script(
        &mut self,
        key: ElementKey,
        id: u32,
        keyframes: &[KeyframeStop],
        timing: Timing,
        start_time: Option<f64>,
        hold: Option<f64>,
        rate: f64,
    ) {
        let entry = self.entries.entry(key).or_default();
        entry.animations.retain(|a| a.id != Some(id));
        let at = entry
            .animations
            .iter()
            .position(|a| a.id.is_some_and(|a_id| a_id > id))
            .unwrap_or(entry.animations.len());
        let animation = Animation {
            name: String::new(),
            id: Some(id),
            occurrence: 0,
            timing,
            keyframe_easing: Easing::Linear,
            frames: resolve_stops(keyframes),
            start_time,
            hold,
            rate,
        };
        entry.animations.insert(at, animation);
    }

    pub fn remove_script(&mut self, key: ElementKey, id: u32) {
        if let Some(entry) = self.entries.get_mut(&key) {
            entry.animations.retain(|a| a.id != Some(id));
        }
        self.prune(key);
    }

    pub fn remove_node(&mut self, node: NodeId) {
        self.entries.retain(|key, _| key.0 != node);
    }

    pub fn transition_update(
        &self,
        key: ElementKey,
        values: &ExtStyle,
        pool: &StylePool,
        now: f64,
    ) -> Option<Vec<PropertyId>> {
        let running = self.entries.get(&key).is_some_and(|entry| {
            entry
                .transitions
                .iter()
                .any(|t| t.phase(now) != TransitionPhase::Finished)
        });
        let property = computed(values, pool, PropertyId::TransitionProperty);
        let durations = computed(values, pool, PropertyId::TransitionDuration);
        let delays = computed(values, pool, PropertyId::TransitionDelay);
        let active = keyword(&property) != "none"
            && (0..items(&property).len()).any(|index| {
                let duration = time_ms(pick(&durations, index)).unwrap_or(0.0).max(0.0);
                duration + time_ms(pick(&delays, index)).unwrap_or(0.0) > 0.0
            });
        if !running && !active {
            return None;
        }
        let mut targets = Vec::new();
        for value in items(&property) {
            let name = keyword(value);
            if name == "all" {
                for id in crate::properties::longhands() {
                    if transition_matches(value, id) {
                        targets.push(id);
                    }
                }
            } else if let Some((_, longhands)) = shorthand_longhands(name) {
                targets.extend_from_slice(longhands);
            } else if let Some(id) = lookup_property(name).filter(|id| *id != PropertyId::Custom) {
                targets.push(id);
            }
        }
        Some(targets)
    }

    pub fn animations(&self) -> impl Iterator<Item = (ElementKey, &Animation)> {
        self.entries
            .iter()
            .flat_map(|(&key, entry)| entry.animations.iter().map(move |a| (key, a)))
    }

    pub fn transitions(&self) -> impl Iterator<Item = (ElementKey, &Transition)> {
        self.entries
            .iter()
            .flat_map(|(&key, entry)| entry.transitions.iter().map(move |t| (key, t)))
    }

    pub fn sample<'a>(
        &self,
        now: f64,
        base: impl Fn(ElementKey, PropertyId) -> Option<&'a str>,
    ) -> Vec<KeySample> {
        if self.entries.is_empty() {
            return Vec::new();
        }
        let limits = StyleLimits::default();
        let mut out = Vec::new();
        for (&key, entry) in &self.entries {
            let mut sample = KeySample {
                key,
                ..KeySample::default()
            };
            for animation in &entry.animations {
                if let Some(progress) = animation.computed(now).progress {
                    sample.animations.extend(declarations(
                        &animation.frames,
                        progress,
                        &animation.keyframe_easing,
                        |property| base(key, property),
                        &limits,
                    ));
                }
            }
            for transition in &entry.transitions {
                if transition.phase(now) == TransitionPhase::Finished {
                    continue;
                }
                if let Some(text) = transition_value(transition, now, &limits) {
                    sample.transitions.push((transition.property, text));
                }
            }
            if !sample.animations.is_empty() || !sample.transitions.is_empty() {
                out.push(sample);
            }
        }
        out
    }

    /// Progress of script animation `id` on `key` at `now`; None when absent.
    pub fn script_progress(&self, key: ElementKey, id: u32, now: f64) -> Option<Option<f64>> {
        let entry = self.entries.get(&key)?;
        let animation = entry.animations.iter().find(|a| a.id == Some(id))?;
        Some(animation.computed(now).progress)
    }

    /// Properties that animations and transitions on `key` apply at `now`.
    pub fn active_properties(&self, key: ElementKey, now: f64) -> Vec<PropertyId> {
        let Some(entry) = self.entries.get(&key) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for animation in &entry.animations {
            if animation.computed(now).progress.is_none() {
                continue;
            }
            for stop in &animation.frames {
                for (id, _) in &stop.decls {
                    if !out.contains(id) {
                        out.push(*id);
                    }
                }
            }
        }
        for transition in &entry.transitions {
            if transition.phase(now) != TransitionPhase::Finished
                && !out.contains(&transition.property)
            {
                out.push(transition.property);
            }
        }
        out
    }

    fn prune(&mut self, key: ElementKey) {
        if self
            .entries
            .get(&key)
            .is_some_and(|entry| entry.animations.is_empty() && entry.transitions.is_empty())
        {
            self.entries.remove(&key);
        }
    }
}

struct CssSpec {
    name: String,
    occurrence: usize,
    timing: Timing,
    easing: Easing,
    paused: bool,
}

fn css_specs(values: &ExtStyle, pool: &StylePool) -> Vec<CssSpec> {
    let names = computed(values, pool, PropertyId::AnimationName);
    let durations = computed(values, pool, PropertyId::AnimationDuration);
    let delays = computed(values, pool, PropertyId::AnimationDelay);
    let counts = computed(values, pool, PropertyId::AnimationIterationCount);
    let directions = computed(values, pool, PropertyId::AnimationDirection);
    let fills = computed(values, pool, PropertyId::AnimationFillMode);
    let easings = computed(values, pool, PropertyId::AnimationTimingFunction);
    let plays = computed(values, pool, PropertyId::AnimationPlayState);
    let names = items(&names);
    let mut ordinals = vec![0usize; names.len()];
    let mut seen: FxHashMap<&str, usize> = FxHashMap::default();
    for (index, value) in names.iter().enumerate().rev() {
        let Some(name) = name_text(value) else {
            continue;
        };
        let count = seen.entry(name).or_insert(0);
        ordinals[index] = *count;
        *count += 1;
    }
    const DIRECTIONS: [(&str, Direction); 3] = [
        ("reverse", Direction::Reverse),
        ("alternate", Direction::Alternate),
        ("alternate-reverse", Direction::AlternateReverse),
    ];
    const FILLS: [(&str, Fill); 3] = [
        ("forwards", Fill::Forwards),
        ("backwards", Fill::Backwards),
        ("both", Fill::Both),
    ];
    let mut specs = Vec::new();
    for (index, value) in names.iter().enumerate() {
        let Some(name) = name_text(value) else {
            continue;
        };
        let duration = time_ms(pick(&durations, index)).unwrap_or(0.0);
        if duration <= 0.0 {
            continue;
        }
        let delay = time_ms(pick(&delays, index)).unwrap_or(0.0);
        let iterations = match pick(&counts, index) {
            ExtValue::Keyword("infinite") => f64::INFINITY,
            ExtValue::Number(count) => f64::from(*count),
            _ => 1.0,
        };
        let direction =
            pick_named(&DIRECTIONS, pick(&directions, index)).unwrap_or(Direction::Normal);
        let fill = pick_named(&FILLS, pick(&fills, index)).unwrap_or(Fill::None);
        let easing = easing_of(pick(&easings, index), pool);
        let paused = keyword(pick(&plays, index)) == "paused";
        let timing = Timing {
            delay,
            end_delay: 0.0,
            duration,
            iterations,
            iteration_start: 0.0,
            direction,
            fill,
            easing: Easing::Linear,
        };
        specs.push(CssSpec {
            name: name.to_owned(),
            occurrence: ordinals[index],
            timing,
            easing,
            paused,
        });
    }
    specs
}

fn pick_named<T: Copy>(table: &[(&str, T)], value: &ExtValue) -> Option<T> {
    let name = keyword(value);
    table
        .iter()
        .find(|(key, _)| *key == name)
        .map(|(_, result)| *result)
}

fn transition_matches(value: &ExtValue, id: PropertyId) -> bool {
    let target = keyword(value);
    let name = property_meta(id).name();
    target == name
        || shorthand_longhands(target).is_some_and(|(_, longhands)| longhands.contains(&id))
        || (target == "all"
            && id != PropertyId::Custom
            && !name.starts_with("animation-")
            && !name.starts_with("transition-"))
}

fn update_one(
    existing: Option<Transition>,
    p: PropertyId,
    old: Option<&str>,
    new: Option<&str>,
    cfg: &TransitionConfig,
    now: f64,
) -> Option<Transition> {
    let (Some(old), Some(new)) = (old, new) else {
        return None;
    };
    let combined = cfg.duration + cfg.delay;
    if let Some(t) = existing {
        if t.to == new {
            return Some(t);
        }
        if t.phase(now) != TransitionPhase::Finished {
            let current =
                transition_value(&t, now, &StyleLimits::default()).unwrap_or_else(|| t.to.clone());
            if current == new || combined <= 0.0 {
                return None;
            }
            if t.reversing_adjusted_start == new {
                let progress = if t.duration > 0.0 {
                    ((now - t.start_time) / t.duration).clamp(0.0, 1.0)
                } else {
                    1.0
                };
                let eased = t.easing.output(progress, false);
                let old_factor = t.reversing_shortening_factor;
                let factor = ((eased * old_factor) + (1.0 - old_factor))
                    .abs()
                    .clamp(0.0, 1.0);
                let start_time = if cfg.delay >= 0.0 {
                    now + cfg.delay
                } else {
                    now + factor * cfg.delay
                };
                return Some(Transition {
                    property: p,
                    from: current,
                    to: new.to_owned(),
                    easing: cfg.easing.clone(),
                    start_time,
                    duration: cfg.duration * factor,
                    reversing_adjusted_start: t.to,
                    reversing_shortening_factor: factor,
                });
            }
            return Some(Transition::start(p, current, new, cfg, now));
        }
    }
    if old == new || combined <= 0.0 {
        return None;
    }
    Some(Transition::start(p, old.to_owned(), new, cfg, now))
}

fn transition_value(transition: &Transition, now: f64, limits: &StyleLimits) -> Option<String> {
    let progress = if transition.duration <= 0.0 {
        1.0
    } else {
        ((now - transition.start_time) / transition.duration).clamp(0.0, 1.0)
    };
    let eased = transition.easing.output(progress, false);
    interpolate(
        transition.property,
        &transition.from,
        &transition.to,
        eased,
        limits,
    )
}

fn resolve_stops(source: &[KeyframeStop]) -> Vec<Stop> {
    let limits = StyleLimits::default();
    let mut stops = Vec::with_capacity(source.len());
    for stop in source {
        let mut easing = None;
        let mut decls = Vec::new();
        for (name, value) in stop.decls.iter() {
            if name.eq_ignore_ascii_case("animation-timing-function") {
                easing = Easing::parse(value, &limits);
            } else if let Some(id) = lookup_property(name) {
                if id != PropertyId::Custom && !is_control(id) {
                    set_decl(&mut decls, id, value.clone());
                }
            } else if lookup_shorthand(name).is_some() {
                expand_stop_shorthand(name, value, &limits, &mut decls);
            }
        }
        stops.push(Stop {
            offset: stop.offset,
            easing,
            decls,
        });
    }
    stops.sort_by(|a, b| a.offset.total_cmp(&b.offset));
    stops
}

fn set_decl(decls: &mut Vec<(PropertyId, String)>, id: PropertyId, value: String) {
    decls.retain(|(property, _)| *property != id);
    decls.push((id, value));
}

fn expand_stop_shorthand(
    name: &str,
    value: &str,
    limits: &StyleLimits,
    decls: &mut Vec<(PropertyId, String)>,
) {
    let block = DeclarationBlock::parse(&format!("{name}: {value}"), limits);
    for index in 0..block.len() {
        let Some(item) = block.item(index) else {
            continue;
        };
        let Some(id) = lookup_property(item) else {
            continue;
        };
        if id == PropertyId::Custom || is_control(id) {
            continue;
        }
        if let Some(text) = block.value(item) {
            set_decl(decls, id, text.into_owned());
        }
    }
}

fn declarations<'a>(
    stops: &[Stop],
    progress: f64,
    default: &Easing,
    base: impl Fn(PropertyId) -> Option<&'a str>,
    limits: &StyleLimits,
) -> Vec<(PropertyId, String)> {
    let mut properties: Vec<PropertyId> = Vec::new();
    for stop in stops {
        for (id, _) in &stop.decls {
            if !properties.contains(id) {
                properties.push(*id);
            }
        }
    }
    let mut out = Vec::new();
    for property in properties {
        let mut keyed: Vec<(f64, String, Easing)> = Vec::new();
        for stop in stops {
            let Some((_, value)) = stop.decls.iter().find(|(id, _)| *id == property) else {
                continue;
            };
            let offset = f64::from(stop.offset);
            let easing = stop.easing.clone().unwrap_or_else(|| default.clone());
            if keyed.last().is_some_and(|(last, _, _)| *last == offset) {
                keyed.pop();
            }
            keyed.push((offset, value.clone(), easing));
        }
        if keyed.is_empty() {
            continue;
        }
        if keyed[0].0 > 0.0 {
            let Some(text) = base(property) else {
                continue;
            };
            keyed.insert(0, (0.0, text.to_owned(), default.clone()));
        }
        if keyed.last().is_some_and(|(last, _, _)| *last < 1.0) {
            let Some(text) = base(property) else {
                continue;
            };
            keyed.push((1.0, text.to_owned(), default.clone()));
        }
        let text = if progress <= 0.0 {
            keyed[0].1.clone()
        } else if progress >= 1.0 {
            keyed[keyed.len() - 1].1.clone()
        } else {
            let index = keyed
                .iter()
                .rposition(|(offset, _, _)| *offset <= progress)
                .unwrap_or(0);
            let (from, from_text, easing) = &keyed[index];
            let Some((to, to_text, _)) = keyed.get(index + 1) else {
                out.push((property, from_text.clone()));
                continue;
            };
            let local = if *to <= *from {
                1.0
            } else {
                (progress - *from) / (*to - *from)
            };
            let Some(text) = interpolate(
                property,
                from_text,
                to_text,
                easing.output(local, false),
                limits,
            ) else {
                continue;
            };
            text
        };
        out.push((property, text));
    }
    out
}

fn computed(values: &ExtStyle, pool: &StylePool, id: PropertyId) -> ExtValue {
    if let Ok(index) = values.0.binary_search_by_key(&id, |(id, _)| *id) {
        return values.0[index].1.clone();
    }
    crate::properties::ext::initial_value(pool, id).unwrap_or(ExtValue::Keyword("none"))
}

fn items(value: &ExtValue) -> &[ExtValue] {
    match value {
        ExtValue::List { items, .. } => items,
        other => from_ref(other),
    }
}

fn pick(value: &ExtValue, index: usize) -> &ExtValue {
    let list = items(value);
    list.get(index % list.len().max(1)).unwrap_or(value)
}

fn keyword(value: &ExtValue) -> &str {
    match value {
        ExtValue::Keyword(text) => text,
        ExtValue::Ident(text) | ExtValue::Str(text) => text,
        _ => "",
    }
}

fn name_text(value: &ExtValue) -> Option<&str> {
    match value {
        ExtValue::Ident(text) | ExtValue::Str(text) => Some(text),
        _ => None,
    }
}

fn time_ms(value: &ExtValue) -> Option<f64> {
    match value {
        ExtValue::Time(seconds) => Some(f64::from(*seconds) * 1000.0),
        _ => None,
    }
}

fn easing_of(value: &ExtValue, pool: &StylePool) -> Easing {
    let mut text = String::new();
    value.write(pool, &mut text);
    Easing::parse(&text, &StyleLimits::default()).unwrap_or(Easing::Linear)
}

fn lookup_text<'a>(list: &[(PropertyId, &'a str)], id: PropertyId) -> Option<&'a str> {
    list.iter()
        .find(|(property, _)| *property == id)
        .map(|(_, text)| *text)
}

fn is_control(id: PropertyId) -> bool {
    let name = property_meta(id).name();
    name.starts_with("animation-") || name.starts_with("transition-")
}

#[cfg(test)]
mod tests;
