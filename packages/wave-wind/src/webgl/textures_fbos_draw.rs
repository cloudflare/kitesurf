// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! WebGL 1 & 2 texture, sampler, framebuffer, renderbuffer, draw and readback bindings.

use kitesurf_webgl::gl::ParameterValue;
use kitesurf_webgl::gl::constants;
use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::{ObjectId, Value};
use wind::vm::{Vm, get_property};

use crate::state::install_data;

use super::{
    arg_f32, arg_i32, arg_u32, ctx_node, install_fn, param_to_js, read_buffer_bytes, read_u32_list,
    unwrap_handle, with_gl, wrap_handle, write_buffer_bytes,
};

const NUM_SAMPLE_COUNTS: u32 = 0x9380;
const MAX_ZERO_IMAGE_BYTES: usize = 64 * 1024 * 1024;
const LIVE_KEY: &str = "__ks_gl_live";

fn arg(args: &[Value], index: usize) -> Value {
    args.get(index).copied().unwrap_or(Value::UNDEFINED)
}

fn bool_value(value: bool) -> Value {
    if value { Value::TRUE } else { Value::FALSE }
}

fn mark_live(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value, live: bool) {
    if let Some(id) = value.as_object() {
        install_data(vm, host, id, LIVE_KEY, bool_value(live), true, false, true);
    }
}

fn is_live(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> bool {
    if !value.is_object() {
        return true;
    }
    let key = vm.intern(LIVE_KEY);
    match get_property(vm, host, value, key) {
        Ok(found) if !found.is_undefined() => found.as_bool().unwrap_or(false),
        _ => true,
    }
}

fn context_lost(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value) -> bool {
    with_gl(vm, host, this, false, |ctx, _| ctx.is_context_lost()).unwrap_or(false)
}

fn element_offset_arg(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
    index: usize,
) -> usize {
    arg_u32(vm, host, args, index) as usize
}

fn byte_offset_arg(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
    index: usize,
) -> usize {
    let value = arg_i32(vm, host, args, index);
    if value < 0 {
        usize::MAX
    } else {
        value as usize
    }
}

fn signed_offset_arg(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
    index: usize,
) -> i64 {
    i64::from(arg_i32(vm, host, args, index))
}

fn prop(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value, name: &str) -> Option<Value> {
    if !value.is_object() {
        return None;
    }
    let atom = vm.intern(name);
    get_property(vm, host, value, atom)
        .ok()
        .filter(|found| !found.is_undefined() && !found.is_null())
}

fn prop_f64(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value, name: &str) -> Option<f64> {
    prop(vm, host, value, name)?.as_f64()
}

fn dim_i32(value: f64) -> i32 {
    if !value.is_finite() {
        return 0;
    }
    value.trunc().clamp(0.0, f64::from(i32::MAX)) as i32
}

fn source_dim_i32(dim: u32) -> i32 {
    i32::try_from(dim).unwrap_or(i32::MAX)
}

fn image_data_parts(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Option<(i32, i32, Value)> {
    let width = prop_f64(vm, host, value, "width")?;
    let height = prop_f64(vm, host, value, "height")?;
    let data = prop(vm, host, value, "data")?;
    data.is_object()
        .then_some((dim_i32(width), dim_i32(height), data))
}

fn format_channels(format: u32) -> usize {
    match format {
        constants::ALPHA
        | constants::LUMINANCE
        | constants::DEPTH_COMPONENT
        | constants::DEPTH_STENCIL
        | constants::RED
        | constants::RED_INTEGER => 1,
        constants::LUMINANCE_ALPHA | constants::RG | constants::RG_INTEGER => 2,
        constants::RGB | constants::RGB_INTEGER | constants::SRGB_EXT => 3,
        _ => 4,
    }
}

fn type_texel_bytes(ty: u32, channels: usize) -> usize {
    match ty {
        constants::UNSIGNED_SHORT
        | constants::SHORT
        | constants::HALF_FLOAT
        | constants::HALF_FLOAT_OES => channels.saturating_mul(2),
        constants::UNSIGNED_SHORT_5_6_5
        | constants::UNSIGNED_SHORT_4_4_4_4
        | constants::UNSIGNED_SHORT_5_5_5_1 => 2,
        constants::UNSIGNED_INT_2_10_10_10_REV
        | constants::UNSIGNED_INT_10F_11F_11F_REV
        | constants::UNSIGNED_INT_5_9_9_9_REV => 4,
        constants::FLOAT
        | constants::UNSIGNED_INT
        | constants::INT
        | constants::UNSIGNED_INT_24_8 => channels.saturating_mul(4),
        constants::FLOAT_32_UNSIGNED_INT_24_8_REV => 8,
        _ => channels,
    }
}

fn zero_image_bytes(width: u32, height: u32, depth: u32, format: u32, ty: u32) -> Vec<u8> {
    let texel = type_texel_bytes(ty, format_channels(format));
    let bytes = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(depth as usize)
        .saturating_mul(texel);
    vec![0u8; bytes.min(MAX_ZERO_IMAGE_BYTES)]
}

/// Dimensions and bytes for a DOM image source overload, with zero fallback for canvases.
fn dom_source_bytes(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    source: Value,
    format: u32,
    ty: u32,
) -> (i32, i32, Option<Vec<u8>>) {
    if source.is_nullish() {
        return (0, 0, None);
    }
    if let Some((width, height, data)) = image_data_parts(vm, host, source) {
        let bytes = read_buffer_bytes(vm, host, data, 0, 0).unwrap_or_else(|| {
            zero_image_bytes(width.max(0) as u32, height.max(0) as u32, 1, format, ty)
        });
        return (width, height, Some(bytes));
    }
    let width = prop_f64(vm, host, source, "width")
        .map(dim_i32)
        .unwrap_or(0);
    let height = prop_f64(vm, host, source, "height")
        .map(dim_i32)
        .unwrap_or(0);
    if width <= 0 || height <= 0 {
        return (width.max(0), height.max(0), Some(Vec::new()));
    }
    let bytes = zero_image_bytes(width as u32, height as u32, 1, format, ty);
    (width, height, Some(bytes))
}

/// Extracts upload bytes from a pixel argument; `None` means a null allocation upload.
#[allow(clippy::too_many_arguments)]
fn pixels_bytes(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    pixels: Value,
    src_offset: usize,
    src_length: usize,
    dims: (u32, u32, u32),
    format: u32,
    ty: u32,
) -> Option<Vec<u8>> {
    if pixels.is_nullish() {
        return None;
    }
    if pixels.is_number() {
        return Some(Vec::new());
    }
    if let Some(bytes) = read_buffer_bytes(vm, host, pixels, src_offset, src_length) {
        return Some(bytes);
    }
    if let Some((_, _, data)) = image_data_parts(vm, host, pixels) {
        let bytes = read_buffer_bytes(vm, host, data, src_offset, src_length).unwrap_or_default();
        return Some(bytes);
    }
    if prop_f64(vm, host, pixels, "width").is_some()
        && prop_f64(vm, host, pixels, "height").is_some()
    {
        let (width, height, depth) = dims;
        return Some(zero_image_bytes(width, height, depth.max(1), format, ty));
    }
    Some(Vec::new())
}

// ---------------------------------------------------------------------------
// Texture object methods
// ---------------------------------------------------------------------------

fn create_texture(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, _)) = ctx_node(vm, host, this) else {
        return Ok(Value::NULL);
    };
    let id = with_gl(vm, host, this, true, |ctx, _| ctx.create_texture()).unwrap_or(0);
    let handle = wrap_handle(vm, host, "WebGLTexture", node, id);
    mark_live(vm, host, handle, true);
    Ok(handle)
}

