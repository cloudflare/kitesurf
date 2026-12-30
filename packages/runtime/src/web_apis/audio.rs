// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Silent WebAudio graph bindings: contexts, nodes, params and buffers.

use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::{ObjectId, Value};
use wind::vm::{NativeFnPtr, Vm};

use crate::state::{
    install_accessor, install_ctor, install_data, install_method, make_js_array, make_proto,
    with_state,
};

use super::event_dispatch::dispatch_object_event;
use super::event_init::create_event_obj;
use super::helpers::{
    arg, array_len, bool_val, define_hidden, define_prop, define_str_prop, get_hidden,
    get_prop_named, global_value, illegal_constructor, new_object_with_proto, promise_resolve,
    proto_of_global, set_prop_named, str_value, this_obj,
};

type Hooks<'a> = &'a mut dyn HostHooks<Vm>;
type Res = Result<Value, JsError>;
type ObjRes = Result<ObjectId, JsError>;

const DEFAULT_SAMPLE_RATE: f64 = 44100.0;
const PARAM_MIN: f64 = f32::MIN as f64;
const PARAM_MAX: f64 = f32::MAX as f64;
const MAX_CHANNELS: usize = 32;
const MAX_BUFFER_LENGTH: usize = 4_194_304;

macro_rules! node_fields {
    ($vm:ident, $host:ident, $obj:ident;) => {};
    ($vm:ident, $host:ident, $obj:ident; num $key:literal = $value:expr; $($rest:tt)*) => {
        num_prop($vm, $host, $obj, $key, $value); node_fields!($vm, $host, $obj; $($rest)*);
    };
    ($vm:ident, $host:ident, $obj:ident; str $key:literal = $value:expr; $($rest:tt)*) => {
        str_prop($vm, $host, $obj, $key, $value); node_fields!($vm, $host, $obj; $($rest)*);
    };
    ($vm:ident, $host:ident, $obj:ident; null $key:literal; $($rest:tt)*) => {
        define_prop($vm, $host, $obj, $key, Value::NULL); node_fields!($vm, $host, $obj; $($rest)*);
    };
    ($vm:ident, $host:ident, $obj:ident; bool $key:literal = $value:expr; $($rest:tt)*) => {
        define_prop($vm, $host, $obj, $key, bool_val($value)); node_fields!($vm, $host, $obj; $($rest)*);
    };
    ($vm:ident, $host:ident, $obj:ident; param $key:literal = $value:expr; $($rest:tt)*) => {
        let param = make_param($vm, $host, $value, PARAM_MIN, PARAM_MAX)?; define_prop($vm, $host, $obj, $key, Value::from_object(param)); node_fields!($vm, $host, $obj; $($rest)*);
    };
    ($vm:ident, $host:ident, $obj:ident; range $key:literal = $value:expr, $min:expr, $max:expr; $($rest:tt)*) => {
        let param = make_param($vm, $host, $value, $min, $max)?; define_prop($vm, $host, $obj, $key, Value::from_object(param)); node_fields!($vm, $host, $obj; $($rest)*);
    };
}
macro_rules! node_factory {
    ($name:ident, $ctor:literal, $io:expr; $($spec:tt)*) => {
        fn $name(vm: &mut Vm, host: Hooks<'_>, this: Value, _args: &[Value]) -> Res {
            let obj = make_node(vm, host, $ctor, this, $io)?;
            node_fields!(vm, host, obj; $($spec)*);
            Ok(Value::from_object(obj))
        }
    };
}
macro_rules! install_methods {
    ($vm:ident, $host:ident, $proto:ident; $($name:literal => $func:expr),* $(,)?) => {
        $( install_method($vm, $host, $proto, $name, $func); )*
    };
}
macro_rules! set_hidden_prop {
    ($vm:ident, $host:ident, $obj:ident; $key:literal, $value:expr) => {
        define_hidden($vm, $host, $obj, $key, $value);
    };
}
macro_rules! state_fn {
    ($name:ident, $state:literal) => {
        fn $name(vm: &mut Vm, host: Hooks<'_>, this: Value, _args: &[Value]) -> Res {
            set_context_state(vm, host, this, $state)
        }
    };
}
fn positive(value: f64, fallback: f64) -> f64 {
    if value > 0.0 { value } else { fallback }
}
fn count_value(v: Value, fallback: usize) -> usize {
    let raw = v.as_f64().unwrap_or(-1.0);
    if raw >= 0.0 { raw as usize } else { fallback }
}
fn number_value(v: Value, fallback: f64) -> f64 {
    v.as_f64().filter(|raw| raw.is_finite()).unwrap_or(fallback)
}
fn num_prop(vm: &mut Vm, host: Hooks<'_>, obj: ObjectId, name: &str, value: f64) {
    define_prop(vm, host, obj, name, Value::from_number(value));
}
fn str_prop(vm: &mut Vm, host: Hooks<'_>, obj: ObjectId, name: &str, text: &str) {
    define_str_prop(vm, host, obj, name, text);
}
fn val_prop(vm: &mut Vm, host: Hooks<'_>, obj: ObjectId, name: &str, value: Value) {
    define_prop(vm, host, obj, name, value);
}
fn prop_of(vm: &mut Vm, host: Hooks<'_>, obj: Value, name: &str) -> Value {
    if !obj.is_object() {
        return Value::UNDEFINED;
    }
    get_prop_named(vm, host, obj, name).unwrap_or(Value::UNDEFINED)
}
fn hidden_value(vm: &mut Vm, host: Hooks<'_>, obj: ObjectId, name: &str) -> Value {
    get_hidden(vm, host, obj, name).unwrap_or(Value::UNDEFINED)
}
fn new_instance(vm: &mut Vm, host: Hooks<'_>, ctor: &str) -> ObjRes {
    let proto = proto_of_global(vm, host, ctor)?;
    let node = proto_of_global(vm, host, "AudioNode")?;
    let proto = proto.or(node).or(vm.intrinsics.object_proto);
    Ok(new_object_with_proto(vm, proto))
}

