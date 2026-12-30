// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Web Animations API (WAAPI) and CSS animation bindings.

use std::cell::RefCell;

use cssparser::{Parser, SourceLocation};
use style::animation::{
    Animation, AnimationSetKey, AnimationState, ElementAnimationSet, KeyframesIterationState,
    ScriptAnimation,
};
use style::context::QuirksMode;
use style::dom::OpaqueNode;
use style::invalidation::element::restyle_hints::RestyleHint;
use style::parser::{Parse, ParserContext};
use style::properties::declaration_block::{Importance, parse_one_declaration_into};
use style::properties::longhands::animation_direction::computed_value::single_value::T as AnimationDirection;
use style::properties::{
    PropertyDeclarationBlock, PropertyDeclarationId, PropertyId, SourcePropertyDeclaration,
};
use style::servo_arc::Arc;
use style::stylesheets::keyframes_rule::{
    Keyframe, KeyframePercentage, KeyframeSelectors, KeyframesAnimation,
};
use style::stylesheets::{CssRuleType, Origin, UrlExtraData};
use style::values::computed::TimingFunction as ComputedTimingFunction;
use style::values::generics::easing::BeforeFlag;
use style::values::specified::TimingFunction;
use style_traits::ParsingMode;
use wave_dom::{Document, NodeId};
use wind::error::{ErrorKind, JsError};
use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::{Vm, get_element, own_enumerable_keys};
use crate::state::{
    WaveWindState, install_accessor, install_ctor, install_data, install_method, make_js_array,
    make_proto, type_error, with_state, with_state_mut,
};
use crate::strings::with_js_str;

use super::helpers::{
    arg, arg_f64, bool_of, child_proto, ctor_illegal, declare_hidden_proto, f64_of, get_internal,
    get_prop, global_proto, hidden_proto, install_to_string_tag, make_plain_object,
    make_plain_object_with_proto, noop_method, resolved_promise, set_internal, str_of, str_value,
    wrap_node,
};

pub(super) fn doc_get_animations(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    animations_array(vm, host, None)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Direction {
    Normal,
    Reverse,
    Alternate,
    AlternateReverse,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Fill {
    None,
    Forwards,
    Backwards,
    Both,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Before,
    Active,
    After,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CssAction {
    Cancel,
    Play,
    Pause,
    Finish,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WaapiAction {
    Cancel,
    Play,
    Pause,
    Finish,
}

struct Timing {
    delay: f64,
    end_delay: f64,
    duration: f64,
    iterations: f64,
    iteration_start: f64,
    direction: Direction,
    fill: Fill,
    easing: ComputedTimingFunction,
}

struct ComputedTiming {
    end_time: f64,
    progress: Option<f64>,
}

#[derive(Clone, Copy, Default)]
struct Playback {
    start_ms: Option<f64>,
    hold_ms: Option<f64>,
    rate: f64,
}

struct ScriptEffect {
    id: u32,
    target: NodeId,
    keyframes: Arc<KeyframesAnimation>,
    timing: Timing,
    playback: Playback,
    canceled: bool,
}

struct CssRun {
    node_raw: i32,
    pseudo: i32,
    name: String,
    playing: bool,
    start_ms: f64,
    progress: f64,
}

#[derive(Default)]
struct AnimRuntime {
    timer_id: Option<u32>,
    next_effect_id: u32,
    effects: Vec<ScriptEffect>,
    css: Vec<CssRun>,
}

thread_local! {
    static ANIM: RefCell<AnimRuntime> = RefCell::new(AnimRuntime::default());
}

pub(crate) fn reset_animations() {
    ANIM.with(|cell| *cell.borrow_mut() = AnimRuntime::default());
}

struct KeyframeInput {
    offset: Option<f32>,
    easing: Option<String>,
    props: Vec<(String, String)>,
}

struct CssAnimData {
    node_raw: i32,
    pseudo: i32,
    name: String,
    end_time: f64,
    play_state: &'static str,
}

struct TransitionAnimData {
    node_raw: i32,
    pseudo: i32,
    name: String,
    end_time: f64,
    play_state: &'static str,
}

struct WaapiAnimData {
    id: i32,
    node_raw: i32,
    end_time: f64,
    play_state: &'static str,
}

struct AnimSpec<'a> {
    kind: i32,
    node_raw: i32,
    pseudo: i32,
    name: &'a str,
    id: i32,
    end_time: f64,
    play_state: &'a str,
    timing: Value,
    keyframes: Value,
}

pub(super) fn animate_element(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    keyframes: Value,
    options: Value,
) -> Result<Value, JsError> {
    let timing = parse_timing(vm, host, options)?;
    let frames = read_keyframes(vm, host, keyframes);
    let now_ms = with_state(|s| s.timers.now_ms);
    let end_time = computed_timing(&timing, None, 1.0).end_time;
    let id = ANIM.with(|cell| {
        let mut rt = cell.borrow_mut();
        rt.next_effect_id = rt.next_effect_id.wrapping_add(1).max(1);
        rt.next_effect_id
    });
    let built_keyframes = with_state_mut(|s| {
        let doc = &mut s.page.doc;
        prune_stale_effects(doc);
        build_keyframes(doc, &frames)
    })
    .map_err(|msg| JsError::new(ErrorKind::TypeError, msg))?;
    let effect = ScriptEffect {
        id,
        target: node,
        keyframes: built_keyframes,
        timing,
        playback: Playback {
            start_ms: Some(now_ms),
            hold_ms: None,
            rate: 1.0,
        },
        canceled: false,
    };
    ANIM.with(|cell| cell.borrow_mut().effects.push(effect));
    with_state_mut(|s| {
        let _ = tick_waapi(&mut s.page.doc, now_ms);
        s.page.layout_dirty = true;
    });
    let timing_obj = timing_object(vm, host, options);
    let spec = AnimSpec {
        kind: 1,
        node_raw: node.raw() as i32,
        pseudo: -1,
        name: "",
        id: id as i32,
        end_time,
        play_state: "running",
        timing: timing_obj,
        keyframes,
    };
    make_animation_object(vm, host, &spec)
}

pub(super) fn element_animations(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    subtree: bool,
) -> Result<Value, JsError> {
    animations_array(vm, host, Some((node, subtree)))
}

fn animations_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    root: Option<(NodeId, bool)>,
) -> Result<Value, JsError> {
    let (css, transitions, waapi) = with_state_mut(|s| {
        let now_ms = s.timers.now_ms;
        prune_stale_effects(&s.page.doc);
        let _ = sync_css(&mut s.page.doc, now_ms);
        (
            collect_css_animations(&s.page.doc, root),
            collect_transition_animations(&s.page.doc, root),
            collect_waapi_animations(&s.page.doc, root),
        )
    });
    ensure_anim_timer(vm, host);
    let mut items = Vec::with_capacity(css.len() + transitions.len() + waapi.len());
    for data in css {
        let spec = AnimSpec {
            kind: 0,
            node_raw: data.node_raw,
            pseudo: data.pseudo,
            name: &data.name,
            id: 0,
            end_time: data.end_time,
            play_state: data.play_state,
            timing: Value::UNDEFINED,
            keyframes: Value::UNDEFINED,
        };
        items.push(make_animation_object(vm, host, &spec)?);
    }
    for data in transitions {
        let spec = AnimSpec {
            kind: 2,
            node_raw: data.node_raw,
            pseudo: data.pseudo,
            name: &data.name,
            id: 0,
            end_time: data.end_time,
            play_state: data.play_state,
            timing: Value::UNDEFINED,
            keyframes: Value::UNDEFINED,
        };
        items.push(make_animation_object(vm, host, &spec)?);
    }
    for data in waapi {
        let spec = AnimSpec {
            kind: 1,
            node_raw: data.node_raw,
            pseudo: -1,
            name: "",
            id: data.id,
            end_time: data.end_time,
            play_state: data.play_state,
            timing: Value::UNDEFINED,
            keyframes: Value::UNDEFINED,
        };
        items.push(make_animation_object(vm, host, &spec)?);
    }
    Ok(make_js_array(vm, host, &items, None))
}

fn node_from_raw(raw: i32) -> Option<NodeId> {
    u32::try_from(raw).ok().and_then(NodeId::from_raw)
}

fn default_document_timeline_value(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>) -> Value {
    hidden_proto(vm, "__ks_default_document_timeline")
        .map(Value::from_object)
        .unwrap_or(Value::NULL)
}

fn make_document_timeline_instance(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    origin: f64,
) -> Value {
    let proto = hidden_proto(vm, "__ks_document_timeline_proto");
    let obj = make_plain_object_with_proto(vm, host, proto, &[]);
    set_internal(vm, host, obj, "__ks_timeline_marker", Value::TRUE);
    set_internal(
        vm,
        host,
        obj,
        "__ks_timeline_origin",
        Value::from_number(origin),
    );
    obj
}

fn anim_timeline_current_time(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::NULL)
}

fn doc_timeline_current_time(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let origin = get_internal(vm, host, this, "__ks_timeline_origin")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);
    let now = with_state(|s| s.timers.now_ms);
    Ok(Value::from_number(now - origin))
}

fn document_timeline_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let mut origin = 0.0;
    let options = arg(args, 0);
    if options.is_object()
        && let Ok(v) = get_prop(vm, host, options, "originTime")
        && !v.is_undefined()
    {
        let n = arg_f64(vm, host, &[v], 0);
        if !n.is_finite() {
            return Err(type_error("DocumentTimeline originTime must be finite"));
        }
        origin = n;
    }
    Ok(make_document_timeline_instance(vm, host, origin))
}

fn doc_timeline_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(default_document_timeline_value(vm, host))
}