fn delete_texture(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, _)) = ctx_node(vm, host, this) else {
        return Ok(Value::UNDEFINED);
    };
    let target = arg(args, 0);
    let Some(id) = unwrap_handle(vm, host, target, "WebGLTexture", node) else {
        return Ok(Value::UNDEFINED);
    };
    if id != 0 {
        let _ = with_gl(vm, host, this, true, |ctx, _| ctx.delete_texture(id));
        mark_live(vm, host, target, false);
    }
    Ok(Value::UNDEFINED)
}

fn bind_texture(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, _)) = ctx_node(vm, host, this) else {
        return Ok(Value::UNDEFINED);
    };
    let Some(id) = unwrap_handle(vm, host, arg(args, 1), "WebGLTexture", node) else {
        return Ok(Value::UNDEFINED);
    };
    let target = arg_u32(vm, host, args, 0);
    let _ = with_gl(vm, host, this, true, |ctx, _| ctx.bind_texture(target, id));
    Ok(Value::UNDEFINED)
}

fn active_texture(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let unit = arg_u32(vm, host, args, 0);
    let _ = with_gl(vm, host, this, true, |ctx, _| ctx.active_texture(unit));
    Ok(Value::UNDEFINED)
}

fn is_texture(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, _)) = ctx_node(vm, host, this) else {
        return Ok(Value::FALSE);
    };
    if context_lost(vm, host, this) {
        return Ok(Value::FALSE);
    }
    let target = arg(args, 0);
    let valid = match unwrap_handle(vm, host, target, "WebGLTexture", node) {
        Some(id) if id != 0 => is_live(vm, host, target),
        _ => false,
    };
    Ok(bool_value(valid))
}

fn tex_parameteri(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = arg_u32(vm, host, args, 0);
    let pname = arg_u32(vm, host, args, 1);
    let param = arg_i32(vm, host, args, 2);
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.tex_parameteri(target, pname, param)
    });
    Ok(Value::UNDEFINED)
}

fn tex_parameterf(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = arg_u32(vm, host, args, 0);
    let pname = arg_u32(vm, host, args, 1);
    let param = arg_f32(vm, host, args, 2);
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.tex_parameterf(target, pname, param)
    });
    Ok(Value::UNDEFINED)
}

fn get_tex_parameter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, _)) = ctx_node(vm, host, this) else {
        return Ok(Value::NULL);
    };
    let target = arg_u32(vm, host, args, 0);
    let pname = arg_u32(vm, host, args, 1);
    let Some(param) = with_gl(vm, host, this, false, |ctx, _| {
        ctx.get_tex_parameter(target, pname)
    }) else {
        return Ok(Value::NULL);
    };
    Ok(param_to_js(vm, host, node, param))
}

fn generate_mipmap(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = arg_u32(vm, host, args, 0);
    let _ = with_gl(vm, host, this, true, |ctx, _| ctx.generate_mipmap(target));
    Ok(Value::UNDEFINED)
}

fn copy_tex_image_2d(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = arg_u32(vm, host, args, 0);
    let level = arg_i32(vm, host, args, 1);
    let internal = arg_u32(vm, host, args, 2);
    let x = arg_i32(vm, host, args, 3);
    let y = arg_i32(vm, host, args, 4);
    let width = arg_i32(vm, host, args, 5);
    let height = arg_i32(vm, host, args, 6);
    let _border = arg_i32(vm, host, args, 7);
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.copy_tex_image_2d(target, level, internal, x, y, width, height)
    });
    Ok(Value::UNDEFINED)
}

fn copy_tex_sub_image_2d(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = arg_u32(vm, host, args, 0);
    let level = arg_i32(vm, host, args, 1);
    let xoffset = arg_i32(vm, host, args, 2);
    let yoffset = arg_i32(vm, host, args, 3);
    let x = arg_i32(vm, host, args, 4);
    let y = arg_i32(vm, host, args, 5);
    let width = arg_i32(vm, host, args, 6);
    let height = arg_i32(vm, host, args, 7);
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.copy_tex_sub_image_2d(target, level, xoffset, yoffset, x, y, width, height)
    });
    Ok(Value::UNDEFINED)
}

fn compressed_tex_image_2d(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((_node, is_webgl2)) = ctx_node(vm, host, this) else {
        return Ok(Value::UNDEFINED);
    };
    let target = arg_u32(vm, host, args, 0);
    let level = arg_i32(vm, host, args, 1);
    let internal = arg_u32(vm, host, args, 2);
    let width = arg_i32(vm, host, args, 3);
    let height = arg_i32(vm, host, args, 4);
    let border = arg_i32(vm, host, args, 5);
    if is_webgl2 && args.len() >= 8 && arg(args, 6).is_number() {
        let image_size = arg_i32(vm, host, args, 6);
        let offset = signed_offset_arg(vm, host, args, 7);
        let _ = with_gl(vm, host, this, true, |ctx, _| {
            ctx.compressed_tex_image_2d_pbo(
                target, level, internal, width, height, border, image_size, offset,
            )
        });
        return Ok(Value::UNDEFINED);
    }
    let src_offset = element_offset_arg(vm, host, args, 7);
    let src_length = element_offset_arg(vm, host, args, 8);
    let bytes =
        read_buffer_bytes(vm, host, arg(args, 6), src_offset, src_length).unwrap_or_default();
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.compressed_tex_image_2d(target, level, internal, width, height, border, &bytes)
    });
    Ok(Value::UNDEFINED)
}

