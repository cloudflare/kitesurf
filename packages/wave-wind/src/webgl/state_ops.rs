// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Fixed-function state, clear, query, extension, sync and transform feedback bindings.

use std::cell::Cell;

use kitesurf_webgl::gl::constants as c;
use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::{ObjectId, Value};
use wind::vm::{Vm, get_element, get_property, plain_array_items};

use crate::state::{install_data, make_js_array, make_proto};
use crate::strings::intern_js_str;

use super::{
    arg_bool, arg_f32, arg_i32, arg_str, arg_u32, ctx_node, install_fn, make_active_info,
    make_precision_format, param_to_js, read_f32_list, read_i32_list, read_u32_list, set_num_prop,
    unwrap_handle, with_gl, wrap_handle,
};

const QUERY_RESULT: u32 = 0x8866;
const QUERY_RESULT_AVAILABLE: u32 = 0x8867;
const OBJECT_TYPE: u32 = 0x9112;
const SYNC_CONDITION: u32 = 0x9113;
const SYNC_STATUS: u32 = 0x9114;
const SYNC_FLAGS: u32 = 0x9115;
const SYNC_FENCE: u32 = 0x9116;
const SIGNALED: u32 = 0x9119;
const ALREADY_SIGNALED: u32 = 0x911a;
const WAIT_FAILED: u32 = 0x911d;

const LIVE_KEY: &str = "__ks_gl_live";
const QUERY_TARGET_KEY: &str = "__ks_query_target";
const QUERY_ACTIVE_KEY: &str = "__ks_query_active";
const QUERY_RESULT_KEY: &str = "__ks_query_result";
const QUERY_AVAILABLE_KEY: &str = "__ks_query_available";
const SYNC_CONDITION_KEY: &str = "__ks_sync_condition";
const SYNC_FLAGS_KEY: &str = "__ks_sync_flags";

thread_local! {
    static NEXT_OBJECT_ID: Cell<u32> = const { Cell::new(1) };
}

fn alloc_object_id() -> u32 {
    NEXT_OBJECT_ID.with(|cell| {
        let id = cell.get();
        cell.set(id.wrapping_add(1).max(1));
        id
    })
}

fn arg(args: &[Value], index: usize) -> Value {
    args.get(index).copied().unwrap_or(Value::UNDEFINED)
}

fn bool_value(value: bool) -> Value {
    if value { Value::TRUE } else { Value::FALSE }
}

fn get_internal_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: Value,
    name: &str,
) -> Option<Value> {
    let atom = vm.intern(name);
    get_property(vm, host, obj, atom)
        .ok()
        .filter(|value| !value.is_undefined())
}

fn set_internal_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: Value,
    name: &str,
    value: Value,
) {
    if let Some(id) = obj.as_object() {
        install_data(vm, host, id, name, value, true, false, true);
    }
}

fn get_u32_prop(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, obj: Value, name: &str) -> Option<u32> {
    let value = get_internal_value(vm, host, obj, name)?;
    Some(arg_u32(vm, host, &[value], 0))
}

fn get_i32_prop(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, obj: Value, name: &str) -> i32 {
    let Some(value) = get_internal_value(vm, host, obj, name) else {
        return 0;
    };
    arg_i32(vm, host, &[value], 0)
}

fn get_bool_prop(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, obj: Value, name: &str) -> bool {
    let Some(value) = get_internal_value(vm, host, obj, name) else {
        return false;
    };
    arg_bool(vm, host, &[value], 0)
}

fn mark_live(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, obj: Value, live: bool) {
    set_internal_value(vm, host, obj, LIVE_KEY, bool_value(live));
}

fn is_live(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, obj: Value) -> bool {
    match get_internal_value(vm, host, obj, LIVE_KEY) {
        Some(value) => arg_bool(vm, host, &[value], 0),
        None => true,
    }
}

fn read_string_list(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> Vec<String> {
    if let Some(items) = plain_array_items(vm, value) {
        return items
            .iter()
            .map(|&item| arg_str(vm, host, &[item], 0))
            .collect();
    }
    let length_atom = vm.intern("length");
    let length_value = get_property(vm, host, value, length_atom).unwrap_or(Value::UNDEFINED);
    let length = arg_u32(vm, host, &[length_value], 0);
    let mut names = Vec::with_capacity(length as usize);
    for index in 0..length {
        let key = Value::from_i32(index as i32);
        let item = get_element(vm, host, value, key).unwrap_or(Value::UNDEFINED);
        names.push(arg_str(vm, host, &[item], 0));
    }
    names
}

// ---------------------------------------------------------------------------
// WebGL 1 fixed-function state and queries
// ---------------------------------------------------------------------------

fn enable(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let cap = arg_u32(vm, host, args, 0);
    let _ = with_gl(vm, host, this, true, |ctx, _| ctx.enable(cap));
    Ok(Value::UNDEFINED)
}

fn disable(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let cap = arg_u32(vm, host, args, 0);
    let _ = with_gl(vm, host, this, true, |ctx, _| ctx.disable(cap));
    Ok(Value::UNDEFINED)
}

fn is_enabled(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let cap = arg_u32(vm, host, args, 0);
    let enabled = with_gl(vm, host, this, false, |ctx, _| ctx.is_enabled(cap)).unwrap_or(false);
    Ok(bool_value(enabled))
}

fn viewport(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let x = arg_i32(vm, host, args, 0);
    let y = arg_i32(vm, host, args, 1);
    let width = arg_i32(vm, host, args, 2);
    let height = arg_i32(vm, host, args, 3);
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.viewport(x, y, width, height)
    });
    Ok(Value::UNDEFINED)
}

fn scissor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let x = arg_i32(vm, host, args, 0);
    let y = arg_i32(vm, host, args, 1);
    let width = arg_i32(vm, host, args, 2);
    let height = arg_i32(vm, host, args, 3);
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.scissor(x, y, width, height)
    });
    Ok(Value::UNDEFINED)
}

fn color_mask(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let r = arg_bool(vm, host, args, 0);
    let g = arg_bool(vm, host, args, 1);
    let b = arg_bool(vm, host, args, 2);
    let a = arg_bool(vm, host, args, 3);
    let _ = with_gl(vm, host, this, true, |ctx, _| ctx.color_mask(r, g, b, a));
    Ok(Value::UNDEFINED)
}

fn depth_mask(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let flag = arg_bool(vm, host, args, 0);
    let _ = with_gl(vm, host, this, true, |ctx, _| ctx.depth_mask(flag));
    Ok(Value::UNDEFINED)
}