fn is_effect_value(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> bool {
    value.is_object() && get_internal(vm, host, value, "__ks_effect_marker").is_some()
}

fn is_timeline_value(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> bool {
    value.is_object() && get_internal(vm, host, value, "__ks_timeline_marker").is_some()
}

fn timing_object(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, options: Value) -> Value {
    let mut delay = 0.0;
    let mut end_delay = 0.0;
    let mut duration = 0.0;
    let mut iterations = 1.0;
    let mut iteration_start = 0.0;
    let mut direction = "normal";
    let mut fill = "none";
    let mut easing = "linear".to_owned();
    if let Some(d) = options.as_f64() {
        duration = d.max(0.0);
    } else if options.is_object() {
        delay = prop_number(vm, host, options, "delay", 0.0);
        end_delay = prop_number(vm, host, options, "endDelay", 0.0);
        iterations = prop_number(vm, host, options, "iterations", 1.0);
        iteration_start = prop_number(vm, host, options, "iterationStart", 0.0);
        if let Ok(v) = get_prop(vm, host, options, "duration")
            && !v.is_string()
        {
            duration = v.as_f64().unwrap_or(0.0).max(0.0);
        }
        if let Ok(v) = get_prop(vm, host, options, "direction")
            && !v.is_undefined()
        {
            direction = match str_of(vm, host, v).as_str() {
                "reverse" => "reverse",
                "alternate" => "alternate",
                "alternate-reverse" => "alternate-reverse",
                _ => "normal",
            };
        }
        if let Ok(v) = get_prop(vm, host, options, "fill")
            && !v.is_undefined()
        {
            fill = match str_of(vm, host, v).as_str() {
                "forwards" => "forwards",
                "backwards" => "backwards",
                "both" => "both",
                _ => "none",
            };
        }
        if let Ok(v) = get_prop(vm, host, options, "easing")
            && !v.is_undefined()
        {
            easing = str_of(vm, host, v);
        }
    }
    let fill_val = str_value(vm, fill);
    let dir_val = str_value(vm, direction);
    let easing_val = str_value(vm, &easing);
    make_plain_object(
        vm,
        host,
        &[
            ("delay", Value::from_number(delay)),
            ("endDelay", Value::from_number(end_delay)),
            ("fill", fill_val),
            ("iterationStart", Value::from_number(iteration_start)),
            ("iterations", Value::from_number(iterations)),
            ("duration", Value::from_number(duration)),
            ("direction", dir_val),
            ("easing", easing_val),
        ],
    )
}

fn make_keyframe_effect_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    spec: &AnimSpec<'_>,
) -> Value {
    let proto = hidden_proto(vm, "__ks_keyframe_effect_proto");
    let effect = make_plain_object_with_proto(vm, host, proto, &[]);
    set_internal(
        vm,
        host,
        effect,
        "__ks_anim_end",
        Value::from_number(spec.end_time),
    );
    set_internal(vm, host, effect, "__ks_effect_marker", Value::TRUE);
    set_internal(
        vm,
        host,
        effect,
        "__ks_effect_kind",
        Value::from_i32(spec.kind),
    );
    set_internal(
        vm,
        host,
        effect,
        "__ks_effect_anim_id",
        Value::from_i32(spec.id),
    );
    let target = node_from_raw(spec.node_raw)
        .map(|node| wrap_node(vm, node))
        .unwrap_or(Value::NULL);
    set_internal(vm, host, effect, "__ks_effect_target", target);
    let composite_val = str_value(vm, "replace");
    set_internal(vm, host, effect, "__ks_effect_composite", composite_val);
    if !spec.timing.is_undefined() {
        set_internal(vm, host, effect, "__ks_effect_timing", spec.timing);
    }
    if !spec.keyframes.is_undefined() {
        set_internal(vm, host, effect, "__ks_effect_keyframes", spec.keyframes);
    }
    effect
}

fn make_animation_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    spec: &AnimSpec<'_>,
) -> Result<Value, JsError> {
    let proto = hidden_proto(vm, "__ks_animation_proto");
    let obj = make_plain_object_with_proto(vm, host, proto, &[]);
    let effect = make_keyframe_effect_object(vm, host, spec);
    set_internal(vm, host, obj, "__ks_anim_kind", Value::from_i32(spec.kind));
    set_internal(
        vm,
        host,
        obj,
        "__ks_anim_node",
        Value::from_i32(spec.node_raw),
    );
    set_internal(
        vm,
        host,
        obj,
        "__ks_anim_pseudo",
        Value::from_i32(spec.pseudo),
    );
    let name_val = str_value(vm, spec.name);
    set_internal(vm, host, obj, "__ks_anim_name", name_val);
    set_internal(vm, host, obj, "__ks_anim_id", Value::from_i32(spec.id));
    let play_state_val = str_value(vm, spec.play_state);
    set_internal(vm, host, obj, "__ks_anim_play_state", play_state_val);
    set_internal(vm, host, obj, "__ks_anim_rate", Value::from_number(1.0));
    set_internal(vm, host, obj, "__ks_anim_effect", effect);
    let timeline_val = default_document_timeline_value(vm, host);
    set_internal(vm, host, obj, "__ks_anim_timeline", timeline_val);
    let start_time = if spec.kind == 1 {
        let id = spec.id as u32;
        ANIM.with(|cell| {
            let rt = cell.borrow();
            rt.effects
                .iter()
                .find(|e| e.id == id)
                .and_then(|e| e.playback.start_ms)
        })
        .map(Value::from_number)
        .unwrap_or(Value::NULL)
    } else {
        Value::NULL
    };
    set_internal(vm, host, obj, "__ks_anim_start_time", start_time);
    let finished = resolved_promise(vm, host, obj);
    let ready = resolved_promise(vm, host, obj);
    set_internal(vm, host, obj, "__ks_anim_finished", finished);
    set_internal(vm, host, obj, "__ks_anim_ready", ready);
    Ok(obj)
}

fn effect_progress(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value) -> Value {
    let kind = anim_internal_i32(vm, host, this, "__ks_effect_kind").unwrap_or(-1);
    let id = anim_internal_i32(vm, host, this, "__ks_effect_anim_id").unwrap_or(0);
    if kind != 1 || id <= 0 {
        return Value::NULL;
    }
    let now = with_state(|s| s.timers.now_ms);
    let progress = ANIM.with(|cell| {
        let rt = cell.borrow();
        rt.effects.iter().find(|e| e.id == id as u32).and_then(|e| {
            if e.canceled {
                return None;
            }
            let local = e.playback.hold_ms.or_else(|| e.playback.local_time(now));
            computed_timing(&e.timing, local, e.playback.rate).progress
        })
    });
    progress.map(Value::from_number).unwrap_or(Value::NULL)
}

fn anim_get_computed_timing(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let end = get_internal(vm, host, this, "__ks_anim_end")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);
    let progress = effect_progress(vm, host, this);
    Ok(make_plain_object(
        vm,
        host,
        &[("endTime", Value::from_number(end)), ("progress", progress)],
    ))
}

fn anim_get_timing(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    if let Some(timing) = get_internal(vm, host, this, "__ks_effect_timing")
        && timing.is_object()
    {
        return Ok(timing);
    }
    Ok(timing_object(vm, host, Value::UNDEFINED))
}

fn anim_update_timing(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let timing = arg(args, 0);
    if timing.is_object() {
        let parsed = parse_timing(vm, host, timing)?;
        let end = computed_timing(&parsed, None, 1.0).end_time;
        set_internal(vm, host, this, "__ks_anim_end", Value::from_number(end));
        let obj = timing_object(vm, host, timing);
        set_internal(vm, host, this, "__ks_effect_timing", obj);
    }
    Ok(Value::UNDEFINED)
}

fn anim_get_keyframes(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let raw = get_internal(vm, host, this, "__ks_effect_keyframes").unwrap_or(Value::UNDEFINED);
    let frames = read_keyframes(vm, host, raw);
    let mut items = Vec::with_capacity(frames.len());
    for frame in frames {
        let offset = frame.offset.unwrap_or(0.0);
        let obj = make_plain_object_with_proto(vm, host, None, &[]);
        if let Some(id) = obj.as_object() {
            install_data(
                vm,
                host,
                id,
                "offset",
                Value::from_number(f64::from(offset)),
                true,
                true,
                true,
            );
            install_data(
                vm,
                host,
                id,
                "computedOffset",
                Value::from_number(f64::from(offset)),
                true,
                true,
                true,
            );
            let easing = frame.easing.as_deref().unwrap_or("linear");
            let easing_val = str_value(vm, easing);
            install_data(vm, host, id, "easing", easing_val, true, true, true);
            let composite_val = str_value(vm, "replace");
            install_data(vm, host, id, "composite", composite_val, true, true, true);
            for (name, value) in frame.props {
                let prop_val = str_value(vm, &value);
                install_data(vm, host, id, &name, prop_val, true, true, true);
            }
        }
        items.push(obj);
    }
    Ok(make_js_array(vm, host, &items, None))
}

fn anim_set_keyframes(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    set_internal(vm, host, this, "__ks_effect_keyframes", arg(args, 0));
    Ok(Value::UNDEFINED)
}

fn keyframe_effect_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = arg(args, 0);
    let target_value = if target.is_null() {
        Value::NULL
    } else if target.is_object() && WaveWindState::unwrap_node(vm, target).is_some() {
        target
    } else if is_effect_value(vm, host, target) {
        get_internal(vm, host, target, "__ks_effect_target").unwrap_or(Value::NULL)
    } else {
        return Err(type_error(
            "Failed to construct 'KeyframeEffect': parameter 1 is not of type 'Element'.",
        ));
    };
    let keyframes = arg(args, 1);
    let options = arg(args, 2);
    let timing = parse_timing(vm, host, options)?;
    let end_time = computed_timing(&timing, None, 1.0).end_time;
    let timing_obj = timing_object(vm, host, options);
    let proto = hidden_proto(vm, "__ks_keyframe_effect_proto");
    let obj = make_plain_object_with_proto(vm, host, proto, &[]);
    set_internal(vm, host, obj, "__ks_anim_end", Value::from_number(end_time));
    set_internal(vm, host, obj, "__ks_effect_marker", Value::TRUE);
    set_internal(vm, host, obj, "__ks_effect_target", target_value);
    let composite_val = str_value(vm, "replace");
    set_internal(vm, host, obj, "__ks_effect_composite", composite_val);
    set_internal(vm, host, obj, "__ks_effect_timing", timing_obj);
    set_internal(vm, host, obj, "__ks_effect_keyframes", keyframes);
    Ok(obj)
}