fn compressed_tex_sub_image_2d(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((_node, is_webgl2)) = ctx_node(vm, host, this) else {
        return Ok(Value::UNDEFINED);
    };
    let target = arg_u32(vm, host, args, 0);
    let level = arg_i32(vm, host, args, 1);
    let x = arg_i32(vm, host, args, 2);
    let y = arg_i32(vm, host, args, 3);
    let width = arg_i32(vm, host, args, 4);
    let height = arg_i32(vm, host, args, 5);
    let format = arg_u32(vm, host, args, 6);
    if is_webgl2 && args.len() >= 9 && arg(args, 7).is_number() {
        let image_size = arg_i32(vm, host, args, 7);
        let offset = signed_offset_arg(vm, host, args, 8);
        let _ = with_gl(vm, host, this, true, |ctx, _| {
            ctx.compressed_tex_sub_image_2d_pbo(
                target, level, x, y, width, height, format, image_size, offset,
            )
        });
        return Ok(Value::UNDEFINED);
    }
    let src_offset = element_offset_arg(vm, host, args, 8);
    let src_length = element_offset_arg(vm, host, args, 9);
    let bytes =
        read_buffer_bytes(vm, host, arg(args, 7), src_offset, src_length).unwrap_or_default();
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.compressed_tex_sub_image_2d(target, level, x, y, width, height, format, &bytes)
    });
    Ok(Value::UNDEFINED)
}

fn tex_image_2d_source(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = arg_u32(vm, host, args, 0);
    let level = arg_i32(vm, host, args, 1);
    let internal = arg_u32(vm, host, args, 2);
    let format = arg_u32(vm, host, args, 3);
    let ty = arg_u32(vm, host, args, 4);
    let source = arg(args, 5);
    if let Some((src_w, src_h, rgba)) = super::decode_dom_image_rgba8(vm, host, source) {
        let width = source_dim_i32(src_w);
        let height = source_dim_i32(src_h);
        let _ = with_gl(vm, host, this, true, |ctx, _| {
            ctx.tex_image_2d_from_rgba8(
                target, level, internal, width, height, format, ty, src_w, src_h, &rgba, false,
            )
        });
        return Ok(Value::UNDEFINED);
    }
    let (width, height, bytes) = dom_source_bytes(vm, host, source, format, ty);
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.tex_image_2d(
            target,
            level,
            internal,
            width,
            height,
            format,
            ty,
            bytes.as_deref(),
        )
    });
    Ok(Value::UNDEFINED)
}

fn tex_image_2d(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((_node, is_webgl2)) = ctx_node(vm, host, this) else {
        return Ok(Value::UNDEFINED);
    };
    if args.len() < 9 {
        return tex_image_2d_source(vm, host, this, args);
    }
    let target = arg_u32(vm, host, args, 0);
    let level = arg_i32(vm, host, args, 1);
    let internal = arg_u32(vm, host, args, 2);
    let width = arg_i32(vm, host, args, 3);
    let height = arg_i32(vm, host, args, 4);
    let _border = arg_i32(vm, host, args, 5);
    let format = arg_u32(vm, host, args, 6);
    let ty = arg_u32(vm, host, args, 7);
    let pixels = arg(args, 8);
    let src_offset = element_offset_arg(vm, host, args, 9);
    if is_webgl2 && pixels.is_number() {
        let offset = signed_offset_arg(vm, host, args, 8);
        let _ = with_gl(vm, host, this, true, |ctx, _| {
            ctx.tex_image_2d_pbo(target, level, internal, width, height, format, ty, offset)
        });
        return Ok(Value::UNDEFINED);
    }
    if let Some((src_w, src_h, rgba)) = super::decode_dom_image_rgba8(vm, host, pixels) {
        let _ = with_gl(vm, host, this, true, |ctx, _| {
            ctx.tex_image_2d_from_rgba8(
                target, level, internal, width, height, format, ty, src_w, src_h, &rgba, false,
            )
        });
        return Ok(Value::UNDEFINED);
    }
    let dims = (width.max(0) as u32, height.max(0) as u32, 1);
    let bytes = pixels_bytes(vm, host, pixels, src_offset, 0, dims, format, ty);
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.tex_image_2d(
            target,
            level,
            internal,
            width,
            height,
            format,
            ty,
            bytes.as_deref(),
        )
    });
    Ok(Value::UNDEFINED)
}

fn tex_sub_image_2d_source(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = arg_u32(vm, host, args, 0);
    let level = arg_i32(vm, host, args, 1);
    let x = arg_i32(vm, host, args, 2);
    let y = arg_i32(vm, host, args, 3);
    let format = arg_u32(vm, host, args, 4);
    let ty = arg_u32(vm, host, args, 5);
    let source = arg(args, 6);
    if let Some((src_w, src_h, rgba)) = super::decode_dom_image_rgba8(vm, host, source) {
        let width = source_dim_i32(src_w);
        let height = source_dim_i32(src_h);
        let _ = with_gl(vm, host, this, true, |ctx, _| {
            ctx.tex_sub_image_2d_from_rgba8(
                target, level, x, y, width, height, format, ty, src_w, src_h, &rgba, false,
            )
        });
        return Ok(Value::UNDEFINED);
    }
    let (width, height, bytes) = dom_source_bytes(vm, host, source, format, ty);
    let data = bytes.as_deref().unwrap_or(&[]);
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.tex_sub_image_2d(target, level, x, y, width, height, format, ty, data)
    });
    Ok(Value::UNDEFINED)
}

fn tex_sub_image_2d(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((_node, is_webgl2)) = ctx_node(vm, host, this) else {
        return Ok(Value::UNDEFINED);
    };
    if args.len() < 9 {
        return tex_sub_image_2d_source(vm, host, this, args);
    }
    let target = arg_u32(vm, host, args, 0);
    let level = arg_i32(vm, host, args, 1);
    let x = arg_i32(vm, host, args, 2);
    let y = arg_i32(vm, host, args, 3);
    let width = arg_i32(vm, host, args, 4);
    let height = arg_i32(vm, host, args, 5);
    let format = arg_u32(vm, host, args, 6);
    let ty = arg_u32(vm, host, args, 7);
    let pixels = arg(args, 8);
    let src_offset = element_offset_arg(vm, host, args, 9);
    if is_webgl2 && pixels.is_number() {
        let offset = signed_offset_arg(vm, host, args, 8);
        let _ = with_gl(vm, host, this, true, |ctx, _| {
            ctx.tex_sub_image_2d_pbo(target, level, x, y, width, height, format, ty, offset)
        });
        return Ok(Value::UNDEFINED);
    }
    if let Some((src_w, src_h, rgba)) = super::decode_dom_image_rgba8(vm, host, pixels) {
        let _ = with_gl(vm, host, this, true, |ctx, _| {
            ctx.tex_sub_image_2d_from_rgba8(
                target, level, x, y, width, height, format, ty, src_w, src_h, &rgba, false,
            )
        });
        return Ok(Value::UNDEFINED);
    }
    let dims = (width.max(0) as u32, height.max(0) as u32, 1);
    let bytes = pixels_bytes(vm, host, pixels, src_offset, 0, dims, format, ty).unwrap_or_default();
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.tex_sub_image_2d(target, level, x, y, width, height, format, ty, &bytes)
    });
    Ok(Value::UNDEFINED)
}