fn depth_func(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let func = arg_u32(vm, host, args, 0);
    let _ = with_gl(vm, host, this, true, |ctx, _| ctx.depth_func(func));
    Ok(Value::UNDEFINED)
}

fn depth_range(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let near = arg_f32(vm, host, args, 0);
    let far = arg_f32(vm, host, args, 1);
    let _ = with_gl(vm, host, this, true, |ctx, _| ctx.depth_range(near, far));
    Ok(Value::UNDEFINED)
}

fn clear_color(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let r = arg_f32(vm, host, args, 0);
    let g = arg_f32(vm, host, args, 1);
    let b = arg_f32(vm, host, args, 2);
    let a = arg_f32(vm, host, args, 3);
    let _ = with_gl(vm, host, this, true, |ctx, _| ctx.clear_color(r, g, b, a));
    Ok(Value::UNDEFINED)
}

fn clear_depth(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let depth = arg_f32(vm, host, args, 0);
    let _ = with_gl(vm, host, this, true, |ctx, _| ctx.clear_depth(depth));
    Ok(Value::UNDEFINED)
}

fn clear_stencil(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let stencil = arg_i32(vm, host, args, 0);
    let _ = with_gl(vm, host, this, true, |ctx, _| ctx.clear_stencil(stencil));
    Ok(Value::UNDEFINED)
}

fn clear(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let mask = arg_u32(vm, host, args, 0);
    let _ = with_gl(vm, host, this, true, |ctx, _| ctx.clear(mask));
    Ok(Value::UNDEFINED)
}

fn blend_func(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let sfactor = arg_u32(vm, host, args, 0);
    let dfactor = arg_u32(vm, host, args, 1);
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.blend_func(sfactor, dfactor)
    });
    Ok(Value::UNDEFINED)
}

fn blend_func_separate(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let src_rgb = arg_u32(vm, host, args, 0);
    let dst_rgb = arg_u32(vm, host, args, 1);
    let src_alpha = arg_u32(vm, host, args, 2);
    let dst_alpha = arg_u32(vm, host, args, 3);
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.blend_func_separate(src_rgb, dst_rgb, src_alpha, dst_alpha)
    });
    Ok(Value::UNDEFINED)
}

fn blend_equation(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let mode = arg_u32(vm, host, args, 0);
    let _ = with_gl(vm, host, this, true, |ctx, _| ctx.blend_equation(mode));
    Ok(Value::UNDEFINED)
}

fn blend_equation_separate(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let mode_rgb = arg_u32(vm, host, args, 0);
    let mode_alpha = arg_u32(vm, host, args, 1);
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.blend_equation_separate(mode_rgb, mode_alpha)
    });
    Ok(Value::UNDEFINED)
}

fn blend_color(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let r = arg_f32(vm, host, args, 0);
    let g = arg_f32(vm, host, args, 1);
    let b = arg_f32(vm, host, args, 2);
    let a = arg_f32(vm, host, args, 3);
    let _ = with_gl(vm, host, this, true, |ctx, _| ctx.blend_color(r, g, b, a));
    Ok(Value::UNDEFINED)
}

fn stencil_func(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let func = arg_u32(vm, host, args, 0);
    let ref_val = arg_i32(vm, host, args, 1);
    let mask = arg_u32(vm, host, args, 2);
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.stencil_func(func, ref_val, mask)
    });
    Ok(Value::UNDEFINED)
}

fn stencil_func_separate(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let face = arg_u32(vm, host, args, 0);
    let func = arg_u32(vm, host, args, 1);
    let ref_val = arg_i32(vm, host, args, 2);
    let mask = arg_u32(vm, host, args, 3);
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.stencil_func_separate(face, func, ref_val, mask)
    });
    Ok(Value::UNDEFINED)
}

fn stencil_op(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let fail = arg_u32(vm, host, args, 0);
    let zfail = arg_u32(vm, host, args, 1);
    let zpass = arg_u32(vm, host, args, 2);
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.stencil_op(fail, zfail, zpass)
    });
    Ok(Value::UNDEFINED)
}

fn stencil_op_separate(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let face = arg_u32(vm, host, args, 0);
    let fail = arg_u32(vm, host, args, 1);
    let zfail = arg_u32(vm, host, args, 2);
    let zpass = arg_u32(vm, host, args, 3);
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.stencil_op_separate(face, fail, zfail, zpass)
    });
    Ok(Value::UNDEFINED)
}

fn stencil_mask(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let mask = arg_u32(vm, host, args, 0);
    let _ = with_gl(vm, host, this, true, |ctx, _| ctx.stencil_mask(mask));
    Ok(Value::UNDEFINED)
}

fn stencil_mask_separate(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let face = arg_u32(vm, host, args, 0);
    let mask = arg_u32(vm, host, args, 1);
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.stencil_mask_separate(face, mask)
    });
    Ok(Value::UNDEFINED)
}

fn cull_face(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let mode = arg_u32(vm, host, args, 0);
    let _ = with_gl(vm, host, this, true, |ctx, _| ctx.cull_face(mode));
    Ok(Value::UNDEFINED)
}

fn front_face(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let mode = arg_u32(vm, host, args, 0);
    let _ = with_gl(vm, host, this, true, |ctx, _| ctx.front_face(mode));
    Ok(Value::UNDEFINED)
}

fn polygon_offset(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let factor = arg_f32(vm, host, args, 0);
    let units = arg_f32(vm, host, args, 1);
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.polygon_offset(factor, units)
    });
    Ok(Value::UNDEFINED)
}

fn line_width(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let width = arg_f32(vm, host, args, 0);
    let _ = with_gl(vm, host, this, true, |ctx, _| ctx.line_width(width));
    Ok(Value::UNDEFINED)
}

fn sample_coverage(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let value = arg_f32(vm, host, args, 0);
    let invert = arg_bool(vm, host, args, 1);
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.sample_coverage(value, invert)
    });
    Ok(Value::UNDEFINED)
}

fn hint(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::UNDEFINED)
}

fn flush(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::UNDEFINED)
}

fn finish(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::UNDEFINED)
}

fn pixel_storei(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let pname = arg_u32(vm, host, args, 0);
    let param = arg_i32(vm, host, args, 1);
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.pixel_storei(pname, param)
    });
    Ok(Value::UNDEFINED)
}