fn effect_target_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(get_internal(vm, host, this, "__ks_effect_target").unwrap_or(Value::NULL))
}

fn effect_target_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let value = arg(args, 0);
    if value.is_null() {
        set_internal(vm, host, this, "__ks_effect_target", Value::NULL);
        return Ok(Value::UNDEFINED);
    }
    if !value.is_object() || WaveWindState::unwrap_node(vm, value).is_none() {
        return Err(type_error("target must be an Element or null."));
    }
    set_internal(vm, host, this, "__ks_effect_target", value);
    Ok(Value::UNDEFINED)
}

fn effect_pseudo_get(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::NULL)
}

fn effect_pseudo_set(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::UNDEFINED)
}

fn effect_composite_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    if let Some(v) = get_internal(vm, host, this, "__ks_effect_composite") {
        return Ok(v);
    }
    Ok(str_value(vm, "replace"))
}

fn effect_composite_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let value = str_of(vm, host, arg(args, 0));
    if !matches!(value.as_str(), "replace" | "add" | "accumulate") {
        return Err(type_error(
            "composite must be 'replace', 'add' or 'accumulate'.",
        ));
    }
    let composite_val = str_value(vm, &value);
    set_internal(vm, host, this, "__ks_effect_composite", composite_val);
    Ok(Value::UNDEFINED)
}

fn animation_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let effect = arg(args, 0);
    let effect = if effect.is_nullish() {
        Value::NULL
    } else if is_effect_value(vm, host, effect) {
        effect
    } else {
        return Err(type_error(
            "Failed to construct 'Animation': parameter 1 is not of type 'AnimationEffect'.",
        ));
    };
    let timeline_arg = args.get(1).copied().unwrap_or(Value::UNDEFINED);
    let timeline = if timeline_arg.is_undefined() {
        default_document_timeline_value(vm, host)
    } else if timeline_arg.is_null() {
        Value::NULL
    } else if is_timeline_value(vm, host, timeline_arg) {
        timeline_arg
    } else {
        return Err(type_error(
            "Failed to construct 'Animation': parameter 2 is not of type 'AnimationTimeline'.",
        ));
    };
    let proto = hidden_proto(vm, "__ks_animation_proto");
    let obj = make_plain_object_with_proto(vm, host, proto, &[]);
    set_internal(vm, host, obj, "__ks_anim_kind", Value::from_i32(-1));
    set_internal(vm, host, obj, "__ks_anim_node", Value::from_i32(0));
    set_internal(vm, host, obj, "__ks_anim_pseudo", Value::from_i32(-1));
    let empty_name = str_value(vm, "");
    set_internal(vm, host, obj, "__ks_anim_name", empty_name);
    set_internal(vm, host, obj, "__ks_anim_id", Value::from_i32(0));
    let idle_state = str_value(vm, "idle");
    set_internal(vm, host, obj, "__ks_anim_play_state", idle_state);
    set_internal(vm, host, obj, "__ks_anim_rate", Value::from_number(1.0));
    set_internal(vm, host, obj, "__ks_anim_start_time", Value::NULL);
    set_internal(vm, host, obj, "__ks_anim_effect", effect);
    set_internal(vm, host, obj, "__ks_anim_timeline", timeline);
    let finished = resolved_promise(vm, host, obj);
    let ready = resolved_promise(vm, host, obj);
    set_internal(vm, host, obj, "__ks_anim_finished", finished);
    set_internal(vm, host, obj, "__ks_anim_ready", ready);
    Ok(obj)
}

fn anim_play_state_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    if let Some(v) = get_internal(vm, host, this, "__ks_anim_play_state") {
        return Ok(v);
    }
    Ok(str_value(vm, "idle"))
}

fn anim_playback_rate_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let rate = get_internal(vm, host, this, "__ks_anim_rate")
        .and_then(|v| v.as_f64())
        .unwrap_or(1.0);
    Ok(Value::from_number(rate))
}

fn set_animation_rate(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    rate: f64,
) -> Result<(), JsError> {
    if !rate.is_finite() {
        return Err(type_error("playbackRate must be finite"));
    }
    set_internal(vm, host, this, "__ks_anim_rate", Value::from_number(rate));
    let kind = anim_internal_i32(vm, host, this, "__ks_anim_kind").unwrap_or(-1);
    if kind == 1 {
        let id = anim_internal_i32(vm, host, this, "__ks_anim_id").unwrap_or(0) as u32;
        let now = with_state(|s| s.timers.now_ms);
        let changed = ANIM.with(|cell| {
            let mut rt = cell.borrow_mut();
            let Some(effect) = rt.effects.iter_mut().find(|e| e.id == id) else {
                return false;
            };
            let current = effect
                .playback
                .hold_ms
                .or_else(|| effect.playback.local_time(now));
            effect.playback.rate = rate;
            if rate == 0.0 {
                if current.is_some() {
                    effect.playback.hold_ms = current;
                }
                effect.playback.start_ms = None;
            } else if let Some(current) = current {
                if effect.playback.hold_ms.is_some() || effect.playback.start_ms.is_none() {
                    effect.playback.hold_ms = Some(current);
                } else {
                    effect.playback.start_ms = Some(now - current / rate);
                }
            }
            true
        });
        if changed {
            with_state_mut(|s| {
                let _ = tick_waapi(&mut s.page.doc, now);
                s.page.layout_dirty = true;
            });
        }
    }
    Ok(())
}

fn anim_playback_rate_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let rate = arg_f64(vm, host, args, 0);
    set_animation_rate(vm, host, this, rate)?;
    Ok(Value::UNDEFINED)
}

fn anim_update_playback_rate(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let rate = arg_f64(vm, host, args, 0);
    set_animation_rate(vm, host, this, rate)?;
    Ok(Value::UNDEFINED)
}

fn anim_reverse(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let rate = get_internal(vm, host, this, "__ks_anim_rate")
        .and_then(|v| v.as_f64())
        .unwrap_or(1.0);
    set_animation_rate(vm, host, this, -rate)?;
    anim_play(vm, host, this, args)
}

fn anim_start_time_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let kind = anim_internal_i32(vm, host, this, "__ks_anim_kind").unwrap_or(-1);
    if kind == 1 {
        let id = anim_internal_i32(vm, host, this, "__ks_anim_id").unwrap_or(0) as u32;
        let start = ANIM.with(|cell| {
            let rt = cell.borrow();
            rt.effects.iter().find(|e| e.id == id).and_then(|e| {
                if e.canceled {
                    None
                } else {
                    e.playback.start_ms
                }
            })
        });
        return Ok(start.map(Value::from_number).unwrap_or(Value::NULL));
    }
    Ok(get_internal(vm, host, this, "__ks_anim_start_time").unwrap_or(Value::NULL))
}

fn anim_start_time_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let arg0 = arg(args, 0);
    let value = if arg0.is_null() {
        None
    } else {
        let n = arg_f64(vm, host, &[arg0], 0);
        if !n.is_finite() {
            return Err(type_error("startTime must be finite or null"));
        }
        Some(n)
    };
    set_internal(
        vm,
        host,
        this,
        "__ks_anim_start_time",
        value.map(Value::from_number).unwrap_or(Value::NULL),
    );
    let kind = anim_internal_i32(vm, host, this, "__ks_anim_kind").unwrap_or(-1);
    if kind == 1 {
        let id = anim_internal_i32(vm, host, this, "__ks_anim_id").unwrap_or(0) as u32;
        let now = with_state(|s| s.timers.now_ms);
        let changed = ANIM.with(|cell| {
            let mut rt = cell.borrow_mut();
            let Some(effect) = rt.effects.iter_mut().find(|e| e.id == id) else {
                return false;
            };
            if let Some(ms) = value {
                effect.canceled = false;
                effect.playback.start_ms = Some(ms);
                if effect.playback.rate != 0.0 {
                    effect.playback.hold_ms = None;
                }
            } else {
                let current = effect
                    .playback
                    .hold_ms
                    .or_else(|| effect.playback.local_time(now));
                effect.playback.start_ms = None;
                effect.playback.hold_ms = current;
            }
            true
        });
        if changed {
            with_state_mut(|s| {
                let _ = tick_waapi(&mut s.page.doc, now);
                s.page.layout_dirty = true;
            });
        }
    }
    Ok(Value::UNDEFINED)
}

fn anim_effect_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(get_internal(vm, host, this, "__ks_anim_effect").unwrap_or(Value::NULL))
}

fn anim_effect_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let value = arg(args, 0);
    if value.is_null() {
        set_internal(vm, host, this, "__ks_anim_effect", Value::NULL);
        return Ok(Value::UNDEFINED);
    }
    if !is_effect_value(vm, host, value) {
        return Err(type_error(
            "Failed to set 'effect': value is not of type 'AnimationEffect'.",
        ));
    }
    set_internal(vm, host, this, "__ks_anim_effect", value);
    Ok(Value::UNDEFINED)
}

fn anim_timeline_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(get_internal(vm, host, this, "__ks_anim_timeline").unwrap_or(Value::NULL))
}

fn anim_timeline_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let value = arg(args, 0);
    if value.is_null() {
        set_internal(vm, host, this, "__ks_anim_timeline", Value::NULL);
        return Ok(Value::UNDEFINED);
    }
    if !is_timeline_value(vm, host, value) {
        return Err(type_error(
            "Failed to set 'timeline': value is not of type 'AnimationTimeline'.",
        ));
    }
    set_internal(vm, host, this, "__ks_anim_timeline", value);
    Ok(Value::UNDEFINED)
}