// ---------------------------------------------------------------------------
// Framebuffer and renderbuffer object methods
// ---------------------------------------------------------------------------

fn create_framebuffer(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, _)) = ctx_node(vm, host, this) else {
        return Ok(Value::NULL);
    };
    let id = with_gl(vm, host, this, true, |ctx, _| ctx.create_framebuffer()).unwrap_or(0);
    let handle = wrap_handle(vm, host, "WebGLFramebuffer", node, id);
    mark_live(vm, host, handle, true);
    Ok(handle)
}

fn delete_framebuffer(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, _)) = ctx_node(vm, host, this) else {
        return Ok(Value::UNDEFINED);
    };
    let target = arg(args, 0);
    let Some(id) = unwrap_handle(vm, host, target, "WebGLFramebuffer", node) else {
        return Ok(Value::UNDEFINED);
    };
    if id != 0 {
        let _ = with_gl(vm, host, this, true, |ctx, _| ctx.delete_framebuffer(id));
        mark_live(vm, host, target, false);
    }
    Ok(Value::UNDEFINED)
}

fn bind_framebuffer(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, _)) = ctx_node(vm, host, this) else {
        return Ok(Value::UNDEFINED);
    };
    let Some(id) = unwrap_handle(vm, host, arg(args, 1), "WebGLFramebuffer", node) else {
        return Ok(Value::UNDEFINED);
    };
    let target = arg_u32(vm, host, args, 0);
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.bind_framebuffer(target, id)
    });
    Ok(Value::UNDEFINED)
}

fn is_framebuffer(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, _)) = ctx_node(vm, host, this) else {
        return Ok(Value::FALSE);
    };
    if context_lost(vm, host, this) {
        return Ok(Value::FALSE);
    }
    let target = arg(args, 0);
    let valid = match unwrap_handle(vm, host, target, "WebGLFramebuffer", node) {
        Some(id) if id != 0 => is_live(vm, host, target),
        _ => false,
    };
    Ok(bool_value(valid))
}

fn framebuffer_texture_2d(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, _)) = ctx_node(vm, host, this) else {
        return Ok(Value::UNDEFINED);
    };
    let Some(texture) = unwrap_handle(vm, host, arg(args, 3), "WebGLTexture", node) else {
        return Ok(Value::UNDEFINED);
    };
    let target = arg_u32(vm, host, args, 0);
    let attachment = arg_u32(vm, host, args, 1);
    let textarget = arg_u32(vm, host, args, 2);
    let level = arg_i32(vm, host, args, 4);
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.framebuffer_texture_2d(target, attachment, textarget, texture, level)
    });
    Ok(Value::UNDEFINED)
}

fn framebuffer_renderbuffer(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, _)) = ctx_node(vm, host, this) else {
        return Ok(Value::UNDEFINED);
    };
    let Some(renderbuffer) = unwrap_handle(vm, host, arg(args, 3), "WebGLRenderbuffer", node)
    else {
        return Ok(Value::UNDEFINED);
    };
    let target = arg_u32(vm, host, args, 0);
    let attachment = arg_u32(vm, host, args, 1);
    let rb_target = arg_u32(vm, host, args, 2);
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.framebuffer_renderbuffer(target, attachment, rb_target, renderbuffer)
    });
    Ok(Value::UNDEFINED)
}

fn check_framebuffer_status(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if ctx_node(vm, host, this).is_none() {
        return Ok(Value::NULL);
    }
    let target = arg_u32(vm, host, args, 0);
    let status = with_gl(vm, host, this, false, |ctx, _| {
        ctx.check_framebuffer_status(target)
    })
    .unwrap_or(0);
    Ok(Value::from_u32(status))
}

fn get_framebuffer_attachment_parameter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, _)) = ctx_node(vm, host, this) else {
        return Ok(Value::NULL);
    };
    let target = arg_u32(vm, host, args, 0);
    let attachment = arg_u32(vm, host, args, 1);
    let pname = arg_u32(vm, host, args, 2);
    let Some(param) = with_gl(vm, host, this, false, |ctx, _| {
        ctx.get_framebuffer_attachment_parameter(target, attachment, pname)
    }) else {
        return Ok(Value::NULL);
    };
    Ok(param_to_js(vm, host, node, param))
}

fn create_renderbuffer(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, _)) = ctx_node(vm, host, this) else {
        return Ok(Value::NULL);
    };
    let id = with_gl(vm, host, this, true, |ctx, _| ctx.create_renderbuffer()).unwrap_or(0);
    let handle = wrap_handle(vm, host, "WebGLRenderbuffer", node, id);
    mark_live(vm, host, handle, true);
    Ok(handle)
}

fn delete_renderbuffer(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, _)) = ctx_node(vm, host, this) else {
        return Ok(Value::UNDEFINED);
    };
    let target = arg(args, 0);
    let Some(id) = unwrap_handle(vm, host, target, "WebGLRenderbuffer", node) else {
        return Ok(Value::UNDEFINED);
    };
    if id != 0 {
        let _ = with_gl(vm, host, this, true, |ctx, _| ctx.delete_renderbuffer(id));
        mark_live(vm, host, target, false);
    }
    Ok(Value::UNDEFINED)
}

fn bind_renderbuffer(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, _)) = ctx_node(vm, host, this) else {
        return Ok(Value::UNDEFINED);
    };
    let Some(id) = unwrap_handle(vm, host, arg(args, 1), "WebGLRenderbuffer", node) else {
        return Ok(Value::UNDEFINED);
    };
    let target = arg_u32(vm, host, args, 0);
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.bind_renderbuffer(target, id)
    });
    Ok(Value::UNDEFINED)
}

fn is_renderbuffer(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, _)) = ctx_node(vm, host, this) else {
        return Ok(Value::FALSE);
    };
    if context_lost(vm, host, this) {
        return Ok(Value::FALSE);
    }
    let target = arg(args, 0);
    let valid = match unwrap_handle(vm, host, target, "WebGLRenderbuffer", node) {
        Some(id) if id != 0 => is_live(vm, host, target),
        _ => false,
    };
    Ok(bool_value(valid))
}