fn get_error(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let code = with_gl(vm, host, this, false, |ctx, _| ctx.get_error()).unwrap_or(c::NO_ERROR);
    Ok(Value::from_u32(code))
}

fn get_parameter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, _)) = ctx_node(vm, host, this) else {
        return Ok(Value::NULL);
    };
    let pname = arg_u32(vm, host, args, 0);
    let Some(param) = with_gl(vm, host, this, false, |ctx, _| ctx.get_parameter(pname)) else {
        return Ok(Value::NULL);
    };
    Ok(param_to_js(vm, host, node, param))
}

fn is_context_lost(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let lost = with_gl(vm, host, this, false, |ctx, _| ctx.is_context_lost()).unwrap_or(false);
    Ok(bool_value(lost))
}

fn set_attr_field(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    name: &str,
    value: Value,
) {
    install_data(vm, host, obj, name, value, true, true, true);
}

fn get_context_attributes(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let attrs = with_gl(vm, host, this, false, |ctx, _| {
        if ctx.is_context_lost() {
            return None;
        }
        let config = ctx.get_context_attributes();
        Some((
            config.alpha,
            config.depth,
            config.stencil,
            config.premultiplied_alpha,
            config.preserve_drawing_buffer,
            ctx.antialias_active(),
        ))
    })
    .flatten();
    let Some((alpha, depth, stencil, premultiplied, preserve, antialias)) = attrs else {
        return Ok(Value::NULL);
    };
    let obj = make_proto(vm, None);
    set_attr_field(vm, host, obj, "alpha", bool_value(alpha));
    set_attr_field(vm, host, obj, "antialias", bool_value(antialias));
    set_attr_field(vm, host, obj, "depth", bool_value(depth));
    set_attr_field(vm, host, obj, "stencil", bool_value(stencil));
    set_attr_field(
        vm,
        host,
        obj,
        "premultipliedAlpha",
        bool_value(premultiplied),
    );
    set_attr_field(vm, host, obj, "preserveDrawingBuffer", bool_value(preserve));
    set_attr_field(vm, host, obj, "failIfMajorPerformanceCaveat", Value::FALSE);
    set_attr_field(vm, host, obj, "desynchronized", Value::FALSE);
    let power = intern_js_str(vm, "default");
    set_attr_field(vm, host, obj, "powerPreference", power);
    Ok(Value::from_object(obj))
}

fn get_shader_precision_format(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let shader_type = arg_u32(vm, host, args, 0);
    let precision_type = arg_u32(vm, host, args, 1);
    let format = with_gl(vm, host, this, false, |ctx, _| {
        if ctx.is_context_lost() {
            return None;
        }
        ctx.get_shader_precision_format(shader_type, precision_type)
    })
    .flatten();
    match format {
        Some((range_min, range_max, precision)) => Ok(make_precision_format(
            vm, host, range_min, range_max, precision,
        )),
        None => Ok(Value::NULL),
    }
}

fn get_supported_extensions(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let names = with_gl(vm, host, this, false, |ctx, _| {
        if ctx.is_context_lost() {
            return None;
        }
        Some(ctx.get_supported_extensions())
    })
    .flatten();
    let Some(names) = names else {
        return Ok(Value::NULL);
    };
    let items: Vec<Value> = names.iter().map(|&name| intern_js_str(vm, name)).collect();
    Ok(make_js_array(vm, host, &items, None))
}

fn find_supported_extension(
    supported: &'static [&'static str],
    requested: &str,
) -> Option<&'static str> {
    if let Some(name) = supported
        .iter()
        .copied()
        .find(|name| name.eq_ignore_ascii_case(requested))
    {
        return Some(name);
    }
    if requested.eq_ignore_ascii_case("EXT_texture_filter_anisotropic") {
        return Some("EXT_texture_filter_anisotropic");
    }
    None
}

fn matched_extension(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    requested: &str,
) -> Option<&'static str> {
    with_gl(vm, host, this, false, |ctx, _| {
        if ctx.is_context_lost() {
            return None;
        }
        let canonical = find_supported_extension(ctx.get_supported_extensions(), requested)?;
        ctx.enable_extension(canonical);
        Some(canonical)
    })
    .flatten()
}

fn new_extension_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: u32,
    is_webgl2: bool,
) -> ObjectId {
    let obj = make_proto(vm, None);
    install_data(
        vm,
        host,
        obj,
        "__ks_gl_node",
        Value::from_i32(node as i32),
        true,
        false,
        true,
    );
    install_data(
        vm,
        host,
        obj,
        "__ks_gl_is2",
        bool_value(is_webgl2),
        true,
        false,
        true,
    );
    obj
}

fn get_extension(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, is_webgl2)) = ctx_node(vm, host, this) else {
        return Ok(Value::NULL);
    };
    let requested = arg_str(vm, host, args, 0);
    let Some(canonical) = matched_extension(vm, host, this, &requested) else {
        return Ok(Value::NULL);
    };
    let cache_key = format!("__ks_gl_ext_{canonical}");
    if let Some(cached) = get_internal_value(vm, host, this, &cache_key)
        && cached.is_object()
    {
        return Ok(cached);
    }
    let extension = build_extension(vm, host, node, is_webgl2, canonical);
    if let Some(obj) = this.as_object() {
        install_data(vm, host, obj, &cache_key, extension, true, false, true);
    }
    Ok(extension)
}

// ---------------------------------------------------------------------------
// WebGL extension objects
// ---------------------------------------------------------------------------

fn build_extension(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: u32,
    is_webgl2: bool,
    name: &str,
) -> Value {
    let obj = new_extension_object(vm, host, node, is_webgl2);
    match name {
        "OES_vertex_array_object" => install_oes_vao(vm, host, obj),
        "ANGLE_instanced_arrays" => install_angle_instanced(vm, host, obj),
        "WEBGL_draw_buffers" => install_draw_buffers(vm, host, obj),
        "WEBGL_lose_context" => install_lose_context(vm, host, obj),
        "OES_texture_half_float" => install_half_float(vm, host, obj),
        "EXT_sRGB" => install_ext_srgb(vm, host, obj),
        "WEBGL_compressed_texture_s3tc" => install_s3tc(vm, host, obj),
        "WEBGL_compressed_texture_s3tc_srgb" => install_s3tc_srgb(vm, host, obj),
        "EXT_texture_compression_rgtc" => install_rgtc(vm, host, obj),
        "EXT_texture_filter_anisotropic" => install_anisotropic(vm, host, obj),
        _ => {}
    }
    Value::from_object(obj)
}