fn anim_promise_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    key: &str,
) -> Result<Value, JsError> {
    Ok(get_internal(vm, host, this, key).unwrap_or(Value::UNDEFINED))
}

fn anim_finished_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    anim_promise_get(vm, host, this, "__ks_anim_finished")
}

fn anim_ready_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    anim_promise_get(vm, host, this, "__ks_anim_ready")
}

fn ap_event_init_time(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, init: Value, name: &str) -> Value {
    if !init.is_object() {
        return Value::NULL;
    }
    match get_prop(vm, host, init, name) {
        Ok(v) if !v.is_nullish() => Value::from_number(f64_of(vm, host, v)),
        _ => Value::NULL,
    }
}

fn ap_event_init_flag(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, init: Value, name: &str) -> bool {
    if !init.is_object() {
        return false;
    }
    match get_prop(vm, host, init, name) {
        Ok(v) if !v.is_undefined() => bool_of(vm, v),
        _ => false,
    }
}

fn animation_playback_event_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if args.is_empty() {
        return Err(type_error(
            "Failed to construct 'AnimationPlaybackEvent': 1 argument required, but only 0 present.",
        ));
    }
    let event_type = str_of(vm, host, arg(args, 0));
    let init = arg(args, 1);
    let bubbles = ap_event_init_flag(vm, host, init, "bubbles");
    let cancelable = ap_event_init_flag(vm, host, init, "cancelable");
    let composed = ap_event_init_flag(vm, host, init, "composed");
    let event = crate::web_apis::create_event_obj(
        vm,
        host,
        "AnimationPlaybackEvent",
        &event_type,
        bubbles,
        cancelable,
    );
    if let Some(obj) = event.as_object() {
        install_data(vm, host, obj, "isTrusted", Value::FALSE, true, false, true);
        if composed {
            install_data(vm, host, obj, "composed", Value::TRUE, true, false, true);
        }
    }
    let current = ap_event_init_time(vm, host, init, "currentTime");
    let timeline_time = ap_event_init_time(vm, host, init, "timelineTime");
    set_internal(vm, host, event, "__ks_ap_current_time", current);
    set_internal(vm, host, event, "__ks_ap_timeline_time", timeline_time);
    Ok(event)
}

fn ap_event_current_time_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(get_internal(vm, host, this, "__ks_ap_current_time").unwrap_or(Value::NULL))
}

fn ap_event_timeline_time_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(get_internal(vm, host, this, "__ks_ap_timeline_time").unwrap_or(Value::NULL))
}

pub(super) fn register_install() {
    crate::register_late_install(install_animations);
}

fn install_animations(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let timeline_proto = make_proto(vm, None);
    declare_hidden_proto(vm, "__ks_animation_timeline_proto", timeline_proto);
    install_to_string_tag(vm, host, timeline_proto, "AnimationTimeline");
    install_accessor(
        vm,
        host,
        timeline_proto,
        "currentTime",
        Some(anim_timeline_current_time),
        None,
    );
    install_ctor(vm, host, "AnimationTimeline", timeline_proto, ctor_illegal);
    let doc_timeline_proto = child_proto(vm, timeline_proto);
    declare_hidden_proto(vm, "__ks_document_timeline_proto", doc_timeline_proto);
    install_to_string_tag(vm, host, doc_timeline_proto, "DocumentTimeline");
    install_accessor(
        vm,
        host,
        doc_timeline_proto,
        "currentTime",
        Some(doc_timeline_current_time),
        None,
    );
    install_ctor(
        vm,
        host,
        "DocumentTimeline",
        doc_timeline_proto,
        document_timeline_ctor,
    );
    let default_timeline = make_document_timeline_instance(vm, host, 0.0);
    if let Some(id) = default_timeline.as_object() {
        declare_hidden_proto(vm, "__ks_default_document_timeline", id);
    }
    let effect_proto = make_proto(vm, None);
    declare_hidden_proto(vm, "__ks_animation_effect_proto", effect_proto);
    install_to_string_tag(vm, host, effect_proto, "AnimationEffect");
    install_ctor(vm, host, "AnimationEffect", effect_proto, ctor_illegal);
    install_method(
        vm,
        host,
        effect_proto,
        "getComputedTiming",
        anim_get_computed_timing,
    );
    install_method(vm, host, effect_proto, "getTiming", anim_get_timing);
    install_method(vm, host, effect_proto, "updateTiming", anim_update_timing);
    let keyframe_proto = child_proto(vm, effect_proto);
    declare_hidden_proto(vm, "__ks_keyframe_effect_proto", keyframe_proto);
    install_to_string_tag(vm, host, keyframe_proto, "KeyframeEffect");
    install_ctor(
        vm,
        host,
        "KeyframeEffect",
        keyframe_proto,
        keyframe_effect_ctor,
    );
    install_method(vm, host, keyframe_proto, "getKeyframes", anim_get_keyframes);
    install_method(vm, host, keyframe_proto, "setKeyframes", anim_set_keyframes);
    install_accessor(
        vm,
        host,
        keyframe_proto,
        "target",
        Some(effect_target_get),
        Some(effect_target_set),
    );
    install_accessor(
        vm,
        host,
        keyframe_proto,
        "pseudoElement",
        Some(effect_pseudo_get),
        Some(effect_pseudo_set),
    );
    install_accessor(
        vm,
        host,
        keyframe_proto,
        "composite",
        Some(effect_composite_get),
        Some(effect_composite_set),
    );
    let event_target = with_state(|s| s.protos.event_target)
        .or_else(|| global_proto(vm, host, "EventTarget"))
        .unwrap_or_else(|| make_proto(vm, None));
    let animation_proto = child_proto(vm, event_target);
    declare_hidden_proto(vm, "__ks_animation_proto", animation_proto);
    install_to_string_tag(vm, host, animation_proto, "Animation");
    install_ctor(vm, host, "Animation", animation_proto, animation_ctor);
    install_accessor(
        vm,
        host,
        animation_proto,
        "currentTime",
        Some(anim_current_time_get),
        Some(anim_current_time_set),
    );
    install_accessor(
        vm,
        host,
        animation_proto,
        "playState",
        Some(anim_play_state_get),
        None,
    );
    install_accessor(
        vm,
        host,
        animation_proto,
        "playbackRate",
        Some(anim_playback_rate_get),
        Some(anim_playback_rate_set),
    );
    install_accessor(
        vm,
        host,
        animation_proto,
        "startTime",
        Some(anim_start_time_get),
        Some(anim_start_time_set),
    );
    install_accessor(
        vm,
        host,
        animation_proto,
        "effect",
        Some(anim_effect_get),
        Some(anim_effect_set),
    );
    install_accessor(
        vm,
        host,
        animation_proto,
        "timeline",
        Some(anim_timeline_get),
        Some(anim_timeline_set),
    );
    install_accessor(
        vm,
        host,
        animation_proto,
        "finished",
        Some(anim_finished_get),
        None,
    );
    install_accessor(
        vm,
        host,
        animation_proto,
        "ready",
        Some(anim_ready_get),
        None,
    );
    install_method(vm, host, animation_proto, "cancel", anim_cancel);
    install_method(vm, host, animation_proto, "play", anim_play);
    install_method(vm, host, animation_proto, "pause", anim_pause);
    install_method(vm, host, animation_proto, "finish", anim_finish);
    install_method(vm, host, animation_proto, "reverse", anim_reverse);
    install_method(
        vm,
        host,
        animation_proto,
        "updatePlaybackRate",
        anim_update_playback_rate,
    );
    install_method(vm, host, animation_proto, "commitStyles", noop_method);
    install_method(vm, host, animation_proto, "persist", noop_method);
    let event_proto = with_state(|s| s.protos.event)
        .or_else(|| global_proto(vm, host, "Event"))
        .unwrap_or_else(|| make_proto(vm, None));
    let ap_event_proto = child_proto(vm, event_proto);
    declare_hidden_proto(vm, "__ks_animation_playback_event_proto", ap_event_proto);
    install_to_string_tag(vm, host, ap_event_proto, "AnimationPlaybackEvent");
    install_accessor(
        vm,
        host,
        ap_event_proto,
        "currentTime",
        Some(ap_event_current_time_get),
        None,
    );
    install_accessor(
        vm,
        host,
        ap_event_proto,
        "timelineTime",
        Some(ap_event_timeline_time_get),
        None,
    );
    let ap_event_ctor = install_ctor(
        vm,
        host,
        "AnimationPlaybackEvent",
        ap_event_proto,
        animation_playback_event_ctor,
    );
    install_data(
        vm,
        host,
        ap_event_ctor,
        "length",
        Value::from_i32(1),
        false,
        false,
        true,
    );
    let doc_proto =
        global_proto(vm, host, "Document").or_else(|| with_state(|s| s.protos.document));
    if let Some(doc_proto) = doc_proto {
        install_accessor(
            vm,
            host,
            doc_proto,
            "timeline",
            Some(doc_timeline_getter),
            None,
        );
    }
}

fn anim_internal_i32(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    name: &str,
) -> Option<i32> {
    get_internal(vm, host, this, name).and_then(|v| v.as_i32())
}

fn anim_internal_name(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value) -> String {
    let Some(v) = get_internal(vm, host, this, "__ks_anim_name") else {
        return String::new();
    };
    str_of(vm, host, v)
}

fn anim_current_time_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let kind = anim_internal_i32(vm, host, this, "__ks_anim_kind").unwrap_or(-1);
    if kind == -1 {
        return Ok(Value::NULL);
    }
    if kind != 1 {
        return Ok(Value::from_i32(0));
    }
    let id = anim_internal_i32(vm, host, this, "__ks_anim_id").unwrap_or(0) as u32;
    let now = with_state(|s| s.timers.now_ms);
    let time = ANIM.with(|cell| {
        let rt = cell.borrow();
        rt.effects.iter().find(|e| e.id == id).map(|effect| {
            effect
                .playback
                .hold_ms
                .or_else(|| effect.playback.local_time(now))
                .unwrap_or(0.0)
        })
    });
    Ok(Value::from_number(time.unwrap_or(0.0)))
}