fn renderbuffer_storage(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = arg_u32(vm, host, args, 0);
    let internal = arg_u32(vm, host, args, 1);
    let width = arg_i32(vm, host, args, 2);
    let height = arg_i32(vm, host, args, 3);
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.renderbuffer_storage(target, internal, width, height)
    });
    Ok(Value::UNDEFINED)
}

fn get_renderbuffer_parameter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, _)) = ctx_node(vm, host, this) else {
        return Ok(Value::NULL);
    };
    let target = arg_u32(vm, host, args, 0);
    let pname = arg_u32(vm, host, args, 1);
    let Some(param) = with_gl(vm, host, this, false, |ctx, _| {
        ctx.get_renderbuffer_parameter(target, pname)
    }) else {
        return Ok(Value::NULL);
    };
    Ok(param_to_js(vm, host, node, param))
}

// ---------------------------------------------------------------------------
// Draw and readback methods
// ---------------------------------------------------------------------------

fn draw_arrays(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let mode = arg_u32(vm, host, args, 0);
    let first = arg_i32(vm, host, args, 1);
    let count = arg_i32(vm, host, args, 2);
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.draw_arrays(mode, first, count)
    });
    Ok(Value::UNDEFINED)
}

fn draw_elements(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let mode = arg_u32(vm, host, args, 0);
    let count = arg_i32(vm, host, args, 1);
    let ty = arg_u32(vm, host, args, 2);
    let offset = byte_offset_arg(vm, host, args, 3);
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.draw_elements(mode, count, ty, offset)
    });
    Ok(Value::UNDEFINED)
}

fn read_pixels(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((_node, is_webgl2)) = ctx_node(vm, host, this) else {
        return Ok(Value::UNDEFINED);
    };
    let x = arg_i32(vm, host, args, 0);
    let y = arg_i32(vm, host, args, 1);
    let width = arg_i32(vm, host, args, 2);
    let height = arg_i32(vm, host, args, 3);
    let format = arg_u32(vm, host, args, 4);
    let ty = arg_u32(vm, host, args, 5);
    let dst = arg(args, 6);
    if is_webgl2 && dst.is_number() {
        let offset = byte_offset_arg(vm, host, args, 6);
        let _ = with_gl(vm, host, this, false, |ctx, _| {
            ctx.read_pixels_to_pbo(x, y, width, height, format, ty, offset)
        });
        return Ok(Value::UNDEFINED);
    }
    if dst.is_nullish() {
        let _ = with_gl(vm, host, this, false, |ctx, _| {
            ctx.read_pixels_typed(x, y, width, height, format, ty)
        });
        return Ok(Value::UNDEFINED);
    }
    let dst_offset = element_offset_arg(vm, host, args, 7);
    let Some(mut out) = read_buffer_bytes(vm, host, dst, dst_offset, 0) else {
        let _ = with_gl(vm, host, this, false, |ctx, _| {
            ctx.read_pixels_typed(x, y, width, height, format, ty)
        });
        return Ok(Value::UNDEFINED);
    };
    let written = with_gl(vm, host, this, false, |ctx, _| {
        ctx.read_pixels_into(x, y, width, height, format, ty, &mut out)
    })
    .unwrap_or(0);
    if written > 0 {
        let _ = write_buffer_bytes(vm, host, dst, dst_offset, &out[..written]);
    }
    Ok(Value::UNDEFINED)
}

// ---------------------------------------------------------------------------
// WebGL 2 3D and storage textures
// ---------------------------------------------------------------------------

fn tex_storage_2d(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = arg_u32(vm, host, args, 0);
    let levels = arg_i32(vm, host, args, 1);
    let internal = arg_u32(vm, host, args, 2);
    let width = arg_i32(vm, host, args, 3);
    let height = arg_i32(vm, host, args, 4);
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.tex_storage_2d(target, levels, internal, width, height)
    });
    Ok(Value::UNDEFINED)
}

fn tex_storage_3d(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = arg_u32(vm, host, args, 0);
    let levels = arg_i32(vm, host, args, 1);
    let internal = arg_u32(vm, host, args, 2);
    let width = arg_i32(vm, host, args, 3);
    let height = arg_i32(vm, host, args, 4);
    let depth = arg_i32(vm, host, args, 5);
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.tex_storage_3d(target, levels, internal, width, height, depth)
    });
    Ok(Value::UNDEFINED)
}

fn tex_image_3d(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((_node, is_webgl2)) = ctx_node(vm, host, this) else {
        return Ok(Value::UNDEFINED);
    };
    let target = arg_u32(vm, host, args, 0);
    let level = arg_i32(vm, host, args, 1);
    let internal = arg_u32(vm, host, args, 2);
    let width = arg_i32(vm, host, args, 3);
    let height = arg_i32(vm, host, args, 4);
    let depth = arg_i32(vm, host, args, 5);
    let _border = arg_i32(vm, host, args, 6);
    let format = arg_u32(vm, host, args, 7);
    let ty = arg_u32(vm, host, args, 8);
    let pixels = arg(args, 9);
    let src_offset = element_offset_arg(vm, host, args, 10);
    if is_webgl2 && pixels.is_number() {
        let offset = signed_offset_arg(vm, host, args, 9);
        let _ = with_gl(vm, host, this, true, |ctx, _| {
            ctx.tex_image_3d_pbo(
                target, level, internal, width, height, depth, format, ty, offset,
            )
        });
        return Ok(Value::UNDEFINED);
    }
    let dims = (
        width.max(0) as u32,
        height.max(0) as u32,
        depth.max(0) as u32,
    );
    let bytes = pixels_bytes(vm, host, pixels, src_offset, 0, dims, format, ty);
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.tex_image_3d(
            target,
            level,
            internal,
            width,
            height,
            depth,
            format,
            ty,
            bytes.as_deref(),
        )
    });
    Ok(Value::UNDEFINED)
}