fn install_oes_vao(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, obj: ObjectId) {
    set_num_prop(
        vm,
        host,
        obj,
        "VERTEX_ARRAY_BINDING_OES",
        c::VERTEX_ARRAY_BINDING,
    );
    install_fn(
        vm,
        host,
        obj,
        "createVertexArrayOES",
        oes_create_vertex_array,
    );
    install_fn(
        vm,
        host,
        obj,
        "deleteVertexArrayOES",
        oes_delete_vertex_array,
    );
    install_fn(vm, host, obj, "isVertexArrayOES", oes_is_vertex_array);
    install_fn(vm, host, obj, "bindVertexArrayOES", oes_bind_vertex_array);
}

fn install_angle_instanced(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, obj: ObjectId) {
    set_num_prop(
        vm,
        host,
        obj,
        "VERTEX_ATTRIB_ARRAY_DIVISOR_ANGLE",
        c::VERTEX_ATTRIB_ARRAY_DIVISOR,
    );
    install_fn(
        vm,
        host,
        obj,
        "drawArraysInstancedANGLE",
        angle_draw_arrays_instanced,
    );
    install_fn(
        vm,
        host,
        obj,
        "drawElementsInstancedANGLE",
        angle_draw_elements_instanced,
    );
    install_fn(
        vm,
        host,
        obj,
        "vertexAttribDivisorANGLE",
        angle_vertex_attrib_divisor,
    );
}

fn install_draw_buffers(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, obj: ObjectId) {
    for index in 0..16u32 {
        let color_name = format!("COLOR_ATTACHMENT{index}_WEBGL");
        let draw_name = format!("DRAW_BUFFER{index}_WEBGL");
        set_num_prop(vm, host, obj, &color_name, c::COLOR_ATTACHMENT0 + index);
        set_num_prop(vm, host, obj, &draw_name, c::DRAW_BUFFER0 + index);
    }
    set_num_prop(
        vm,
        host,
        obj,
        "MAX_COLOR_ATTACHMENTS_WEBGL",
        c::MAX_COLOR_ATTACHMENTS,
    );
    set_num_prop(vm, host, obj, "MAX_DRAW_BUFFERS_WEBGL", c::MAX_DRAW_BUFFERS);
    install_fn(vm, host, obj, "drawBuffersWEBGL", draw_buffers_webgl);
}

fn install_lose_context(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, obj: ObjectId) {
    install_fn(vm, host, obj, "loseContext", lose_context);
    install_fn(vm, host, obj, "restoreContext", restore_context);
}

fn install_half_float(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, obj: ObjectId) {
    set_num_prop(vm, host, obj, "HALF_FLOAT_OES", c::HALF_FLOAT_OES);
}

fn install_ext_srgb(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, obj: ObjectId) {
    set_num_prop(vm, host, obj, "SRGB_EXT", c::SRGB_EXT);
    set_num_prop(vm, host, obj, "SRGB_ALPHA_EXT", c::SRGB_ALPHA_EXT);
    set_num_prop(vm, host, obj, "SRGB8_ALPHA8_EXT", c::SRGB8_ALPHA8);
    set_num_prop(
        vm,
        host,
        obj,
        "FRAMEBUFFER_ATTACHMENT_COLOR_ENCODING_EXT",
        c::FRAMEBUFFER_ATTACHMENT_COLOR_ENCODING,
    );
}

fn install_s3tc(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, obj: ObjectId) {
    set_num_prop(
        vm,
        host,
        obj,
        "COMPRESSED_RGB_S3TC_DXT1_EXT",
        c::COMPRESSED_RGB_S3TC_DXT1_EXT,
    );
    set_num_prop(
        vm,
        host,
        obj,
        "COMPRESSED_RGBA_S3TC_DXT1_EXT",
        c::COMPRESSED_RGBA_S3TC_DXT1_EXT,
    );
    set_num_prop(
        vm,
        host,
        obj,
        "COMPRESSED_RGBA_S3TC_DXT3_EXT",
        c::COMPRESSED_RGBA_S3TC_DXT3_EXT,
    );
    set_num_prop(
        vm,
        host,
        obj,
        "COMPRESSED_RGBA_S3TC_DXT5_EXT",
        c::COMPRESSED_RGBA_S3TC_DXT5_EXT,
    );
}

fn install_s3tc_srgb(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, obj: ObjectId) {
    set_num_prop(
        vm,
        host,
        obj,
        "COMPRESSED_SRGB_S3TC_DXT1_EXT",
        c::COMPRESSED_SRGB_S3TC_DXT1_EXT,
    );
    set_num_prop(
        vm,
        host,
        obj,
        "COMPRESSED_SRGB_ALPHA_S3TC_DXT1_EXT",
        c::COMPRESSED_SRGB_ALPHA_S3TC_DXT1_EXT,
    );
    set_num_prop(
        vm,
        host,
        obj,
        "COMPRESSED_SRGB_ALPHA_S3TC_DXT3_EXT",
        c::COMPRESSED_SRGB_ALPHA_S3TC_DXT3_EXT,
    );
    set_num_prop(
        vm,
        host,
        obj,
        "COMPRESSED_SRGB_ALPHA_S3TC_DXT5_EXT",
        c::COMPRESSED_SRGB_ALPHA_S3TC_DXT5_EXT,
    );
}

fn install_rgtc(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, obj: ObjectId) {
    set_num_prop(
        vm,
        host,
        obj,
        "COMPRESSED_RED_RGTC1_EXT",
        c::COMPRESSED_RED_RGTC1_EXT,
    );
    set_num_prop(
        vm,
        host,
        obj,
        "COMPRESSED_SIGNED_RED_RGTC1_EXT",
        c::COMPRESSED_SIGNED_RED_RGTC1_EXT,
    );
    set_num_prop(
        vm,
        host,
        obj,
        "COMPRESSED_RED_GREEN_RGTC2_EXT",
        c::COMPRESSED_RED_GREEN_RGTC2_EXT,
    );
    set_num_prop(
        vm,
        host,
        obj,
        "COMPRESSED_SIGNED_RED_GREEN_RGTC2_EXT",
        c::COMPRESSED_SIGNED_RED_GREEN_RGTC2_EXT,
    );
}