fn anim_current_time_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if anim_internal_i32(vm, host, this, "__ks_anim_kind") != Some(1) {
        return Ok(Value::UNDEFINED);
    }
    let arg = args.first().copied().unwrap_or(Value::UNDEFINED);
    let Some(ms) = arg.as_f64() else {
        return Ok(Value::UNDEFINED);
    };
    let id = anim_internal_i32(vm, host, this, "__ks_anim_id").unwrap_or(0) as u32;
    let now = with_state(|s| s.timers.now_ms);
    let changed = ANIM.with(|cell| {
        let mut rt = cell.borrow_mut();
        let Some(effect) = rt.effects.iter_mut().find(|e| e.id == id) else {
            return false;
        };
        if effect.canceled {
            return false;
        }
        let rate = if effect.playback.rate == 0.0 {
            1.0
        } else {
            effect.playback.rate
        };
        if effect.playback.hold_ms.is_some() || effect.playback.start_ms.is_none() {
            effect.playback.hold_ms = Some(ms);
        } else {
            effect.playback.start_ms = Some(now - ms / rate);
        }
        true
    });
    if changed {
        with_state_mut(|s| {
            let _ = tick_waapi(&mut s.page.doc, now);
            s.page.layout_dirty = true;
        });
    }
    Ok(Value::UNDEFINED)
}

fn anim_cancel(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let kind = anim_internal_i32(vm, host, this, "__ks_anim_kind").unwrap_or(-1);
    let now = with_state(|s| s.timers.now_ms);
    if kind == 0 {
        let node = anim_internal_i32(vm, host, this, "__ks_anim_node").unwrap_or(0);
        let pseudo = anim_internal_i32(vm, host, this, "__ks_anim_pseudo").unwrap_or(-1);
        let name = anim_internal_name(vm, host, this);
        with_state_mut(|s| {
            if css_apply_action(&mut s.page.doc, node, pseudo, &name, CssAction::Cancel, now) {
                s.page.layout_dirty = true;
            }
        });
    } else if kind == 1 {
        let id = anim_internal_i32(vm, host, this, "__ks_anim_id").unwrap_or(0);
        let _ = waapi_apply_action(id, WaapiAction::Cancel, now);
    } else if kind == 2 {
        let node = anim_internal_i32(vm, host, this, "__ks_anim_node").unwrap_or(0);
        let pseudo = anim_internal_i32(vm, host, this, "__ks_anim_pseudo").unwrap_or(-1);
        let name = anim_internal_name(vm, host, this);
        with_state_mut(|s| {
            if transition_cancel(&mut s.page.doc, node, pseudo, &name) {
                s.page.layout_dirty = true;
            }
        });
    }
    let state_val = str_value(vm, "idle");
    set_internal(vm, host, this, "__ks_anim_play_state", state_val);
    Ok(Value::UNDEFINED)
}

fn anim_play(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let kind = anim_internal_i32(vm, host, this, "__ks_anim_kind").unwrap_or(-1);
    let now = with_state(|s| s.timers.now_ms);
    if kind == 0 {
        let node = anim_internal_i32(vm, host, this, "__ks_anim_node").unwrap_or(0);
        let pseudo = anim_internal_i32(vm, host, this, "__ks_anim_pseudo").unwrap_or(-1);
        let name = anim_internal_name(vm, host, this);
        with_state_mut(|s| {
            if css_apply_action(&mut s.page.doc, node, pseudo, &name, CssAction::Play, now) {
                s.page.layout_dirty = true;
            }
        });
    } else if kind == 1 {
        let id = anim_internal_i32(vm, host, this, "__ks_anim_id").unwrap_or(0);
        let _ = waapi_apply_action(id, WaapiAction::Play, now);
    }
    ensure_anim_timer(vm, host);
    let state_val = str_value(vm, "running");
    set_internal(vm, host, this, "__ks_anim_play_state", state_val);
    Ok(Value::UNDEFINED)
}

fn anim_pause(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let kind = anim_internal_i32(vm, host, this, "__ks_anim_kind").unwrap_or(-1);
    let now = with_state(|s| s.timers.now_ms);
    if kind == 0 {
        let node = anim_internal_i32(vm, host, this, "__ks_anim_node").unwrap_or(0);
        let pseudo = anim_internal_i32(vm, host, this, "__ks_anim_pseudo").unwrap_or(-1);
        let name = anim_internal_name(vm, host, this);
        with_state_mut(|s| {
            if css_apply_action(&mut s.page.doc, node, pseudo, &name, CssAction::Pause, now) {
                s.page.layout_dirty = true;
            }
        });
    } else if kind == 1 {
        let id = anim_internal_i32(vm, host, this, "__ks_anim_id").unwrap_or(0);
        let _ = waapi_apply_action(id, WaapiAction::Pause, now);
    }
    let state_val = str_value(vm, "paused");
    set_internal(vm, host, this, "__ks_anim_play_state", state_val);
    Ok(Value::UNDEFINED)
}

fn anim_finish(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let kind = anim_internal_i32(vm, host, this, "__ks_anim_kind").unwrap_or(-1);
    let now = with_state(|s| s.timers.now_ms);
    if kind == 0 {
        let node = anim_internal_i32(vm, host, this, "__ks_anim_node").unwrap_or(0);
        let pseudo = anim_internal_i32(vm, host, this, "__ks_anim_pseudo").unwrap_or(-1);
        let name = anim_internal_name(vm, host, this);
        with_state_mut(|s| {
            if css_apply_action(&mut s.page.doc, node, pseudo, &name, CssAction::Finish, now) {
                s.page.layout_dirty = true;
            }
        });
    } else if kind == 1 {
        let id = anim_internal_i32(vm, host, this, "__ks_anim_id").unwrap_or(0);
        let _ = waapi_apply_action(id, WaapiAction::Finish, now);
    } else if kind == 2 {
        finish_transition(vm, host, this, now);
    }
    let state_val = str_value(vm, "finished");
    set_internal(vm, host, this, "__ks_anim_play_state", state_val);
    Ok(Value::UNDEFINED)
}

fn finish_transition(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _now: f64) {
    let node_raw = anim_internal_i32(vm, host, this, "__ks_anim_node").unwrap_or(0);
    let pseudo = anim_internal_i32(vm, host, this, "__ks_anim_pseudo").unwrap_or(-1);
    let name = anim_internal_name(vm, host, this);
    let elapsed = with_state_mut(|s| {
        let result = transition_finish(&mut s.page.doc, node_raw, pseudo, &name);
        if result.is_some() {
            s.page.layout_dirty = true;
        }
        result
    });
    let Some(seconds) = elapsed else {
        return;
    };
    let Some(node) = u32::try_from(node_raw).ok().and_then(NodeId::from_raw) else {
        return;
    };
    dispatch_transition_event(vm, host, node, &name, seconds);
}

fn dispatch_transition_event(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    property_name: &str,
    elapsed_time: f64,
) {
    let target = with_state_mut(|s| s.wrap_node(vm, node));
    let event = crate::web_apis::create_event_obj(
        vm,
        host,
        "TransitionEvent",
        "transitionend",
        true,
        false,
    );
    let name_atom = vm.intern("propertyName");
    let name_value = str_value(vm, property_name);
    let _ = wind::vm::set_property(vm, host, event, name_atom, name_value, false);
    let time_atom = vm.intern("elapsedTime");
    let time_value = Value::from_number(elapsed_time);
    let _ = wind::vm::set_property(vm, host, event, time_atom, time_value, false);
    let _ = crate::dom_bindings::dispatch_event_on(
        vm,
        host,
        crate::events::TargetKey::Node(node),
        target,
        event,
    );
}

fn transition_property_name(transition: &style::animation::Transition) -> String {
    match transition.property_animation.property_id() {
        PropertyDeclarationId::Longhand(id) => id.name().to_owned(),
        PropertyDeclarationId::Custom(name) => format!("--{name}"),
    }
}

fn find_transition_mut<'a>(
    set: &'a mut ElementAnimationSet,
    name: &str,
) -> Option<&'a mut style::animation::Transition> {
    set.transitions
        .iter_mut()
        .find(|transition| transition_property_name(transition) == name)
}

fn transition_cancel(doc: &mut Document, node_raw: i32, pseudo: i32, name: &str) -> bool {
    let Some(node) = u32::try_from(node_raw).ok().and_then(NodeId::from_raw) else {
        return false;
    };
    let sets = doc.animations().sets.clone();
    let changed = {
        let mut sets = sets.write();
        let found = sets
            .iter_mut()
            .find(|(key, _)| key.node.id() == node.raw() as usize && pseudo_index(key) == pseudo);
        let Some((_, set)) = found else {
            return false;
        };
        let Some(transition) = find_transition_mut(set, name) else {
            return false;
        };
        transition.state = AnimationState::Canceled;
        true
    };
    if changed {
        if let Some(el) = doc.element_mut(node) {
            el.set_may_have_animations();
        }
        doc.set_restyle_hint(node, RestyleHint::RESTYLE_SELF);
    }
    changed
}

fn transition_finish(doc: &mut Document, node_raw: i32, pseudo: i32, name: &str) -> Option<f64> {
    let node = u32::try_from(node_raw).ok().and_then(NodeId::from_raw)?;
    let sets = doc.animations().sets.clone();
    let elapsed = {
        let mut sets = sets.write();
        let found = sets
            .iter_mut()
            .find(|(key, _)| key.node.id() == node.raw() as usize && pseudo_index(key) == pseudo)?;
        let (_, set) = found;
        let transition = find_transition_mut(set, name)?;
        if matches!(
            transition.state,
            AnimationState::Finished | AnimationState::Canceled
        ) {
            return None;
        }
        transition.state = AnimationState::Finished;
        Some(transition.property_animation.duration)
    };
    if let Some(el) = doc.element_mut(node) {
        el.set_may_have_animations();
    }
    doc.set_restyle_hint(node, RestyleHint::RESTYLE_SELF);
    elapsed
}