fn tex_sub_image_3d(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((_node, is_webgl2)) = ctx_node(vm, host, this) else {
        return Ok(Value::UNDEFINED);
    };
    let target = arg_u32(vm, host, args, 0);
    let level = arg_i32(vm, host, args, 1);
    let x = arg_i32(vm, host, args, 2);
    let y = arg_i32(vm, host, args, 3);
    let z = arg_i32(vm, host, args, 4);
    let width = arg_i32(vm, host, args, 5);
    let height = arg_i32(vm, host, args, 6);
    let depth = arg_i32(vm, host, args, 7);
    let format = arg_u32(vm, host, args, 8);
    let ty = arg_u32(vm, host, args, 9);
    let pixels = arg(args, 10);
    let src_offset = element_offset_arg(vm, host, args, 11);
    if is_webgl2 && pixels.is_number() {
        let offset = signed_offset_arg(vm, host, args, 10);
        let _ = with_gl(vm, host, this, true, |ctx, _| {
            ctx.tex_sub_image_3d_pbo(
                target, level, x, y, z, width, height, depth, format, ty, offset,
            )
        });
        return Ok(Value::UNDEFINED);
    }
    let dims = (
        width.max(0) as u32,
        height.max(0) as u32,
        depth.max(0) as u32,
    );
    let bytes = pixels_bytes(vm, host, pixels, src_offset, 0, dims, format, ty).unwrap_or_default();
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.tex_sub_image_3d(
            target, level, x, y, z, width, height, depth, format, ty, &bytes,
        )
    });
    Ok(Value::UNDEFINED)
}

fn copy_tex_sub_image_3d(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = arg_u32(vm, host, args, 0);
    let level = arg_i32(vm, host, args, 1);
    let xoffset = arg_i32(vm, host, args, 2);
    let yoffset = arg_i32(vm, host, args, 3);
    let zoffset = arg_i32(vm, host, args, 4);
    let x = arg_i32(vm, host, args, 5);
    let y = arg_i32(vm, host, args, 6);
    let width = arg_i32(vm, host, args, 7);
    let height = arg_i32(vm, host, args, 8);
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.copy_tex_sub_image_3d(
            target, level, xoffset, yoffset, zoffset, x, y, width, height,
        )
    });
    Ok(Value::UNDEFINED)
}

fn compressed_tex_image_3d(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((_node, is_webgl2)) = ctx_node(vm, host, this) else {
        return Ok(Value::UNDEFINED);
    };
    let target = arg_u32(vm, host, args, 0);
    let level = arg_i32(vm, host, args, 1);
    let internal = arg_u32(vm, host, args, 2);
    let width = arg_i32(vm, host, args, 3);
    let height = arg_i32(vm, host, args, 4);
    let depth = arg_i32(vm, host, args, 5);
    let border = arg_i32(vm, host, args, 6);
    if is_webgl2 && args.len() >= 9 && arg(args, 7).is_number() {
        let image_size = arg_i32(vm, host, args, 7);
        let offset = signed_offset_arg(vm, host, args, 8);
        let _ = with_gl(vm, host, this, true, |ctx, _| {
            ctx.compressed_tex_image_3d_pbo(
                target, level, internal, width, height, depth, border, image_size, offset,
            )
        });
        return Ok(Value::UNDEFINED);
    }
    let src_offset = element_offset_arg(vm, host, args, 8);
    let src_length = element_offset_arg(vm, host, args, 9);
    let bytes =
        read_buffer_bytes(vm, host, arg(args, 7), src_offset, src_length).unwrap_or_default();
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.compressed_tex_image_3d(
            target, level, internal, width, height, depth, border, &bytes,
        )
    });
    Ok(Value::UNDEFINED)
}

fn compressed_tex_sub_image_3d(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((_node, is_webgl2)) = ctx_node(vm, host, this) else {
        return Ok(Value::UNDEFINED);
    };
    let target = arg_u32(vm, host, args, 0);
    let level = arg_i32(vm, host, args, 1);
    let x = arg_i32(vm, host, args, 2);
    let y = arg_i32(vm, host, args, 3);
    let z = arg_i32(vm, host, args, 4);
    let width = arg_i32(vm, host, args, 5);
    let height = arg_i32(vm, host, args, 6);
    let depth = arg_i32(vm, host, args, 7);
    let format = arg_u32(vm, host, args, 8);
    if is_webgl2 && args.len() >= 11 && arg(args, 9).is_number() {
        let image_size = arg_i32(vm, host, args, 9);
        let offset = signed_offset_arg(vm, host, args, 10);
        let _ = with_gl(vm, host, this, true, |ctx, _| {
            ctx.compressed_tex_sub_image_3d_pbo(
                target, level, x, y, z, width, height, depth, format, image_size, offset,
            )
        });
        return Ok(Value::UNDEFINED);
    }
    let src_offset = element_offset_arg(vm, host, args, 10);
    let src_length = element_offset_arg(vm, host, args, 11);
    let bytes =
        read_buffer_bytes(vm, host, arg(args, 9), src_offset, src_length).unwrap_or_default();
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.compressed_tex_sub_image_3d(
            target, level, x, y, z, width, height, depth, format, &bytes,
        )
    });
    Ok(Value::UNDEFINED)
}

// ---------------------------------------------------------------------------
// WebGL 2 samplers
// ---------------------------------------------------------------------------

fn create_sampler(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, _)) = ctx_node(vm, host, this) else {
        return Ok(Value::NULL);
    };
    let id = with_gl(vm, host, this, true, |ctx, _| ctx.create_sampler()).unwrap_or(0);
    let handle = wrap_handle(vm, host, "WebGLSampler", node, id);
    mark_live(vm, host, handle, true);
    Ok(handle)
}

fn delete_sampler(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, _)) = ctx_node(vm, host, this) else {
        return Ok(Value::UNDEFINED);
    };
    let target = arg(args, 0);
    let Some(id) = unwrap_handle(vm, host, target, "WebGLSampler", node) else {
        return Ok(Value::UNDEFINED);
    };
    if id != 0 {
        let _ = with_gl(vm, host, this, true, |ctx, _| ctx.delete_sampler(id));
        mark_live(vm, host, target, false);
    }
    Ok(Value::UNDEFINED)
}

fn bind_sampler(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, _)) = ctx_node(vm, host, this) else {
        return Ok(Value::UNDEFINED);
    };
    let Some(id) = unwrap_handle(vm, host, arg(args, 1), "WebGLSampler", node) else {
        return Ok(Value::UNDEFINED);
    };
    let unit = arg_u32(vm, host, args, 0);
    let _ = with_gl(vm, host, this, true, |ctx, _| ctx.bind_sampler(unit, id));
    Ok(Value::UNDEFINED)
}

fn is_sampler(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, _)) = ctx_node(vm, host, this) else {
        return Ok(Value::FALSE);
    };
    if context_lost(vm, host, this) {
        return Ok(Value::FALSE);
    }
    let target = arg(args, 0);
    let valid = match unwrap_handle(vm, host, target, "WebGLSampler", node) {
        Some(id) if id != 0 => is_live(vm, host, target),
        _ => false,
    };
    Ok(bool_value(valid))
}