fn make_node(vm: &mut Vm, host: Hooks<'_>, ctor: &str, context: Value, io: (i32, i32)) -> ObjRes {
    let (inputs, outputs) = io;
    let obj = new_instance(vm, host, ctor)?;
    val_prop(vm, host, obj, "context", context);
    num_prop(vm, host, obj, "numberOfInputs", inputs as f64);
    num_prop(vm, host, obj, "numberOfOutputs", outputs as f64);
    num_prop(vm, host, obj, "channelCount", 2.0);
    Ok(obj)
}
fn make_param(vm: &mut Vm, host: Hooks<'_>, value: f64, min: f64, max: f64) -> ObjRes {
    let obj = new_instance(vm, host, "AudioParam")?;
    num_prop(vm, host, obj, "value", value);
    num_prop(vm, host, obj, "defaultValue", value);
    num_prop(vm, host, obj, "minValue", min);
    num_prop(vm, host, obj, "maxValue", max);
    Ok(obj)
}
fn param_ramp(vm: &mut Vm, host: Hooks<'_>, this: Value, args: &[Value]) -> Res {
    let obj = this_obj(this)?;
    let value = Value::from_number(number_value(arg(args, 0), 0.0));
    let target = Value::from_object(obj);
    set_prop_named(vm, host, target, "value", value)?;
    Ok(this)
}
fn param_return_this(_vm: &mut Vm, _host: Hooks<'_>, this: Value, _args: &[Value]) -> Res {
    Ok(this)
}
fn audio_noop(_vm: &mut Vm, _host: Hooks<'_>, _this: Value, _args: &[Value]) -> Res {
    Ok(Value::UNDEFINED)
}
fn node_connect(_vm: &mut Vm, _host: Hooks<'_>, _this: Value, args: &[Value]) -> Res {
    Ok(arg(args, 0))
}
fn make_float32(vm: &mut Vm, host: Hooks<'_>, len: usize) -> Value {
    let ctor = global_value(vm, "Float32Array");
    let size = Value::from_u32(len as u32);
    if ctor.is_object()
        && let Ok(array) = vm.construct_value_with_target(host, ctor, &[size], ctor)
    {
        return array;
    }
    make_js_array(vm, host, &[], None)
}
fn make_audio_buffer(vm: &mut Vm, host: Hooks<'_>, ch: usize, len: usize, rate: f64) -> ObjRes {
    let ch = ch.clamp(1, MAX_CHANNELS);
    let len = len.min(MAX_BUFFER_LENGTH);
    let rate = positive(rate, DEFAULT_SAMPLE_RATE);
    let obj = new_instance(vm, host, "AudioBuffer")?;
    let mut data = Vec::with_capacity(ch);
    for _ in 0..ch {
        data.push(make_float32(vm, host, len));
    }
    let list = make_js_array(vm, host, &data, None);
    set_hidden_prop!(vm, host, obj; "__ks_audio_channels", list);
    num_prop(vm, host, obj, "numberOfChannels", ch as f64);
    num_prop(vm, host, obj, "length", len as f64);
    num_prop(vm, host, obj, "sampleRate", rate);
    num_prop(vm, host, obj, "duration", len as f64 / rate);
    Ok(obj)
}
fn buffer_channel(vm: &mut Vm, host: Hooks<'_>, this: Value, channel: usize) -> Res {
    let obj = this_obj(this)?;
    let list = hidden_value(vm, host, obj, "__ks_audio_channels");
    if !list.is_object() || channel >= array_len(vm, host, list) {
        return Ok(make_float32(vm, host, 0));
    }
    wind::vm::get_element(vm, host, list, Value::from_u32(channel as u32))
}
fn buffer_ctor(vm: &mut Vm, host: Hooks<'_>, _this: Value, args: &[Value]) -> Res {
    let options = arg(args, 0);
    let channel_value = prop_of(vm, host, options, "numberOfChannels");
    let length_value = prop_of(vm, host, options, "length");
    let rate_value = prop_of(vm, host, options, "sampleRate");
    let channels = count_value(channel_value, 1).max(1);
    let length = count_value(length_value, 0);
    let rate = number_value(rate_value, DEFAULT_SAMPLE_RATE);
    let buf = make_audio_buffer(vm, host, channels, length, rate)?;
    Ok(Value::from_object(buf))
}
fn buffer_get_channel_data(vm: &mut Vm, host: Hooks<'_>, this: Value, args: &[Value]) -> Res {
    let channel = count_value(arg(args, 0), 0);
    buffer_channel(vm, host, this, channel)
}
fn make_listener(vm: &mut Vm, host: Hooks<'_>) -> ObjRes {
    let obj = new_instance(vm, host, "AudioListener")?;
    node_fields!(vm, host, obj;
        param "positionX" = 0.0; param "positionY" = 0.0; param "positionZ" = 0.0;
        param "forwardX" = 0.0; param "forwardY" = 0.0; param "forwardZ" = -1.0;
        param "upX" = 0.0; param "upY" = 1.0; param "upZ" = 0.0;
    );
    Ok(obj)
}