fn waapi_apply_action(id: i32, action: WaapiAction, now_ms: f64) -> bool {
    let changed = ANIM.with(|cell| {
        let mut rt = cell.borrow_mut();
        let Some(effect) = rt.effects.iter_mut().find(|e| e.id == id as u32) else {
            return false;
        };
        match action {
            WaapiAction::Cancel => {
                effect.canceled = true;
                effect.playback.start_ms = None;
                effect.playback.hold_ms = Some(0.0);
            }
            WaapiAction::Play => {
                let already_running = !effect.canceled
                    && effect.playback.hold_ms.is_none()
                    && effect.playback.start_ms.is_some();
                if !already_running {
                    let rate = if effect.playback.rate == 0.0 {
                        1.0
                    } else {
                        effect.playback.rate
                    };
                    let offset = if effect.canceled {
                        0.0
                    } else {
                        effect.playback.hold_ms.unwrap_or(0.0)
                    };
                    effect.canceled = false;
                    effect.playback.rate = rate;
                    effect.playback.hold_ms = None;
                    effect.playback.start_ms = Some(now_ms - offset / rate);
                }
            }
            WaapiAction::Pause => {
                if !effect.canceled {
                    let local = effect.playback.local_time(now_ms).unwrap_or(0.0);
                    effect.playback.hold_ms = Some(local);
                    effect.playback.start_ms = None;
                }
            }
            WaapiAction::Finish => {
                let end = computed_timing(&effect.timing, None, effect.playback.rate).end_time;
                if end.is_finite() {
                    effect.canceled = false;
                    effect.playback.start_ms = None;
                    effect.playback.hold_ms = Some(end);
                }
            }
        }
        true
    });
    if !changed {
        return false;
    }
    with_state_mut(|s| {
        let _ = tick_waapi(&mut s.page.doc, now_ms);
        s.page.layout_dirty = true;
    });
    true
}

fn css_apply_action(
    doc: &mut Document,
    node_raw: i32,
    pseudo: i32,
    name: &str,
    action: CssAction,
    now_ms: f64,
) -> bool {
    let Some(node) = u32::try_from(node_raw).ok().and_then(NodeId::from_raw) else {
        return false;
    };
    let sets = doc.animations().sets.clone();
    let changed = ANIM.with(|cell| {
        let mut rt = cell.borrow_mut();
        let mut sets = sets.write();
        let found = sets
            .iter_mut()
            .find(|(key, _)| key.node.id() == node.raw() as usize && pseudo_index(key) == pseudo);
        let Some((_, set)) = found else {
            return false;
        };
        let Some(anim) = set
            .animations
            .iter_mut()
            .find(|a| a.name.to_string().as_str() == name)
        else {
            return false;
        };
        let duration_ms = anim.duration * 1000.0;
        let index =
            match rt.css.iter().position(|r| {
                r.node_raw == node_raw && r.pseudo == pseudo && r.name.as_str() == name
            }) {
                Some(index) => index,
                None => {
                    let progress = initial_css_progress(anim);
                    let playing = matches!(
                        &anim.state,
                        AnimationState::Running | AnimationState::Pending
                    );
                    rt.css.push(CssRun {
                        node_raw,
                        pseudo,
                        name: name.to_owned(),
                        playing,
                        start_ms: now_ms - progress * duration_ms,
                        progress,
                    });
                    rt.css.len() - 1
                }
            };
        let entry = &mut rt.css[index];
        match action {
            CssAction::Cancel => {
                entry.playing = false;
                entry.progress = 0.0;
            }
            CssAction::Play => {
                if entry.playing {
                    let (progress, direction) = css_progress_at(anim, entry.start_ms, now_ms);
                    entry.progress = progress;
                    anim.current_direction = direction;
                } else {
                    entry.start_ms = now_ms - entry.progress * duration_ms;
                    entry.playing = true;
                }
            }
            CssAction::Pause => {
                if entry.playing {
                    let (progress, direction) = css_progress_at(anim, entry.start_ms, now_ms);
                    entry.progress = progress;
                    entry.playing = false;
                    anim.current_direction = direction;
                }
            }
            CssAction::Finish => {
                if !matches!(&anim.iteration_state, KeyframesIterationState::Infinite(_)) {
                    entry.playing = false;
                    entry.progress = 1.0;
                }
            }
        }
        anim.state = AnimationState::Paused(entry.progress);
        true
    });
    if changed {
        if let Some(el) = doc.element_mut(node) {
            el.set_may_have_animations();
        }
        doc.set_restyle_hint(node, RestyleHint::RESTYLE_SELF);
    }
    changed
}

fn ensure_anim_timer(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>) {
    ANIM.with(|cell| {
        let mut rt = cell.borrow_mut();
        if let Some(id) = rt.timer_id {
            let alive = with_state(|s| s.timers.entries.iter().any(|e| e.id == id && !e.cancelled));
            if !alive {
                rt.timer_id = None;
            }
        }
    });
    if !has_running_animations() {
        return;
    }
    let already = ANIM.with(|cell| cell.borrow().timer_id.is_some());
    if already {
        return;
    }
    let atom = vm.intern("__ks_anim_tick");
    let callback = vm.register_native(atom, anim_timer_tick);
    let id = with_state_mut(|s| {
        s.timers
            .schedule(16.0, Some(16.0), callback, Vec::new(), false)
    });
    ANIM.with(|cell| cell.borrow_mut().timer_id = Some(id));
}

fn has_running_animations() -> bool {
    ANIM.with(|cell| {
        let rt = cell.borrow();
        if rt.css.iter().any(|run| run.playing) {
            return true;
        }
        rt.effects.iter().any(|effect| {
            !effect.canceled
                && effect.playback.hold_ms.is_none()
                && effect.playback.start_ms.is_some()
                && effect.playback.rate != 0.0
        })
    })
}

fn anim_timer_tick(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let now_ms = with_state(|s| s.timers.now_ms);
    let running = with_state_mut(|s| {
        let doc = &mut s.page.doc;
        let css_running = sync_css(doc, now_ms);
        let waapi_running = tick_waapi(doc, now_ms);
        let running = css_running || waapi_running;
        if running {
            s.page.layout_dirty = true;
        }
        running
    });
    if !running {
        let id = ANIM.with(|cell| cell.borrow_mut().timer_id.take());
        if let Some(id) = id {
            with_state_mut(|s| s.timers.cancel(id));
        }
    }
    Ok(Value::UNDEFINED)
}

fn initial_css_progress(anim: &Animation) -> f64 {
    match &anim.state {
        AnimationState::Paused(progress) => *progress,
        AnimationState::Running => {
            if anim.duration > 0.0 {
                ((0.0 - anim.started_at) / anim.duration).clamp(0.0, 1.0)
            } else {
                0.0
            }
        }
        AnimationState::Finished => 1.0,
        AnimationState::Pending | AnimationState::Canceled => 0.0,
    }
}

fn css_progress_at(anim: &Animation, start_ms: f64, now_ms: f64) -> (f64, AnimationDirection) {
    let duration_ms = anim.duration * 1000.0;
    if duration_ms <= 0.0 {
        return (0.0, anim.current_direction);
    }
    let local_ms = now_ms - start_ms - anim.delay * 1000.0;
    if local_ms < 0.0 {
        return (0.0, anim.current_direction);
    }
    let max_iterations = match &anim.iteration_state {
        KeyframesIterationState::Infinite(_) => f64::INFINITY,
        KeyframesIterationState::Finite(_, max) => *max,
    };
    let total = (local_ms / duration_ms).min(max_iterations);
    let iteration = if total.is_finite() {
        total.floor()
    } else {
        0.0
    };
    let mut fraction = total - iteration;
    if max_iterations.is_finite() && total == max_iterations {
        fraction = 1.0;
    }
    let forwards = match anim.direction {
        AnimationDirection::Normal => true,
        AnimationDirection::Reverse => false,
        AnimationDirection::Alternate | AnimationDirection::AlternateReverse => {
            let d = iteration + f64::from(anim.direction == AnimationDirection::AlternateReverse);
            d % 2.0 == 0.0
        }
    };
    let progress = if forwards { fraction } else { 1.0 - fraction };
    let direction = if forwards {
        AnimationDirection::Normal
    } else {
        AnimationDirection::Reverse
    };
    (progress.clamp(0.0, 1.0), direction)
}

fn sync_css(doc: &mut Document, now_ms: f64) -> bool {
    let animations = doc.animations().clone();
    let mut restyle: Vec<NodeId> = Vec::new();
    let mut running = false;
    let mut seen: Vec<(i32, i32, String)> = Vec::new();
    ANIM.with(|cell| {
        let mut rt = cell.borrow_mut();
        let mut sets = animations.sets.write();
        for (key, set) in sets.iter_mut() {
            let Some(node) = key_node(key) else {
                continue;
            };
            let pseudo = pseudo_index(key);
            for anim in set.animations.iter_mut() {
                let name = anim.name.to_string();
                let node_raw = node.raw() as i32;
                let index = match rt.css.iter().position(|r| {
                    r.node_raw == node_raw && r.pseudo == pseudo && r.name.as_str() == name.as_str()
                }) {
                    Some(index) => index,
                    None => {
                        let progress = initial_css_progress(anim);
                        let playing = matches!(
                            &anim.state,
                            AnimationState::Running | AnimationState::Pending
                        );
                        let duration_ms = anim.duration * 1000.0;
                        rt.css.push(CssRun {
                            node_raw,
                            pseudo,
                            name: name.clone(),
                            playing,
                            start_ms: now_ms - progress * duration_ms,
                            progress,
                        });
                        rt.css.len() - 1
                    }
                };
                let entry = &mut rt.css[index];
                if entry.playing {
                    let (progress, direction) = css_progress_at(anim, entry.start_ms, now_ms);
                    entry.progress = progress;
                    anim.current_direction = direction;
                    running = true;
                }
                anim.state = AnimationState::Paused(entry.progress);
                seen.push((node_raw, pseudo, name));
                if !restyle.contains(&node) {
                    restyle.push(node);
                }
            }
        }
        rt.css.retain(|run| {
            seen.iter().any(|(node_raw, pseudo, name)| {
                *node_raw == run.node_raw && *pseudo == run.pseudo && name == &run.name
            })
        });
    });
    for node in restyle {
        if let Some(el) = doc.element_mut(node) {
            el.set_may_have_animations();
        }
        doc.set_restyle_hint(node, RestyleHint::RESTYLE_SELF);
    }
    running
}