fn sampler_parameteri(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, _)) = ctx_node(vm, host, this) else {
        return Ok(Value::UNDEFINED);
    };
    let Some(id) = unwrap_handle(vm, host, arg(args, 0), "WebGLSampler", node) else {
        return Ok(Value::UNDEFINED);
    };
    let pname = arg_u32(vm, host, args, 1);
    let param = arg_i32(vm, host, args, 2);
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.sampler_parameteri(id, pname, param)
    });
    Ok(Value::UNDEFINED)
}

fn sampler_parameterf(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, _)) = ctx_node(vm, host, this) else {
        return Ok(Value::UNDEFINED);
    };
    let Some(id) = unwrap_handle(vm, host, arg(args, 0), "WebGLSampler", node) else {
        return Ok(Value::UNDEFINED);
    };
    let pname = arg_u32(vm, host, args, 1);
    let param = arg_f32(vm, host, args, 2);
    let rounded = param.round() as i32;
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.sampler_parameteri(id, pname, rounded)
    });
    Ok(Value::UNDEFINED)
}

fn get_sampler_parameter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, _)) = ctx_node(vm, host, this) else {
        return Ok(Value::NULL);
    };
    let Some(id) = unwrap_handle(vm, host, arg(args, 0), "WebGLSampler", node) else {
        return Ok(Value::NULL);
    };
    let pname = arg_u32(vm, host, args, 1);
    let Some(param) = with_gl(vm, host, this, false, |ctx, _| {
        ctx.get_sampler_parameter(id, pname)
    }) else {
        return Ok(Value::NULL);
    };
    Ok(param_to_js(vm, host, node, param))
}

// ---------------------------------------------------------------------------
// WebGL 2 framebuffer, renderbuffer and draw methods
// ---------------------------------------------------------------------------

fn framebuffer_texture_layer(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, _)) = ctx_node(vm, host, this) else {
        return Ok(Value::UNDEFINED);
    };
    let Some(texture) = unwrap_handle(vm, host, arg(args, 2), "WebGLTexture", node) else {
        return Ok(Value::UNDEFINED);
    };
    let target = arg_u32(vm, host, args, 0);
    let attachment = arg_u32(vm, host, args, 1);
    let level = arg_i32(vm, host, args, 3);
    let layer = arg_i32(vm, host, args, 4);
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.framebuffer_texture_layer(target, attachment, texture, level, layer)
    });
    Ok(Value::UNDEFINED)
}

fn draw_buffers(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let buffers = read_u32_list(vm, host, arg(args, 0), 0, 0);
    let _ = with_gl(vm, host, this, true, |ctx, _| ctx.draw_buffers(&buffers));
    Ok(Value::UNDEFINED)
}

fn read_buffer(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let src = arg_u32(vm, host, args, 0);
    let _ = with_gl(vm, host, this, true, |ctx, _| ctx.read_buffer(src));
    Ok(Value::UNDEFINED)
}

fn blit_framebuffer(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let src_x0 = arg_i32(vm, host, args, 0);
    let src_y0 = arg_i32(vm, host, args, 1);
    let src_x1 = arg_i32(vm, host, args, 2);
    let src_y1 = arg_i32(vm, host, args, 3);
    let dst_x0 = arg_i32(vm, host, args, 4);
    let dst_y0 = arg_i32(vm, host, args, 5);
    let dst_x1 = arg_i32(vm, host, args, 6);
    let dst_y1 = arg_i32(vm, host, args, 7);
    let mask = arg_u32(vm, host, args, 8);
    let filter = arg_u32(vm, host, args, 9);
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.blit_framebuffer(
            src_x0, src_y0, src_x1, src_y1, dst_x0, dst_y0, dst_x1, dst_y1, mask, filter,
        )
    });
    Ok(Value::UNDEFINED)
}

fn invalidate_framebuffer(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = arg_u32(vm, host, args, 0);
    let attachments = read_u32_list(vm, host, arg(args, 1), 0, 0);
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.invalidate_framebuffer(target, &attachments)
    });
    Ok(Value::UNDEFINED)
}

fn invalidate_sub_framebuffer(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = arg_u32(vm, host, args, 0);
    let attachments = read_u32_list(vm, host, arg(args, 1), 0, 0);
    let x = arg_i32(vm, host, args, 2);
    let y = arg_i32(vm, host, args, 3);
    let width = arg_i32(vm, host, args, 4);
    let height = arg_i32(vm, host, args, 5);
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.invalidate_sub_framebuffer(target, &attachments, x, y, width, height)
    });
    Ok(Value::UNDEFINED)
}

fn renderbuffer_storage_multisample(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = arg_u32(vm, host, args, 0);
    let samples = arg_i32(vm, host, args, 1);
    let internal = arg_u32(vm, host, args, 2);
    let width = arg_i32(vm, host, args, 3);
    let height = arg_i32(vm, host, args, 4);
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.renderbuffer_storage_multisample(target, samples, internal, width, height)
    });
    Ok(Value::UNDEFINED)
}

fn get_internalformat_parameter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, _)) = ctx_node(vm, host, this) else {
        return Ok(Value::NULL);
    };
    let _target = arg_u32(vm, host, args, 0);
    let _internal = arg_u32(vm, host, args, 1);
    let pname = arg_u32(vm, host, args, 2);
    let max_samples = with_gl(vm, host, this, false, |ctx, _| {
        if let ParameterValue::Int(value) = ctx.get_parameter(constants::MAX_SAMPLES) {
            value.max(0)
        } else {
            0
        }
    })
    .unwrap_or(0);
    let param = match pname {
        constants::SAMPLES if max_samples > 0 => ParameterValue::Ints(vec![max_samples]),
        constants::SAMPLES => ParameterValue::Ints(Vec::new()),
        NUM_SAMPLE_COUNTS => ParameterValue::Int(i32::from(max_samples > 0)),
        _ => ParameterValue::Unsupported,
    };
    Ok(param_to_js(vm, host, node, param))
}

fn draw_arrays_instanced(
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

fn draw_elements_instanced(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let mode = arg_u32(vm, host, args, 0);
    let count = arg_i32(vm, host, args, 1);
    let ty = arg_u32(vm, host, args, 2);
    let offset = byte_offset_arg(vm, host, args, 3);
    let instance_count = arg_i32(vm, host, args, 4);
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.draw_elements_instanced(mode, count, ty, offset, instance_count)
    });
    Ok(Value::UNDEFINED)
}

fn draw_range_elements(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let mode = arg_u32(vm, host, args, 0);
    let start = arg_u32(vm, host, args, 1);
    let end = arg_u32(vm, host, args, 2);
    let count = arg_i32(vm, host, args, 3);
    let ty = arg_u32(vm, host, args, 4);
    let offset = byte_offset_arg(vm, host, args, 5);
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.draw_range_elements(mode, start, end, count, ty, offset)
    });
    Ok(Value::UNDEFINED)
}