fn install_anisotropic(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, obj: ObjectId) {
    set_num_prop(
        vm,
        host,
        obj,
        "TEXTURE_MAX_ANISOTROPY_EXT",
        c::TEXTURE_MAX_ANISOTROPY_EXT,
    );
    set_num_prop(
        vm,
        host,
        obj,
        "MAX_TEXTURE_MAX_ANISOTROPY_EXT",
        c::MAX_TEXTURE_MAX_ANISOTROPY_EXT,
    );
}

// ---------------------------------------------------------------------------
// WebGL extension methods
// ---------------------------------------------------------------------------

fn oes_create_vertex_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, _)) = ctx_node(vm, host, this) else {
        return Ok(Value::NULL);
    };
    let id = with_gl(vm, host, this, true, |ctx, _| ctx.create_vertex_array()).unwrap_or(0);
    let handle = wrap_handle(vm, host, "WebGLVertexArrayObject", node, id);
    mark_live(vm, host, handle, true);
    Ok(handle)
}

fn oes_delete_vertex_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, _)) = ctx_node(vm, host, this) else {
        return Ok(Value::UNDEFINED);
    };
    let target = arg(args, 0);
    let Some(id) = unwrap_handle(vm, host, target, "WebGLVertexArrayObject", node) else {
        return Ok(Value::UNDEFINED);
    };
    if id != 0 {
        let _ = with_gl(vm, host, this, true, |ctx, _| ctx.delete_vertex_array(id));
        mark_live(vm, host, target, false);
    }
    Ok(Value::UNDEFINED)
}

fn oes_is_vertex_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, _)) = ctx_node(vm, host, this) else {
        return Ok(Value::FALSE);
    };
    let target = arg(args, 0);
    let valid = matches!(
        unwrap_handle(vm, host, target, "WebGLVertexArrayObject", node),
        Some(id) if id != 0
    ) && is_live(vm, host, target);
    Ok(bool_value(valid))
}

fn oes_bind_vertex_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, _)) = ctx_node(vm, host, this) else {
        return Ok(Value::UNDEFINED);
    };
    let Some(id) = unwrap_handle(vm, host, arg(args, 0), "WebGLVertexArrayObject", node) else {
        return Ok(Value::UNDEFINED);
    };
    let _ = with_gl(vm, host, this, true, |ctx, _| ctx.bind_vertex_array(id));
    Ok(Value::UNDEFINED)
}

fn angle_draw_arrays_instanced(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let mode = arg_u32(vm, host, args, 0);
    let first = arg_i32(vm, host, args, 1);
    let count = arg_i32(vm, host, args, 2);
    let instance_count = arg_i32(vm, host, args, 3);
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.draw_arrays_instanced(mode, first, count, instance_count)
    });
    Ok(Value::UNDEFINED)
}

fn angle_draw_elements_instanced(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let mode = arg_u32(vm, host, args, 0);
    let count = arg_i32(vm, host, args, 1);
    let ty = arg_u32(vm, host, args, 2);
    let offset = arg_u32(vm, host, args, 3) as usize;
    let instance_count = arg_i32(vm, host, args, 4);
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.draw_elements_instanced(mode, count, ty, offset, instance_count)
    });
    Ok(Value::UNDEFINED)
}

fn angle_vertex_attrib_divisor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let index = arg_u32(vm, host, args, 0);
    let divisor = arg_u32(vm, host, args, 1);
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.vertex_attrib_divisor(index, divisor)
    });
    Ok(Value::UNDEFINED)
}

fn draw_buffers_webgl(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let buffers = read_u32_list(vm, host, arg(args, 0), 0, 0);
    let _ = with_gl(vm, host, this, true, |ctx, _| ctx.draw_buffers(&buffers));
    Ok(Value::UNDEFINED)
}

fn lose_context(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let _ = with_gl(vm, host, this, true, |ctx, _| ctx.force_context_loss());
    Ok(Value::UNDEFINED)
}

fn restore_context(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let _ = with_gl(vm, host, this, true, |ctx, _| ctx.restore_context());
    Ok(Value::UNDEFINED)
}

// ---------------------------------------------------------------------------
// WebGL 2 clear-buffer, indexed queries, query objects, sync, transform feedback
// ---------------------------------------------------------------------------

fn clear_buffer_fv(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let buffer = arg_u32(vm, host, args, 0);
    let drawbuffer = arg_i32(vm, host, args, 1) as u32;
    let values = read_f32_list(vm, host, arg(args, 2), 0, 0);
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.clear_bufferfv(buffer, drawbuffer, &values)
    });
    Ok(Value::UNDEFINED)
}

fn clear_buffer_iv(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let buffer = arg_u32(vm, host, args, 0);
    let drawbuffer = arg_i32(vm, host, args, 1) as u32;
    let values = read_i32_list(vm, host, arg(args, 2), 0, 0);
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.clear_buffer_iv(buffer, drawbuffer, &values)
    });
    Ok(Value::UNDEFINED)
}

fn clear_buffer_uiv(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let buffer = arg_u32(vm, host, args, 0);
    let drawbuffer = arg_i32(vm, host, args, 1) as u32;
    let values = read_u32_list(vm, host, arg(args, 2), 0, 0);
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.clear_buffer_uiv(buffer, drawbuffer, &values)
    });
    Ok(Value::UNDEFINED)
}

fn clear_buffer_fi(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let buffer = arg_u32(vm, host, args, 0);
    let drawbuffer = arg_i32(vm, host, args, 1) as u32;
    let depth = arg_f32(vm, host, args, 2);
    let stencil = arg_i32(vm, host, args, 3);
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.clear_bufferfi(buffer, drawbuffer, depth, stencil)
    });
    Ok(Value::UNDEFINED)
}

fn get_indexed_parameter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, _)) = ctx_node(vm, host, this) else {
        return Ok(Value::NULL);
    };
    let target = arg_u32(vm, host, args, 0);
    let index = arg_u32(vm, host, args, 1);
    let Some(param) = with_gl(vm, host, this, false, |ctx, _| {
        ctx.get_indexed_parameter(target, index)
    }) else {
        return Ok(Value::NULL);
    };
    Ok(param_to_js(vm, host, node, param))
}

fn is_query_target(target: u32) -> bool {
    matches!(
        target,
        c::TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN
            | c::ANY_SAMPLES_PASSED
            | c::ANY_SAMPLES_PASSED_CONSERVATIVE
    )
}

fn active_query_key(target: u32) -> String {
    format!("__ks_active_query_{target}")
}