node_factory!(create_gain, "GainNode", (1, 1);
    param "gain" = 1.0;
);
node_factory!(create_buffer_source, "AudioBufferSourceNode", (0, 1);
    null "buffer"; bool "loop" = false; num "loopStart" = 0.0; num "loopEnd" = 0.0;
    null "onended"; param "playbackRate" = 1.0; param "detune" = 0.0;
);
node_factory!(create_oscillator, "OscillatorNode", (0, 1);
    str "type" = "sine"; null "onended"; param "frequency" = 440.0; param "detune" = 0.0;
);
node_factory!(create_biquad_filter, "BiquadFilterNode", (1, 1);
    str "type" = "lowpass"; range "frequency" = 350.0, 0.0, 22050.0;
    param "detune" = 0.0; param "Q" = 1.0; param "gain" = 0.0;
);
node_factory!(create_panner, "PannerNode", (1, 1);
    str "panningModel" = "equalpower"; str "distanceModel" = "inverse";
    param "positionX" = 0.0; param "positionY" = 0.0; param "positionZ" = 0.0;
    param "orientationX" = 1.0; param "orientationY" = 0.0; param "orientationZ" = 0.0;
);
node_factory!(create_stereo_panner, "StereoPannerNode", (1, 1);
    range "pan" = 0.0, -1.0, 1.0;
);
node_factory!(create_analyser, "AnalyserNode", (1, 1);
    num "fftSize" = 2048.0; num "frequencyBinCount" = 1024.0;
    num "minDecibels" = -100.0; num "maxDecibels" = -30.0; num "smoothingTimeConstant" = 0.8;
);
node_factory!(create_dynamics_compressor, "DynamicsCompressorNode", (1, 1);
    num "reduction" = 0.0; range "threshold" = -24.0, -100.0, 0.0; range "knee" = 30.0, 0.0, 40.0;
    range "ratio" = 12.0, 1.0, 20.0; range "attack" = 0.003, 0.0, 1.0; range "release" = 0.25, 0.0, 1.0;
);
node_factory!(create_delay, "DelayNode", (1, 1);
    param "delayTime" = 0.0;
);
node_factory!(create_convolver, "ConvolverNode", (1, 1);
    null "buffer"; bool "normalize" = true;
);
node_factory!(create_wave_shaper, "WaveShaperNode", (1, 1);
    null "curve"; str "oversample" = "none";
);
fn create_channel_splitter(vm: &mut Vm, host: Hooks<'_>, this: Value, args: &[Value]) -> Res {
    let channels = count_value(arg(args, 0), 6).clamp(1, MAX_CHANNELS) as i32;
    let obj = make_node(vm, host, "ChannelSplitterNode", this, (1, channels))?;
    Ok(Value::from_object(obj))
}
fn create_channel_merger(vm: &mut Vm, host: Hooks<'_>, this: Value, args: &[Value]) -> Res {
    let channels = count_value(arg(args, 0), 6).clamp(1, MAX_CHANNELS) as i32;
    let obj = make_node(vm, host, "ChannelMergerNode", this, (channels, 1))?;
    Ok(Value::from_object(obj))
}
fn create_media_element_source(vm: &mut Vm, host: Hooks<'_>, this: Value, args: &[Value]) -> Res {
    let obj = make_node(vm, host, "MediaElementAudioSourceNode", this, (0, 1))?;
    val_prop(vm, host, obj, "mediaElement", arg(args, 0));
    Ok(Value::from_object(obj))
}
fn create_stream_destination(vm: &mut Vm, host: Hooks<'_>, this: Value, _args: &[Value]) -> Res {
    let obj = make_node(vm, host, "MediaStreamAudioDestinationNode", this, (1, 1))?;
    Ok(Value::from_object(obj))
}
fn create_script_processor(vm: &mut Vm, host: Hooks<'_>, this: Value, args: &[Value]) -> Res {
    let size = count_value(arg(args, 0), 1024).max(1) as u32;
    let obj = make_node(vm, host, "ScriptProcessorNode", this, (1, 1))?;
    num_prop(vm, host, obj, "bufferSize", f64::from(size));
    val_prop(vm, host, obj, "onaudioprocess", Value::NULL);
    Ok(Value::from_object(obj))
}