fn tick_waapi(doc: &mut Document, now_ms: f64) -> bool {
    let animations = doc.animations().clone();
    let mut restyle: Vec<NodeId> = Vec::new();
    let mut running = false;
    ANIM.with(|cell| {
        let mut rt = cell.borrow_mut();
        let mut sets = animations.sets.write();
        for effect in rt.effects.iter_mut() {
            if !doc.is_in_document(effect.target) {
                continue;
            }
            let local = if effect.canceled {
                None
            } else {
                effect.playback.local_time(now_ms)
            };
            let timing = computed_timing(&effect.timing, local, effect.playback.rate);
            let set = sets.entry(set_key(effect.target)).or_default();
            let fresh = ensure_script_animation(set, effect);
            let Some(entry) = set
                .script_animations
                .iter_mut()
                .find(|a| a.id() == u64::from(effect.id))
            else {
                continue;
            };
            if entry.set_progress(timing.progress) || fresh {
                restyle.push(effect.target);
            }
            running |= effect.is_running(now_ms, &timing);
        }
    });
    for node in restyle {
        if let Some(el) = doc.element_mut(node) {
            el.set_may_have_animations();
        }
        doc.set_restyle_hint(node, RestyleHint::RESTYLE_SELF);
    }
    running
}

fn ensure_script_animation(set: &mut ElementAnimationSet, effect: &ScriptEffect) -> bool {
    let id = u64::from(effect.id);
    if set.script_animations.iter().any(|a| a.id() == id) {
        return false;
    }
    let at = set.script_animations.partition_point(|a| a.id() < id);
    set.script_animations
        .insert(at, ScriptAnimation::new(id, effect.keyframes.clone()));
    true
}

fn prune_stale_effects(doc: &Document) {
    let animations = doc.animations().clone();
    ANIM.with(|cell| {
        let mut rt = cell.borrow_mut();
        let sets = animations.sets.read();
        rt.effects.retain(|effect| {
            let key = set_key(effect.target);
            sets.get(&key).is_some_and(|set| {
                set.script_animations
                    .iter()
                    .any(|a| a.id() == u64::from(effect.id))
            })
        });
    });
}

fn collect_css_animations(doc: &Document, root: Option<(NodeId, bool)>) -> Vec<CssAnimData> {
    let runs: Vec<(i32, i32, String, bool)> = ANIM.with(|cell| {
        cell.borrow()
            .css
            .iter()
            .map(|run| (run.node_raw, run.pseudo, run.name.clone(), run.playing))
            .collect()
    });
    let sets = doc.animations().sets.read();
    let mut out = Vec::new();
    for (key, set) in sets.iter() {
        let Some(node) = key_node(key) else {
            continue;
        };
        if !doc.is_in_document(node) {
            continue;
        }
        if let Some((root_node, subtree)) = root {
            let included =
                node == root_node || (subtree && doc.is_descendant_of(node, root_node, false));
            if !included {
                continue;
            }
        }
        let pseudo = pseudo_index(key);
        for anim in &set.animations {
            if anim.state == AnimationState::Canceled {
                continue;
            }
            let end_time = match &anim.iteration_state {
                KeyframesIterationState::Infinite(_) => f64::INFINITY,
                KeyframesIterationState::Finite(_, max) => {
                    (anim.delay + anim.duration * *max) * 1000.0
                }
            };
            let name = anim.name.to_string();
            let node_raw = node.raw() as i32;
            let playing = runs
                .iter()
                .find(|(run_node, run_pseudo, run_name, _)| {
                    *run_node == node_raw && *run_pseudo == pseudo && run_name == &name
                })
                .map(|(_, _, _, playing)| *playing);
            let play_state = match playing {
                Some(true) => "running",
                Some(false) => "paused",
                None => match &anim.state {
                    AnimationState::Running | AnimationState::Pending => "running",
                    AnimationState::Paused(_) => "paused",
                    AnimationState::Finished => "finished",
                    AnimationState::Canceled => "idle",
                },
            };
            out.push(CssAnimData {
                node_raw,
                pseudo,
                name,
                end_time,
                play_state,
            });
        }
    }
    out
}

fn collect_transition_animations(
    doc: &Document,
    root: Option<(NodeId, bool)>,
) -> Vec<TransitionAnimData> {
    let sets = doc.animations().sets.read();
    let mut out = Vec::new();
    for (key, set) in sets.iter() {
        let Some(node) = key_node(key) else {
            continue;
        };
        if !doc.is_in_document(node) {
            continue;
        }
        if let Some((root_node, subtree)) = root {
            let included =
                node == root_node || (subtree && doc.is_descendant_of(node, root_node, false));
            if !included {
                continue;
            }
        }
        let pseudo = pseudo_index(key);
        for transition in &set.transitions {
            if matches!(
                transition.state,
                AnimationState::Canceled | AnimationState::Finished
            ) {
                continue;
            }
            let play_state = match &transition.state {
                AnimationState::Paused(_) => "paused",
                AnimationState::Pending | AnimationState::Running => "running",
                _ => "idle",
            };
            let end_time =
                (transition.delay + transition.property_animation.duration).max(0.0) * 1000.0;
            out.push(TransitionAnimData {
                node_raw: node.raw() as i32,
                pseudo,
                name: transition_property_name(transition),
                end_time,
                play_state,
            });
        }
    }
    out
}

fn collect_waapi_animations(doc: &Document, root: Option<(NodeId, bool)>) -> Vec<WaapiAnimData> {
    let mut out = Vec::new();
    ANIM.with(|cell| {
        let rt = cell.borrow();
        for effect in &rt.effects {
            if effect.canceled || !doc.is_in_document(effect.target) {
                continue;
            }
            if let Some((root_node, subtree)) = root {
                let included = effect.target == root_node
                    || (subtree && doc.is_descendant_of(effect.target, root_node, false));
                if !included {
                    continue;
                }
            }
            let timing = computed_timing(&effect.timing, None, effect.playback.rate);
            let play_state = if effect.playback.hold_ms.is_some() {
                "paused"
            } else {
                "running"
            };
            out.push(WaapiAnimData {
                id: effect.id as i32,
                node_raw: effect.target.raw() as i32,
                end_time: timing.end_time,
                play_state,
            });
        }
    });
    out
}

fn key_node(key: &AnimationSetKey) -> Option<NodeId> {
    u32::try_from(key.node.id()).ok().and_then(NodeId::from_raw)
}

fn pseudo_index(key: &AnimationSetKey) -> i32 {
    key.pseudo_element.map(|p| p.index() as i32).unwrap_or(-1)
}

fn set_key(node: NodeId) -> AnimationSetKey {
    AnimationSetKey::new_for_non_pseudo(OpaqueNode(node.raw() as usize))
}

impl Playback {
    fn local_time(&self, now_ms: f64) -> Option<f64> {
        self.hold_ms
            .or_else(|| self.start_ms.map(|start| (now_ms - start) * self.rate))
    }
}

impl ScriptEffect {
    fn is_running(&self, now_ms: f64, timing: &ComputedTiming) -> bool {
        if self.canceled
            || self.playback.hold_ms.is_some()
            || self.playback.start_ms.is_none()
            || self.playback.rate == 0.0
        {
            return false;
        }
        let Some(local) = self.playback.local_time(now_ms) else {
            return false;
        };
        if self.playback.rate > 0.0 {
            local < timing.end_time
        } else {
            local > 0.0
        }
    }
}

fn parse_easing(text: &str) -> Result<ComputedTimingFunction, String> {
    let url = UrlExtraData::from(url::Url::parse("about:kitesurf-easing").expect("static url"));
    let context = ParserContext::new(
        Origin::Author,
        &url,
        None,
        ParsingMode::DEFAULT,
        QuirksMode::NoQuirks,
        Default::default(),
        None,
        None,
        Default::default(),
    );
    let mut parser = Parser::new(text);
    parser
        .parse_entirely(|p| TimingFunction::parse(&context, p))
        .map(|t| t.to_computed_value_without_context())
        .map_err(|_| format!("'{text}' is not a valid value for easing"))
}