fn query_slot_busy(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, target: u32) -> bool {
    let is_tf = target == c::TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN;
    let first = if is_tf { target } else { c::ANY_SAMPLES_PASSED };
    let count = if is_tf { 1 } else { 2 };
    let targets = [first, c::ANY_SAMPLES_PASSED_CONSERVATIVE];
    for &slot_target in &targets[..count] {
        let key = active_query_key(slot_target);
        let active = get_internal_value(vm, host, this, &key);
        if active.is_some_and(|value| value.is_object()) {
            return true;
        }
    }
    false
}

fn create_query(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, _)) = ctx_node(vm, host, this) else {
        return Ok(Value::NULL);
    };
    let id = alloc_object_id();
    let query = wrap_handle(vm, host, "WebGLQuery", node, id);
    set_internal_value(vm, host, query, LIVE_KEY, Value::TRUE);
    set_internal_value(vm, host, query, QUERY_ACTIVE_KEY, Value::FALSE);
    set_internal_value(vm, host, query, QUERY_AVAILABLE_KEY, Value::FALSE);
    set_internal_value(vm, host, query, QUERY_RESULT_KEY, Value::from_i32(0));
    Ok(query)
}

fn delete_query(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, _)) = ctx_node(vm, host, this) else {
        return Ok(Value::UNDEFINED);
    };
    let query = arg(args, 0);
    let Some(id) = unwrap_handle(vm, host, query, "WebGLQuery", node) else {
        return Ok(Value::UNDEFINED);
    };
    if id == 0 || !is_live(vm, host, query) {
        return Ok(Value::UNDEFINED);
    }
    if get_bool_prop(vm, host, query, QUERY_ACTIVE_KEY)
        && let Some(target) = get_u32_prop(vm, host, query, QUERY_TARGET_KEY)
    {
        let _ = with_gl(vm, host, this, true, |ctx, _| ctx.end_query(target));
        set_internal_value(vm, host, this, &active_query_key(target), Value::NULL);
    }
    mark_live(vm, host, query, false);
    Ok(Value::UNDEFINED)
}

fn is_query(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, _)) = ctx_node(vm, host, this) else {
        return Ok(Value::FALSE);
    };
    let query = arg(args, 0);
    let valid = matches!(
        unwrap_handle(vm, host, query, "WebGLQuery", node),
        Some(id) if id != 0
    ) && is_live(vm, host, query);
    Ok(bool_value(valid))
}

fn begin_query(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, _)) = ctx_node(vm, host, this) else {
        return Ok(Value::UNDEFINED);
    };
    let target = arg_u32(vm, host, args, 0);
    let query = arg(args, 1);
    if !is_query_target(target) {
        let _ = with_gl(vm, host, this, true, |ctx, _| ctx.begin_query(target));
        return Ok(Value::UNDEFINED);
    }
    if query_slot_busy(vm, host, this, target) {
        let _ = with_gl(vm, host, this, true, |ctx, _| ctx.begin_query(target));
        return Ok(Value::UNDEFINED);
    }
    let id = unwrap_handle(vm, host, query, "WebGLQuery", node);
    let valid = matches!(id, Some(id) if id != 0)
        && is_live(vm, host, query)
        && !get_bool_prop(vm, host, query, QUERY_ACTIVE_KEY);
    if !valid {
        return Ok(Value::UNDEFINED);
    }
    let _ = with_gl(vm, host, this, true, |ctx, _| ctx.begin_query(target));
    let key = active_query_key(target);
    set_internal_value(vm, host, this, &key, query);
    set_internal_value(vm, host, query, QUERY_TARGET_KEY, Value::from_u32(target));
    set_internal_value(vm, host, query, QUERY_ACTIVE_KEY, Value::TRUE);
    set_internal_value(vm, host, query, QUERY_AVAILABLE_KEY, Value::FALSE);
    set_internal_value(vm, host, query, QUERY_RESULT_KEY, Value::from_i32(0));
    Ok(Value::UNDEFINED)
}

fn end_query(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if ctx_node(vm, host, this).is_none() {
        return Ok(Value::UNDEFINED);
    }
    let target = arg_u32(vm, host, args, 0);
    let key = active_query_key(target);
    let active = get_internal_value(vm, host, this, &key).filter(|value| value.is_object());
    let result = with_gl(vm, host, this, true, |ctx, _| {
        ctx.end_query(target);
        ctx.query_result(target)
    })
    .unwrap_or(0);
    if let Some(query) = active {
        set_internal_value(vm, host, this, &key, Value::NULL);
        set_internal_value(vm, host, query, QUERY_ACTIVE_KEY, Value::FALSE);
        set_internal_value(vm, host, query, QUERY_AVAILABLE_KEY, Value::TRUE);
        set_internal_value(vm, host, query, QUERY_RESULT_KEY, Value::from_i32(result));
    }
    Ok(Value::UNDEFINED)
}

fn get_query(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if ctx_node(vm, host, this).is_none() {
        return Ok(Value::NULL);
    }
    let target = arg_u32(vm, host, args, 0);
    let pname = arg_u32(vm, host, args, 1);
    if pname != c::CURRENT_QUERY || !is_query_target(target) {
        return Ok(Value::NULL);
    }
    let active = get_internal_value(vm, host, this, &active_query_key(target));
    Ok(match active {
        Some(query) if query.is_object() => query,
        _ => Value::NULL,
    })
}

fn get_query_parameter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, _)) = ctx_node(vm, host, this) else {
        return Ok(Value::NULL);
    };
    let query = arg(args, 0);
    let pname = arg_u32(vm, host, args, 1);
    let Some(id) = unwrap_handle(vm, host, query, "WebGLQuery", node) else {
        return Ok(Value::NULL);
    };
    if id == 0 || !is_live(vm, host, query) {
        return Ok(Value::NULL);
    }
    if pname == QUERY_RESULT {
        let result = get_i32_prop(vm, host, query, QUERY_RESULT_KEY);
        let target = get_u32_prop(vm, host, query, QUERY_TARGET_KEY).unwrap_or(0);
        if target == c::ANY_SAMPLES_PASSED || target == c::ANY_SAMPLES_PASSED_CONSERVATIVE {
            return Ok(bool_value(result != 0));
        }
        return Ok(Value::from_i32(result));
    }
    if pname == QUERY_RESULT_AVAILABLE {
        let available = get_bool_prop(vm, host, query, QUERY_AVAILABLE_KEY);
        return Ok(bool_value(available));
    }
    Ok(Value::NULL)
}