fn new_base_context(vm: &mut Vm, host: Hooks<'_>, ctor: &str, rate: f64) -> ObjRes {
    let ctx = new_instance(vm, host, ctor)?;
    let ctx_value = Value::from_object(ctx);
    let now = host.now_ms();
    num_prop(vm, host, ctx, "sampleRate", rate);
    num_prop(vm, host, ctx, "baseLatency", 0.01);
    num_prop(vm, host, ctx, "outputLatency", 0.0);
    val_prop(vm, host, ctx, "onstatechange", Value::NULL);
    set_hidden_prop!(vm, host, ctx; "__ks_audio_start_ms", Value::from_number(now));
    let state = str_value(vm, "running");
    set_hidden_prop!(vm, host, ctx; "__ks_audio_state", state);
    let destination = make_node(vm, host, "AudioDestinationNode", ctx_value, (1, 0))?;
    num_prop(vm, host, destination, "maxChannelCount", 2.0);
    let destination_value = Value::from_object(destination);
    val_prop(vm, host, ctx, "destination", destination_value);
    let listener = make_listener(vm, host)?;
    val_prop(vm, host, ctx, "listener", Value::from_object(listener));
    Ok(ctx)
}
fn audio_context_ctor(vm: &mut Vm, host: Hooks<'_>, _this: Value, args: &[Value]) -> Res {
    let options = arg(args, 0);
    let rate_value = prop_of(vm, host, options, "sampleRate");
    let rate = number_value(rate_value, DEFAULT_SAMPLE_RATE);
    let rate = positive(rate, DEFAULT_SAMPLE_RATE);
    let ctx = new_base_context(vm, host, "AudioContext", rate)?;
    Ok(Value::from_object(ctx))
}
fn offline_context_ctor(vm: &mut Vm, host: Hooks<'_>, _this: Value, args: &[Value]) -> Res {
    let channels = count_value(arg(args, 0), 1).max(1);
    let length = count_value(arg(args, 1), 0);
    let rate = number_value(arg(args, 2), DEFAULT_SAMPLE_RATE);
    let rate = positive(rate, DEFAULT_SAMPLE_RATE);
    let ctx = new_base_context(vm, host, "OfflineAudioContext", rate)?;
    num_prop(vm, host, ctx, "length", length as f64);
    set_hidden_prop!(vm, host, ctx; "__ks_audio_channels", Value::from_number(channels as f64));
    set_hidden_prop!(vm, host, ctx; "__ks_audio_length", Value::from_number(length as f64));
    let state = str_value(vm, "suspended");
    set_hidden_prop!(vm, host, ctx; "__ks_audio_state", state);
    Ok(Value::from_object(ctx))
}
fn ctx_create_buffer(vm: &mut Vm, host: Hooks<'_>, _this: Value, args: &[Value]) -> Res {
    let channels = count_value(arg(args, 0), 1).max(1);
    let length = count_value(arg(args, 1), 0);
    let rate = number_value(arg(args, 2), DEFAULT_SAMPLE_RATE);
    let buf = make_audio_buffer(vm, host, channels, length, rate)?;
    Ok(Value::from_object(buf))
}
fn ctx_decode_audio_data(vm: &mut Vm, host: Hooks<'_>, _this: Value, args: &[Value]) -> Res {
    let buf = make_audio_buffer(vm, host, 1, 4410, DEFAULT_SAMPLE_RATE)?;
    let buf_value = Value::from_object(buf);
    let success = arg(args, 1);
    if wind::vm::is_callable(vm, success) {
        let _ = vm.call_value(success, Value::UNDEFINED, &[buf_value], host);
    }
    promise_resolve(vm, host, buf_value)
}
fn set_context_state(vm: &mut Vm, host: Hooks<'_>, this: Value, state: &str) -> Res {
    let obj = this_obj(this)?;
    let previous = hidden_value(vm, host, obj, "__ks_audio_state");
    let next = str_value(vm, state);
    set_hidden_prop!(vm, host, obj; "__ks_audio_state", next);
    if previous != next {
        let event = create_event_obj(vm, host, "Event", "statechange", false, false);
        let _ = dispatch_object_event(vm, host, obj, event);
    }
    promise_resolve(vm, host, Value::UNDEFINED)
}
state_fn!(ctx_resume, "running");
state_fn!(ctx_suspend, "suspended");
state_fn!(ctx_close, "closed");
fn offline_start_rendering(vm: &mut Vm, host: Hooks<'_>, this: Value, _args: &[Value]) -> Res {
    let obj = this_obj(this)?;
    let channels = hidden_value(vm, host, obj, "__ks_audio_channels");
    let channels = count_value(channels, 1).clamp(1, MAX_CHANNELS);
    let length = hidden_value(vm, host, obj, "__ks_audio_length");
    let length = count_value(length, 0);
    let rate = prop_of(vm, host, this, "sampleRate");
    let rate = number_value(rate, DEFAULT_SAMPLE_RATE);
    let buf = make_audio_buffer(vm, host, channels, length, rate)?;
    let state = str_value(vm, "closed");
    set_hidden_prop!(vm, host, obj; "__ks_audio_state", state);
    promise_resolve(vm, host, Value::from_object(buf))
}
fn audio_ctx_state_getter(vm: &mut Vm, host: Hooks<'_>, this: Value, _args: &[Value]) -> Res {
    let obj = this_obj(this)?;
    let state = hidden_value(vm, host, obj, "__ks_audio_state");
    if !state.is_string() {
        return Ok(str_value(vm, "running"));
    }
    Ok(state)
}
fn audio_ctx_time_getter(vm: &mut Vm, host: Hooks<'_>, this: Value, _args: &[Value]) -> Res {
    let obj = this_obj(this)?;
    let start = hidden_value(vm, host, obj, "__ks_audio_start_ms");
    let start = start.as_f64().unwrap_or(0.0);
    let elapsed = (host.now_ms() - start).max(0.0) / 1000.0;
    Ok(Value::from_number(elapsed))
}
fn install_illegal(vm: &mut Vm, host: Hooks<'_>, name: &str, proto: ObjectId) {
    install_ctor(vm, host, name, proto, illegal_constructor);
}
fn install_ro(vm: &mut Vm, host: Hooks<'_>, obj: ObjectId, name: &str, get: NativeFnPtr) {
    install_accessor(vm, host, obj, name, Some(get), None);
}
fn install_node_class(vm: &mut Vm, host: Hooks<'_>, name: &str, parent: ObjectId) -> ObjectId {
    let proto = make_proto(vm, Some(parent));
    install_ctor(vm, host, name, proto, illegal_constructor);
    proto
}
fn install_alias(vm: &mut Vm, host: Hooks<'_>, global: ObjectId, alias: &str, target: &str) {
    let ctor = global_value(vm, target);
    install_data(vm, host, global, alias, ctor, true, false, true);
}