// ---------------------------------------------------------------------------
// Prototype installation
// ---------------------------------------------------------------------------

fn install_textures(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, proto: ObjectId) {
    install_fn(vm, host, proto, "createTexture", create_texture);
    install_fn(vm, host, proto, "deleteTexture", delete_texture);
    install_fn(vm, host, proto, "bindTexture", bind_texture);
    install_fn(vm, host, proto, "activeTexture", active_texture);
    install_fn(vm, host, proto, "isTexture", is_texture);
    install_fn(vm, host, proto, "texParameteri", tex_parameteri);
    install_fn(vm, host, proto, "texParameterf", tex_parameterf);
    install_fn(vm, host, proto, "getTexParameter", get_tex_parameter);
    install_fn(vm, host, proto, "generateMipmap", generate_mipmap);
    install_fn(vm, host, proto, "copyTexImage2D", copy_tex_image_2d);
    install_fn(vm, host, proto, "copyTexSubImage2D", copy_tex_sub_image_2d);
    install_fn(
        vm,
        host,
        proto,
        "compressedTexImage2D",
        compressed_tex_image_2d,
    );
    install_fn(
        vm,
        host,
        proto,
        "compressedTexSubImage2D",
        compressed_tex_sub_image_2d,
    );
    install_fn(vm, host, proto, "texImage2D", tex_image_2d);
    install_fn(vm, host, proto, "texSubImage2D", tex_sub_image_2d);
}

fn install_framebuffers(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, proto: ObjectId) {
    install_fn(vm, host, proto, "createFramebuffer", create_framebuffer);
    install_fn(vm, host, proto, "deleteFramebuffer", delete_framebuffer);
    install_fn(vm, host, proto, "bindFramebuffer", bind_framebuffer);
    install_fn(vm, host, proto, "isFramebuffer", is_framebuffer);
    install_fn(
        vm,
        host,
        proto,
        "framebufferTexture2D",
        framebuffer_texture_2d,
    );
    install_fn(
        vm,
        host,
        proto,
        "framebufferRenderbuffer",
        framebuffer_renderbuffer,
    );
    install_fn(
        vm,
        host,
        proto,
        "checkFramebufferStatus",
        check_framebuffer_status,
    );
    install_fn(
        vm,
        host,
        proto,
        "getFramebufferAttachmentParameter",
        get_framebuffer_attachment_parameter,
    );
    install_fn(vm, host, proto, "createRenderbuffer", create_renderbuffer);
    install_fn(vm, host, proto, "deleteRenderbuffer", delete_renderbuffer);
    install_fn(vm, host, proto, "bindRenderbuffer", bind_renderbuffer);
    install_fn(vm, host, proto, "isRenderbuffer", is_renderbuffer);
    install_fn(vm, host, proto, "renderbufferStorage", renderbuffer_storage);
    install_fn(
        vm,
        host,
        proto,
        "getRenderbufferParameter",
        get_renderbuffer_parameter,
    );
}

fn install_draws(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, proto: ObjectId) {
    install_fn(vm, host, proto, "drawArrays", draw_arrays);
    install_fn(vm, host, proto, "drawElements", draw_elements);
    install_fn(vm, host, proto, "readPixels", read_pixels);
}

fn install_webgl2_textures(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, proto: ObjectId) {
    install_fn(vm, host, proto, "texStorage2D", tex_storage_2d);
    install_fn(vm, host, proto, "texImage3D", tex_image_3d);
    install_fn(vm, host, proto, "texSubImage3D", tex_sub_image_3d);
    install_fn(vm, host, proto, "texStorage3D", tex_storage_3d);
    install_fn(vm, host, proto, "copyTexSubImage3D", copy_tex_sub_image_3d);
    install_fn(
        vm,
        host,
        proto,
        "compressedTexImage3D",
        compressed_tex_image_3d,
    );
    install_fn(
        vm,
        host,
        proto,
        "compressedTexSubImage3D",
        compressed_tex_sub_image_3d,
    );
}

fn install_webgl2_samplers(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, proto: ObjectId) {
    install_fn(vm, host, proto, "createSampler", create_sampler);
    install_fn(vm, host, proto, "deleteSampler", delete_sampler);
    install_fn(vm, host, proto, "bindSampler", bind_sampler);
    install_fn(vm, host, proto, "isSampler", is_sampler);
    install_fn(vm, host, proto, "samplerParameteri", sampler_parameteri);
    install_fn(vm, host, proto, "samplerParameterf", sampler_parameterf);
    install_fn(
        vm,
        host,
        proto,
        "getSamplerParameter",
        get_sampler_parameter,
    );
}

fn install_webgl2_fbos(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, proto: ObjectId) {
    install_fn(
        vm,
        host,
        proto,
        "framebufferTextureLayer",
        framebuffer_texture_layer,
    );
    install_fn(vm, host, proto, "drawBuffers", draw_buffers);
    install_fn(vm, host, proto, "readBuffer", read_buffer);
    install_fn(vm, host, proto, "blitFramebuffer", blit_framebuffer);
    install_fn(
        vm,
        host,
        proto,
        "invalidateFramebuffer",
        invalidate_framebuffer,
    );
    install_fn(
        vm,
        host,
        proto,
        "invalidateSubFramebuffer",
        invalidate_sub_framebuffer,
    );
    install_fn(
        vm,
        host,
        proto,
        "renderbufferStorageMultisample",
        renderbuffer_storage_multisample,
    );
    install_fn(
        vm,
        host,
        proto,
        "getInternalformatParameter",
        get_internalformat_parameter,
    );
}

fn install_webgl2_draws(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, proto: ObjectId) {
    install_fn(
        vm,
        host,
        proto,
        "drawArraysInstanced",
        draw_arrays_instanced,
    );
    install_fn(
        vm,
        host,
        proto,
        "drawElementsInstanced",
        draw_elements_instanced,
    );
    install_fn(vm, host, proto, "drawRangeElements", draw_range_elements);
}

pub(super) fn install_textures_fbos_draw(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    gl1_proto: ObjectId,
    gl2_proto: ObjectId,
) {
    install_textures(vm, host, gl1_proto);
    install_framebuffers(vm, host, gl1_proto);
    install_draws(vm, host, gl1_proto);
    install_webgl2_textures(vm, host, gl2_proto);
    install_webgl2_samplers(vm, host, gl2_proto);
    install_webgl2_fbos(vm, host, gl2_proto);
    install_webgl2_draws(vm, host, gl2_proto);
}