fn fence_sync(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, _)) = ctx_node(vm, host, this) else {
        return Ok(Value::NULL);
    };
    let condition = arg_u32(vm, host, args, 0);
    let flags = arg_u32(vm, host, args, 1);
    let id = alloc_object_id();
    let sync = wrap_handle(vm, host, "WebGLSync", node, id);
    set_internal_value(vm, host, sync, LIVE_KEY, Value::TRUE);
    set_internal_value(
        vm,
        host,
        sync,
        SYNC_CONDITION_KEY,
        Value::from_u32(condition),
    );
    set_internal_value(vm, host, sync, SYNC_FLAGS_KEY, Value::from_u32(flags));
    Ok(sync)
}

fn is_sync(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, _)) = ctx_node(vm, host, this) else {
        return Ok(Value::FALSE);
    };
    let sync = arg(args, 0);
    let valid = matches!(
        unwrap_handle(vm, host, sync, "WebGLSync", node),
        Some(id) if id != 0
    ) && is_live(vm, host, sync);
    Ok(bool_value(valid))
}

fn delete_sync(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, _)) = ctx_node(vm, host, this) else {
        return Ok(Value::UNDEFINED);
    };
    let sync = arg(args, 0);
    let Some(id) = unwrap_handle(vm, host, sync, "WebGLSync", node) else {
        return Ok(Value::UNDEFINED);
    };
    if id != 0 {
        mark_live(vm, host, sync, false);
    }
    Ok(Value::UNDEFINED)
}

fn client_wait_sync(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, _)) = ctx_node(vm, host, this) else {
        return Ok(Value::from_u32(WAIT_FAILED));
    };
    let sync = arg(args, 0);
    let valid = matches!(
        unwrap_handle(vm, host, sync, "WebGLSync", node),
        Some(id) if id != 0
    ) && is_live(vm, host, sync);
    if !valid {
        return Ok(Value::from_u32(WAIT_FAILED));
    }
    Ok(Value::from_u32(ALREADY_SIGNALED))
}

fn wait_sync(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::UNDEFINED)
}

fn get_sync_parameter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, _)) = ctx_node(vm, host, this) else {
        return Ok(Value::NULL);
    };
    let sync = arg(args, 0);
    let pname = arg_u32(vm, host, args, 1);
    let Some(id) = unwrap_handle(vm, host, sync, "WebGLSync", node) else {
        return Ok(Value::NULL);
    };
    if id == 0 || !is_live(vm, host, sync) {
        return Ok(Value::NULL);
    }
    let value = match pname {
        OBJECT_TYPE => Some(SYNC_FENCE),
        SYNC_STATUS => Some(SIGNALED),
        SYNC_CONDITION => get_u32_prop(vm, host, sync, SYNC_CONDITION_KEY),
        SYNC_FLAGS => get_u32_prop(vm, host, sync, SYNC_FLAGS_KEY),
        _ => None,
    };
    Ok(value.map_or(Value::NULL, Value::from_u32))
}

fn create_transform_feedback(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, _)) = ctx_node(vm, host, this) else {
        return Ok(Value::NULL);
    };
    let id = with_gl(vm, host, this, true, |ctx, _| {
        ctx.create_transform_feedback()
    })
    .unwrap_or(0);
    let tf = wrap_handle(vm, host, "WebGLTransformFeedback", node, id);
    mark_live(vm, host, tf, true);
    Ok(tf)
}

fn delete_transform_feedback(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, _)) = ctx_node(vm, host, this) else {
        return Ok(Value::UNDEFINED);
    };
    let tf = arg(args, 0);
    let Some(id) = unwrap_handle(vm, host, tf, "WebGLTransformFeedback", node) else {
        return Ok(Value::UNDEFINED);
    };
    if id == 0 {
        return Ok(Value::UNDEFINED);
    }
    let deleted = with_gl(vm, host, this, true, |ctx, _| {
        ctx.delete_transform_feedback(id)
    })
    .unwrap_or(false);
    if deleted {
        mark_live(vm, host, tf, false);
    }
    Ok(Value::UNDEFINED)
}

fn is_transform_feedback(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, _)) = ctx_node(vm, host, this) else {
        return Ok(Value::FALSE);
    };
    let tf = arg(args, 0);
    let valid = matches!(
        unwrap_handle(vm, host, tf, "WebGLTransformFeedback", node),
        Some(id) if id != 0
    ) && is_live(vm, host, tf);
    Ok(bool_value(valid))
}

fn bind_transform_feedback(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, _)) = ctx_node(vm, host, this) else {
        return Ok(Value::UNDEFINED);
    };
    let target = arg_u32(vm, host, args, 0);
    let Some(id) = unwrap_handle(vm, host, arg(args, 1), "WebGLTransformFeedback", node) else {
        return Ok(Value::UNDEFINED);
    };
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.bind_transform_feedback(target, id)
    });
    Ok(Value::UNDEFINED)
}

fn begin_transform_feedback(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let mode = arg_u32(vm, host, args, 0);
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.begin_transform_feedback(mode)
    });
    Ok(Value::UNDEFINED)
}

fn end_transform_feedback(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let _ = with_gl(vm, host, this, true, |ctx, _| ctx.end_transform_feedback());
    Ok(Value::UNDEFINED)
}

fn pause_transform_feedback(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.pause_transform_feedback()
    });
    Ok(Value::UNDEFINED)
}

fn resume_transform_feedback(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.resume_transform_feedback()
    });
    Ok(Value::UNDEFINED)
}

fn transform_feedback_varyings(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, _)) = ctx_node(vm, host, this) else {
        return Ok(Value::UNDEFINED);
    };
    let Some(program) = unwrap_handle(vm, host, arg(args, 0), "WebGLProgram", node) else {
        return Ok(Value::UNDEFINED);
    };
    let varyings = read_string_list(vm, host, arg(args, 1));
    let buffer_mode = arg_u32(vm, host, args, 2);
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.transform_feedback_varyings(program, varyings, buffer_mode)
    });
    Ok(Value::UNDEFINED)
}

fn get_transform_feedback_varying(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, _)) = ctx_node(vm, host, this) else {
        return Ok(Value::NULL);
    };
    let Some(program) = unwrap_handle(vm, host, arg(args, 0), "WebGLProgram", node) else {
        return Ok(Value::NULL);
    };
    let index = arg_u32(vm, host, args, 1);
    let varying = with_gl(vm, host, this, false, |ctx, _| {
        ctx.get_transform_feedback_varying(program, index)
    })
    .flatten();
    match varying {
        Some((name, ty, size)) => Ok(make_active_info(vm, host, &name, size, ty)),
        None => Ok(Value::NULL),
    }
}