pub(super) fn install_audio(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, global: Value) {
    let Some(global_id) = global.as_object().or(vm.global_object) else {
        return;
    };
    let event_target = with_state(|s| s.protos.event_target);

    let param_proto = make_proto(vm, None);
    install_illegal(vm, host, "AudioParam", param_proto);
    install_methods!(vm, host, param_proto;
        "setValueAtTime" => param_ramp, "linearRampToValueAtTime" => param_ramp,
        "exponentialRampToValueAtTime" => param_ramp, "setTargetAtTime" => param_ramp,
        "setValueCurveAtTime" => param_return_this, "cancelScheduledValues" => param_return_this,
        "cancelAndHoldAtTime" => param_return_this
    );

    let buffer_proto = make_proto(vm, None);
    install_ctor(vm, host, "AudioBuffer", buffer_proto, buffer_ctor);
    install_methods!(vm, host, buffer_proto;
        "getChannelData" => buffer_get_channel_data,
        "copyFromChannel" => audio_noop, "copyToChannel" => audio_noop
    );

    let base_proto = make_proto(vm, event_target);
    install_illegal(vm, host, "BaseAudioContext", base_proto);
    install_ro(vm, host, base_proto, "state", audio_ctx_state_getter);
    install_ro(vm, host, base_proto, "currentTime", audio_ctx_time_getter);
    install_methods!(vm, host, base_proto;
        "createGain" => create_gain, "createBufferSource" => create_buffer_source,
        "createOscillator" => create_oscillator, "createBiquadFilter" => create_biquad_filter,
        "createPanner" => create_panner, "createStereoPanner" => create_stereo_panner,
        "createAnalyser" => create_analyser, "createDelay" => create_delay,
        "createDynamicsCompressor" => create_dynamics_compressor,
        "createConvolver" => create_convolver, "createWaveShaper" => create_wave_shaper,
        "createChannelSplitter" => create_channel_splitter,
        "createChannelMerger" => create_channel_merger,
        "createMediaElementSource" => create_media_element_source,
        "createMediaStreamDestination" => create_stream_destination,
        "createScriptProcessor" => create_script_processor, "createBuffer" => ctx_create_buffer,
        "decodeAudioData" => ctx_decode_audio_data,
        "resume" => ctx_resume, "suspend" => ctx_suspend, "close" => ctx_close
    );

    let context_proto = make_proto(vm, Some(base_proto));
    install_ctor(vm, host, "AudioContext", context_proto, audio_context_ctor);
    let offline_proto = make_proto(vm, Some(base_proto));
    let name = "OfflineAudioContext";
    install_ctor(vm, host, name, offline_proto, offline_context_ctor);
    install_methods!(vm, host, offline_proto; "startRendering" => offline_start_rendering);
    install_alias(vm, host, global_id, "webkitAudioContext", "AudioContext");
    let alias = "webkitOfflineAudioContext";
    let target = "OfflineAudioContext";
    install_alias(vm, host, global_id, alias, target);

    let node_proto = make_proto(vm, event_target);
    install_illegal(vm, host, "AudioNode", node_proto);
    install_methods!(vm, host, node_proto; "connect" => node_connect, "disconnect" => audio_noop);
    let source = install_node_class(vm, host, "AudioBufferSourceNode", node_proto);
    install_methods!(vm, host, source; "start" => audio_noop, "stop" => audio_noop);
    let oscillator = install_node_class(vm, host, "OscillatorNode", node_proto);
    install_methods!(vm, host, oscillator;
        "start" => audio_noop, "stop" => audio_noop, "setPeriodicWave" => audio_noop
    );
    let biquad = install_node_class(vm, host, "BiquadFilterNode", node_proto);
    install_methods!(vm, host, biquad; "getFrequencyResponse" => audio_noop);
    let panner = install_node_class(vm, host, "PannerNode", node_proto);
    install_methods!(vm, host, panner; "setPosition" => audio_noop, "setOrientation" => audio_noop);
    let analyser = install_node_class(vm, host, "AnalyserNode", node_proto);
    install_methods!(vm, host, analyser;
        "getByteFrequencyData" => audio_noop, "getByteTimeDomainData" => audio_noop,
        "getFloatFrequencyData" => audio_noop, "getFloatTimeDomainData" => audio_noop
    );
    for name in [
        "GainNode",
        "StereoPannerNode",
        "DynamicsCompressorNode",
        "MediaElementAudioSourceNode",
        "AudioDestinationNode",
    ] {
        install_node_class(vm, host, name, node_proto);
    }
    let listener_proto = make_proto(vm, None);
    install_illegal(vm, host, "AudioListener", listener_proto);
    install_methods!(vm, host, listener_proto;
        "setPosition" => audio_noop, "setOrientation" => audio_noop
    );
}