fn computed_timing(t: &Timing, local_time: Option<f64>, rate: f64) -> ComputedTiming {
    let active_duration = if t.duration == 0.0 || t.iterations == 0.0 {
        0.0
    } else {
        t.duration * t.iterations
    };
    let end_time = (t.delay + active_duration + t.end_delay).max(0.0);
    let Some(local) = local_time else {
        return ComputedTiming {
            end_time,
            progress: None,
        };
    };
    let before_active = t.delay.min(end_time).max(0.0);
    let active_after = (t.delay + active_duration).min(end_time).max(0.0);
    let backwards = rate < 0.0;
    let phase = if local < before_active || (backwards && local == before_active) {
        Phase::Before
    } else if local > active_after || (!backwards && local >= active_after) {
        Phase::After
    } else {
        Phase::Active
    };
    let active_time = match phase {
        Phase::Before => {
            matches!(t.fill, Fill::Backwards | Fill::Both).then(|| (local - t.delay).max(0.0))
        }
        Phase::Active => Some(local - t.delay),
        Phase::After => matches!(t.fill, Fill::Forwards | Fill::Both)
            .then(|| (local - t.delay).min(active_duration).max(0.0)),
    };
    let Some(active_time) = active_time else {
        return ComputedTiming {
            end_time,
            progress: None,
        };
    };
    let overall = if t.duration == 0.0 {
        if phase == Phase::Before {
            0.0
        } else {
            t.iterations
        }
    } else {
        active_time / t.duration
    } + t.iteration_start;
    let mut simple = if overall.is_infinite() {
        t.iteration_start % 1.0
    } else {
        overall % 1.0
    };
    if simple == 0.0
        && matches!(phase, Phase::Active | Phase::After)
        && active_time == active_duration
        && t.iterations != 0.0
    {
        simple = 1.0;
    }
    let current_iteration = if phase == Phase::After && t.iterations.is_infinite() {
        f64::INFINITY
    } else if simple == 1.0 {
        overall.floor() - 1.0
    } else {
        overall.floor()
    };
    let forwards = match t.direction {
        Direction::Normal => true,
        Direction::Reverse => false,
        Direction::Alternate | Direction::AlternateReverse => {
            let d = current_iteration + f64::from(t.direction == Direction::AlternateReverse);
            d.is_infinite() || d % 2.0 == 0.0
        }
    };
    let directed = if forwards { simple } else { 1.0 - simple };
    let before_flag =
        if (phase == Phase::Before && forwards) || (phase == Phase::After && !forwards) {
            BeforeFlag::Set
        } else {
            BeforeFlag::Unset
        };
    let progress = t.easing.calculate_output(directed, before_flag, 1e-7);
    ComputedTiming {
        end_time,
        progress: Some(progress),
    }
}

fn parse_timing(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    options: Value,
) -> Result<Timing, JsError> {
    let easing = parse_easing("linear").expect("linear easing parses");
    let mut timing = Timing {
        delay: 0.0,
        end_delay: 0.0,
        duration: 0.0,
        iterations: 1.0,
        iteration_start: 0.0,
        direction: Direction::Normal,
        fill: Fill::None,
        easing,
    };
    if let Some(duration) = options.as_f64() {
        timing.duration = duration.max(0.0);
        return Ok(timing);
    }
    if !options.is_object() {
        return Ok(timing);
    }
    timing.delay = prop_number(vm, host, options, "delay", 0.0);
    timing.end_delay = prop_number(vm, host, options, "endDelay", 0.0);
    timing.iterations = prop_number(vm, host, options, "iterations", 1.0);
    timing.iteration_start = prop_number(vm, host, options, "iterationStart", 0.0);
    if let Ok(v) = get_prop(vm, host, options, "duration")
        && !v.is_string()
    {
        timing.duration = v.as_f64().unwrap_or(0.0).max(0.0);
    }
    if let Ok(v) = get_prop(vm, host, options, "direction")
        && !v.is_undefined()
    {
        timing.direction = parse_direction(&str_of(vm, host, v));
    }
    if let Ok(v) = get_prop(vm, host, options, "fill")
        && !v.is_undefined()
    {
        timing.fill = parse_fill(&str_of(vm, host, v));
    }
    if let Ok(v) = get_prop(vm, host, options, "easing")
        && !v.is_undefined()
    {
        let text = str_of(vm, host, v);
        timing.easing =
            parse_easing(&text).map_err(|msg| JsError::new(ErrorKind::TypeError, msg))?;
    }
    Ok(timing)
}

fn prop_number(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: Value,
    name: &str,
    default: f64,
) -> f64 {
    match get_prop(vm, host, obj, name) {
        Ok(v) if !v.is_undefined() && !v.is_null() => v.as_f64().unwrap_or(default),
        _ => default,
    }
}

fn parse_direction(value: &str) -> Direction {
    match value {
        "reverse" => Direction::Reverse,
        "alternate" => Direction::Alternate,
        "alternate-reverse" => Direction::AlternateReverse,
        _ => Direction::Normal,
    }
}

fn parse_fill(value: &str) -> Fill {
    match value {
        "forwards" => Fill::Forwards,
        "backwards" => Fill::Backwards,
        "both" => Fill::Both,
        _ => Fill::None,
    }
}

fn read_keyframes(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> Vec<KeyframeInput> {
    if !value.is_object() {
        return Vec::new();
    }
    let length = get_prop(vm, host, value, "length")
        .ok()
        .and_then(|v| v.as_f64());
    match length {
        Some(len) if len.is_finite() && len >= 0.0 => {
            read_array_keyframes(vm, host, value, len as usize)
        }
        _ => read_object_keyframes(vm, host, value),
    }
}

fn read_array_keyframes(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    len: usize,
) -> Vec<KeyframeInput> {
    let len = len.min(1024);
    let mut frames = Vec::with_capacity(len);
    for index in 0..len {
        let frame =
            get_element(vm, host, value, Value::from_i32(index as i32)).unwrap_or(Value::UNDEFINED);
        if frame.is_object() {
            frames.push(read_frame(vm, host, frame));
        }
    }
    assign_offsets(&mut frames);
    frames
}

fn read_frame(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, frame: Value) -> KeyframeInput {
    let offset = get_prop(vm, host, frame, "offset")
        .ok()
        .and_then(|v| v.as_f64())
        .map(|n| n.clamp(0.0, 1.0) as f32);
    let easing = get_prop(vm, host, frame, "easing")
        .ok()
        .filter(|v| !v.is_undefined())
        .map(|v| str_of(vm, host, v))
        .filter(|s| !s.is_empty());
    let mut props = Vec::new();
    let keys = own_enumerable_keys(vm, host, frame).unwrap_or_default();
    let names: Vec<String> = keys
        .into_iter()
        .filter(|k| k.is_string())
        .map(|k| with_js_str(vm, k, |s| s.to_owned()))
        .collect();
    for name in names {
        if matches!(name.as_str(), "offset" | "easing" | "composite") {
            continue;
        }
        let Ok(v) = get_prop(vm, host, frame, &name) else {
            continue;
        };
        if v.is_undefined() || v.is_null() || v.is_object() {
            continue;
        }
        props.push((css_property_name(&name), str_of(vm, host, v)));
    }
    KeyframeInput {
        offset,
        easing,
        props,
    }
}

fn read_object_keyframes(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Vec<KeyframeInput> {
    let keys = own_enumerable_keys(vm, host, value).unwrap_or_default();
    let names: Vec<String> = keys
        .into_iter()
        .filter(|k| k.is_string())
        .map(|k| with_js_str(vm, k, |s| s.to_owned()))
        .collect();
    let mut frames: Vec<KeyframeInput> = Vec::new();
    for name in names {
        if matches!(name.as_str(), "offset" | "easing" | "composite") {
            continue;
        }
        let Ok(list) = get_prop(vm, host, value, &name) else {
            continue;
        };
        let Some(len) = get_prop(vm, host, list, "length")
            .ok()
            .and_then(|v| v.as_f64())
        else {
            continue;
        };
        let len = (len.max(0.0) as usize).min(1024);
        if frames.len() < len {
            frames.resize_with(len, || KeyframeInput {
                offset: None,
                easing: None,
                props: Vec::new(),
            });
        }
        let prop = css_property_name(&name);
        for (index, frame) in frames.iter_mut().enumerate().take(len) {
            let Ok(item) = get_element(vm, host, list, Value::from_i32(index as i32)) else {
                continue;
            };
            if item.is_undefined() || item.is_null() || item.is_object() {
                continue;
            }
            frame.props.push((prop.clone(), str_of(vm, host, item)));
        }
    }
    assign_offsets(&mut frames);
    frames
}

fn assign_offsets(frames: &mut [KeyframeInput]) {
    let count = frames.len();
    for (index, frame) in frames.iter_mut().enumerate() {
        if frame.offset.is_none() {
            frame.offset = Some(if count <= 1 {
                0.0
            } else {
                index as f32 / (count - 1) as f32
            });
        }
    }
}

fn css_property_name(name: &str) -> String {
    if name.starts_with("--") || name.contains('-') {
        return name.to_owned();
    }
    let mut out = String::with_capacity(name.len() + 4);
    for ch in name.chars() {
        if ch.is_ascii_uppercase() {
            out.push('-');
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}

fn build_keyframes(
    doc: &Document,
    frames: &[KeyframeInput],
) -> Result<Arc<KeyframesAnimation>, String> {
    let url = UrlExtraData::from(doc.base_url().clone());
    let lock = doc.shared_lock();
    let mut keyframes = Vec::with_capacity(frames.len());
    for frame in frames {
        let offset = frame.offset.unwrap_or(0.0).clamp(0.0, 1.0);
        let mut block = PropertyDeclarationBlock::new();
        for (name, value) in &frame.props {
            add_keyframe_decl(&mut block, name, value, &url);
        }
        if let Some(easing) = &frame.easing {
            parse_easing(easing)?;
            add_keyframe_decl(&mut block, "animation-timing-function", easing, &url);
        }
        let keyframe = Keyframe {
            selector: KeyframeSelectors::new_for_unit_testing(vec![KeyframePercentage::new(
                offset,
            )]),
            block: Arc::new(lock.wrap(block)),
            source_location: SourceLocation { line: 0, column: 0 },
        };
        keyframes.push(Arc::new(lock.wrap(keyframe)));
    }
    let guard = lock.read();
    Ok(Arc::new(KeyframesAnimation::from_keyframes(
        &keyframes, None, &guard,
    )))
}

fn add_keyframe_decl(
    block: &mut PropertyDeclarationBlock,
    name: &str,
    value: &str,
    url: &UrlExtraData,
) {
    let Ok(id) = PropertyId::parse_enabled_for_all_content(name) else {
        return;
    };
    let mut declarations = SourcePropertyDeclaration::default();
    let parsed = parse_one_declaration_into(
        &mut declarations,
        id,
        value,
        Origin::Author,
        url,
        None,
        ParsingMode::DEFAULT,
        QuirksMode::NoQuirks,
        CssRuleType::Keyframe,
    );
    if parsed.is_ok() {
        block.extend(declarations.drain(), Importance::Normal);
    }
}