// ---------------------------------------------------------------------------
// Installers
// ---------------------------------------------------------------------------

/// Installs WebGL 1 state, clear, query and extension methods on the WebGL 1 prototype.
pub(super) fn install_state_ops(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    gl1_proto: ObjectId,
    gl2_proto: ObjectId,
) {
    install_webgl1_state(vm, host, gl1_proto);
    install_webgl2_state(vm, host, gl2_proto);
}

fn install_webgl1_state(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, proto: ObjectId) {
    install_fn(vm, host, proto, "enable", enable);
    install_fn(vm, host, proto, "disable", disable);
    install_fn(vm, host, proto, "isEnabled", is_enabled);
    install_fn(vm, host, proto, "viewport", viewport);
    install_fn(vm, host, proto, "scissor", scissor);
    install_fn(vm, host, proto, "colorMask", color_mask);
    install_fn(vm, host, proto, "depthMask", depth_mask);
    install_fn(vm, host, proto, "depthFunc", depth_func);
    install_fn(vm, host, proto, "depthRange", depth_range);
    install_fn(vm, host, proto, "clearColor", clear_color);
    install_fn(vm, host, proto, "clearDepth", clear_depth);
    install_fn(vm, host, proto, "clearStencil", clear_stencil);
    install_fn(vm, host, proto, "clear", clear);
    install_fn(vm, host, proto, "blendFunc", blend_func);
    install_fn(vm, host, proto, "blendFuncSeparate", blend_func_separate);
    install_fn(vm, host, proto, "blendEquation", blend_equation);
    install_fn(
        vm,
        host,
        proto,
        "blendEquationSeparate",
        blend_equation_separate,
    );
    install_fn(vm, host, proto, "blendColor", blend_color);
    install_fn(vm, host, proto, "stencilFunc", stencil_func);
    install_fn(
        vm,
        host,
        proto,
        "stencilFuncSeparate",
        stencil_func_separate,
    );
    install_fn(vm, host, proto, "stencilOp", stencil_op);
    install_fn(vm, host, proto, "stencilOpSeparate", stencil_op_separate);
    install_fn(vm, host, proto, "stencilMask", stencil_mask);
    install_fn(
        vm,
        host,
        proto,
        "stencilMaskSeparate",
        stencil_mask_separate,
    );
    install_fn(vm, host, proto, "cullFace", cull_face);
    install_fn(vm, host, proto, "frontFace", front_face);
    install_fn(vm, host, proto, "polygonOffset", polygon_offset);
    install_fn(vm, host, proto, "lineWidth", line_width);
    install_fn(vm, host, proto, "sampleCoverage", sample_coverage);
    install_fn(vm, host, proto, "hint", hint);
    install_fn(vm, host, proto, "flush", flush);
    install_fn(vm, host, proto, "finish", finish);
    install_fn(vm, host, proto, "pixelStorei", pixel_storei);
    install_fn(vm, host, proto, "getError", get_error);
    install_fn(vm, host, proto, "getParameter", get_parameter);
    install_fn(vm, host, proto, "isContextLost", is_context_lost);
    install_fn(
        vm,
        host,
        proto,
        "getContextAttributes",
        get_context_attributes,
    );
    install_fn(
        vm,
        host,
        proto,
        "getShaderPrecisionFormat",
        get_shader_precision_format,
    );
    install_fn(
        vm,
        host,
        proto,
        "getSupportedExtensions",
        get_supported_extensions,
    );
    install_fn(vm, host, proto, "getExtension", get_extension);
}

fn install_webgl2_state(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, proto: ObjectId) {
    install_fn(vm, host, proto, "clearBufferfv", clear_buffer_fv);
    install_fn(vm, host, proto, "clearBufferiv", clear_buffer_iv);
    install_fn(vm, host, proto, "clearBufferuiv", clear_buffer_uiv);
    install_fn(vm, host, proto, "clearBufferfi", clear_buffer_fi);
    install_fn(
        vm,
        host,
        proto,
        "getIndexedParameter",
        get_indexed_parameter,
    );
    install_fn(vm, host, proto, "createQuery", create_query);
    install_fn(vm, host, proto, "deleteQuery", delete_query);
    install_fn(vm, host, proto, "isQuery", is_query);
    install_fn(vm, host, proto, "beginQuery", begin_query);
    install_fn(vm, host, proto, "endQuery", end_query);
    install_fn(vm, host, proto, "getQuery", get_query);
    install_fn(vm, host, proto, "getQueryParameter", get_query_parameter);
    install_fn(vm, host, proto, "fenceSync", fence_sync);
    install_fn(vm, host, proto, "isSync", is_sync);
    install_fn(vm, host, proto, "deleteSync", delete_sync);
    install_fn(vm, host, proto, "clientWaitSync", client_wait_sync);
    install_fn(vm, host, proto, "waitSync", wait_sync);
    install_fn(vm, host, proto, "getSyncParameter", get_sync_parameter);
    install_fn(
        vm,
        host,
        proto,
        "createTransformFeedback",
        create_transform_feedback,
    );
    install_fn(
        vm,
        host,
        proto,
        "deleteTransformFeedback",
        delete_transform_feedback,
    );
    install_fn(
        vm,
        host,
        proto,
        "isTransformFeedback",
        is_transform_feedback,
    );
    install_fn(
        vm,
        host,
        proto,
        "bindTransformFeedback",
        bind_transform_feedback,
    );
    install_fn(
        vm,
        host,
        proto,
        "beginTransformFeedback",
        begin_transform_feedback,
    );
    install_fn(
        vm,
        host,
        proto,
        "endTransformFeedback",
        end_transform_feedback,
    );
    install_fn(
        vm,
        host,
        proto,
        "transformFeedbackVaryings",
        transform_feedback_varyings,
    );
    install_fn(
        vm,
        host,
        proto,
        "getTransformFeedbackVarying",
        get_transform_feedback_varying,
    );
    install_fn(
        vm,
        host,
        proto,
        "pauseTransformFeedback",
        pause_transform_feedback,
    );
    install_fn(
        vm,
        host,
        proto,
        "resumeTransformFeedback",
        resume_transform_feedback,
    );
}
