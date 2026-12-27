// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! WebGL 1 & 2 buffer, vertex array, vertex attribute, shader, program and uniform bindings.

use std::cell::RefCell;

use kitesurf_webgl::gl::constants;
use kitesurf_webgl::gl::{GlContext, ParameterValue};
use rustc_hash::FxHashMap;
use wind::builtins::typed_array::view::{buffer_slice, view_parts};
use wind::builtins::typed_array_ops::TypedArrayKind;
use wind::error::JsError;
use wind::heap::ObjectKind;
use wind::host::HostHooks;
use wind::realm::TYPED_DATA_VIEW;
use wind::value::{ObjectId, Value};
use wind::vm::{NativeFnPtr, Vm, get_element, get_property, plain_array_items, set_property};

use crate::state::make_js_array;
use crate::strings::{intern_js_str, with_js_str};

use super::{
    arg_bool, arg_f32, arg_i32, arg_str, arg_u32, ctx_node, install_fn, make_active_info,
    on_program_linked, param_to_js, read_buffer_bytes, read_f32_list, read_i32_list, read_u32_list,
    unwrap_handle, unwrap_uniform_loc, with_gl, with_gl_by_node, wrap_handle, wrap_uniform_loc,
    write_buffer_bytes,
};

thread_local! {
    /// Shaders attached to each `(context node, program id)` pair for `getAttachedShaders`.
    static ATTACHED_SHADERS: RefCell<FxHashMap<(u32, u32), Vec<u32>>> =
        RefCell::new(FxHashMap::default());
}

#[derive(Clone, Copy)]
enum UniformKind {
    Float,
    Signed,
    Unsigned,
}

#[derive(Clone, Copy)]
enum MatrixShape {
    Square2,
    Square3,
    Square4,
    Tall2x3,
    Wide3x2,
    Tall2x4,
    Wide4x2,
    Tall3x4,
    Wide4x3,
}

const LIVE_KEY: &str = "__ks_gl_live";

fn arg(args: &[Value], index: usize) -> Value {
    args.get(index).copied().unwrap_or(Value::UNDEFINED)
}

fn bool_value(value: bool) -> Value {
    if value { Value::TRUE } else { Value::FALSE }
}

fn mark_live(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value, live: bool) {
    let atom = vm.intern(LIVE_KEY);
    let _ = set_property(vm, host, value, atom, bool_value(live), false);
}

fn is_live(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> bool {
    let atom = vm.intern(LIVE_KEY);
    match get_property(vm, host, value, atom) {
        Ok(found) if !found.is_undefined() => arg_bool(vm, host, &[found], 0),
        _ => true,
    }
}

/// Converts a GLintptr/GLsizeiptr argument; negative values become a rejected large offset.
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

fn element_offset_arg(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
    index: usize,
) -> usize {
    arg_u32(vm, host, args, index) as usize
}

/// Element byte size stored under a Wind TypedArray or DataView kind code.
fn view_elem_size(kind: u8) -> Option<usize> {
    if kind == TYPED_DATA_VIEW {
        return Some(1);
    }
    TypedArrayKind::from_code(kind).map(|kind| kind.elem_size() as usize)
}

/// Resolves a TypedArray of `kind_code` to its backing buffer and byte range.
fn typed_slice_range(
    vm: &Vm,
    value: Value,
    kind_code: u8,
    src_offset: usize,
    src_length: usize,
) -> Option<(ObjectId, usize, usize, usize)> {
    let id = value.as_object()?;
    let parts = view_parts(vm, id)?;
    if parts.kind != kind_code {
        return None;
    }
    let elem_size = view_elem_size(parts.kind)?;
    let available = parts.length as usize;
    if src_offset > available {
        return None;
    }
    let elements = if src_length > 0 {
        src_length.min(available - src_offset)
    } else {
        available - src_offset
    };
    let start = (parts.byte_offset as usize).checked_add(src_offset.checked_mul(elem_size)?)?;
    let end = start.checked_add(elements.checked_mul(elem_size)?)?;
    Some((parts.buffer, start, end, elements))
}

/// Resolves a Wind view to its backing buffer and byte range for buffer writes.
fn view_byte_range(
    vm: &Vm,
    id: ObjectId,
    src_offset: usize,
    length: usize,
) -> Option<(ObjectId, usize, usize)> {
    let parts = view_parts(vm, id)?;
    let elem_size = view_elem_size(parts.kind)?;
    let available = parts.length as usize;
    if src_offset > available {
        return None;
    }
    let count = if length > 0 {
        if src_offset.checked_add(length)? > available {
            return None;
        }
        length
    } else {
        available - src_offset
    };
    let start = (parts.byte_offset as usize).checked_add(src_offset.checked_mul(elem_size)?)?;
    let end = start.checked_add(count.checked_mul(elem_size)?)?;
    Some((parts.buffer, start, end))
}

/// Slices bytes from an ArrayBuffer for `srcOffset` and `srcLength`.
fn array_buffer_slice(bytes: &[u8], src_offset: usize, length: usize) -> Option<&[u8]> {
    if src_offset > bytes.len() {
        return None;
    }
    let end = if length > 0 {
        let end = src_offset.checked_add(length)?;
        if end > bytes.len() {
            return None;
        }
        end
    } else {
        bytes.len()
    };
    bytes.get(src_offset..end)
}

/// Feeds a Wind buffer's bytes to `f` without copying; returns false if unreadable.
fn with_buffer_bytes(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    src_offset: usize,
    length: usize,
    f: impl FnOnce(&[u8]),
) -> bool {
    if let Some(id) = value.as_object() {
        match vm.heap.kind_of(id) {
            ObjectKind::TypedArray => {
                if let Some((buffer, start, end)) = view_byte_range(vm, id, src_offset, length)
                    && let Some(bytes) = buffer_slice(vm, buffer)
                    && let Some(slice) = bytes.get(start..end)
                {
                    f(slice);
                    return true;
                }
            }
            ObjectKind::ArrayBuffer => {
                if let Some(bytes) = buffer_slice(vm, id)
                    && let Some(slice) = array_buffer_slice(bytes, src_offset, length)
                {
                    f(slice);
                    return true;
                }
            }
            _ => {}
        }
    }
    let Some(bytes) = read_buffer_bytes(vm, host, value, src_offset, length) else {
        return false;
    };
    f(&bytes);
    true
}

/// Returns `(context node, object id)` when `args[index]` is a matching WebGL handle.
fn handle_id(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    index: usize,
    ctor: &str,
) -> Option<(u32, u32)> {
    let (node, _) = ctx_node(vm, host, this)?;
    let id = unwrap_handle(vm, host, arg(args, index), ctor, node)?;
    Some((node, id))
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

fn track_attach(node: u32, program: u32, shader: u32) {
    ATTACHED_SHADERS.with(|map| {
        let mut map = map.borrow_mut();
        let list = map.entry((node, program)).or_default();
        if !list.contains(&shader) {
            list.push(shader);
        }
    });
}

fn untrack_attach(node: u32, program: u32, shader: u32) {
    ATTACHED_SHADERS.with(|map| {
        if let Some(list) = map.borrow_mut().get_mut(&(node, program)) {
            list.retain(|&id| id != shader);
        }
    });
}

fn clear_tracked_program(node: u32, program: u32) {
    ATTACHED_SHADERS.with(|map| {
        map.borrow_mut().remove(&(node, program));
    });
}

fn tracked_shaders(node: u32, program: u32) -> Vec<u32> {
    ATTACHED_SHADERS.with(|map| {
        map.borrow()
            .get(&(node, program))
            .cloned()
            .unwrap_or_default()
    })
}

fn current_program(ctx: &mut GlContext) -> u32 {
    match ctx.get_parameter(constants::CURRENT_PROGRAM) {
        ParameterValue::Int(id) if id > 0 => id as u32,
        _ => 0,
    }
}

fn with_uniform_loc(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    f: impl FnOnce(&mut GlContext, i32),
) -> Result<Value, JsError> {
    let Some((node, _)) = ctx_node(vm, host, this) else {
        return Ok(Value::UNDEFINED);
    };
    let Some((prog, loc)) = unwrap_uniform_loc(vm, host, arg(args, 0), node) else {
        return Ok(Value::UNDEFINED);
    };
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        if current_program(ctx) == prog {
            f(ctx, loc);
        }
    });
    Ok(Value::UNDEFINED)
}

fn apply_uniform_f32(ctx: &mut GlContext, loc: i32, count: usize, values: [f32; 4]) {
    match count {
        1 => ctx.uniform1f(loc, values[0]),
        2 => ctx.uniform2f(loc, values[0], values[1]),
        3 => ctx.uniform3f(loc, values[0], values[1], values[2]),
        _ => ctx.uniform4f(loc, values[0], values[1], values[2], values[3]),
    }
}

fn apply_uniform_i32(ctx: &mut GlContext, loc: i32, count: usize, values: [i32; 4]) {
    match count {
        1 => ctx.uniform1i(loc, values[0]),
        2 => ctx.uniform2i(loc, values[0], values[1]),
        3 => ctx.uniform3i(loc, values[0], values[1], values[2]),
        _ => ctx.uniform4i(loc, values[0], values[1], values[2], values[3]),
    }
}

fn apply_uniform_u32(ctx: &mut GlContext, loc: i32, count: usize, values: [u32; 4]) {
    match count {
        1 => ctx.uniform_1uiv(loc, &values[..1]),
        2 => ctx.uniform_2uiv(loc, &values[..2]),
        3 => ctx.uniform_3uiv(loc, &values[..3]),
        _ => ctx.uniform_4uiv(loc, &values),
    }
}

fn apply_uniform_f32_vec(ctx: &mut GlContext, loc: i32, count: usize, values: &[f32]) {
    match count {
        1 => ctx.uniform1fv(loc, values),
        2 => ctx.uniform2fv(loc, values),
        3 => ctx.uniform3fv(loc, values),
        _ => ctx.uniform4fv(loc, values),
    }
}

fn apply_uniform_i32_vec(ctx: &mut GlContext, loc: i32, count: usize, values: &[i32]) {
    match count {
        1 => ctx.uniform1iv(loc, values),
        2 => ctx.uniform2iv(loc, values),
        3 => ctx.uniform3iv(loc, values),
        _ => ctx.uniform4iv(loc, values),
    }
}

fn apply_uniform_u32_vec(ctx: &mut GlContext, loc: i32, count: usize, values: &[u32]) {
    match count {
        1 => ctx.uniform_1uiv(loc, values),
        2 => ctx.uniform_2uiv(loc, values),
        3 => ctx.uniform_3uiv(loc, values),
        _ => ctx.uniform_4uiv(loc, values),
    }
}

fn apply_uniform_matrix(
    ctx: &mut GlContext,
    loc: i32,
    transpose: bool,
    values: &[f32],
    shape: MatrixShape,
) {
    match shape {
        MatrixShape::Square2 => ctx.uniform_matrix2fv(loc, transpose, values),
        MatrixShape::Square3 => ctx.uniform_matrix3fv(loc, transpose, values),
        MatrixShape::Square4 => ctx.uniform_matrix4fv(loc, transpose, values),
        MatrixShape::Tall2x3 => ctx.uniform_matrix_2x3fv(loc, transpose, values),
        MatrixShape::Wide3x2 => ctx.uniform_matrix_3x2fv(loc, transpose, values),
        MatrixShape::Tall2x4 => ctx.uniform_matrix_2x4fv(loc, transpose, values),
        MatrixShape::Wide4x2 => ctx.uniform_matrix_4x2fv(loc, transpose, values),
        MatrixShape::Tall3x4 => ctx.uniform_matrix_3x4fv(loc, transpose, values),
        MatrixShape::Wide4x3 => ctx.uniform_matrix_4x3fv(loc, transpose, values),
    }
}

/// Largest uniform vector count served by the stack decode fast path.
const STACK_VALUES: usize = 16;

/// One 4-byte typed-array element kind readable for WebGL uniforms and attributes.
trait UniformElem: Copy {
    const KIND: TypedArrayKind;
    const ZERO: Self;
    fn decode_le(chunk: [u8; 4]) -> Self;
    fn from_f64(number: f64) -> Self;
    fn read_list(
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
        value: Value,
        src_offset: usize,
        src_length: usize,
    ) -> Vec<Self>;
}

impl UniformElem for f32 {
    const KIND: TypedArrayKind = TypedArrayKind::Float32;
    const ZERO: Self = 0.0;
    fn decode_le(chunk: [u8; 4]) -> Self {
        Self::from_le_bytes(chunk)
    }
    fn from_f64(number: f64) -> Self {
        number as f32
    }
    fn read_list(
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
        value: Value,
        src_offset: usize,
        src_length: usize,
    ) -> Vec<Self> {
        read_f32_list(vm, host, value, src_offset, src_length)
    }
}

impl UniformElem for i32 {
    const KIND: TypedArrayKind = TypedArrayKind::Int32;
    const ZERO: Self = 0;
    fn decode_le(chunk: [u8; 4]) -> Self {
        Self::from_le_bytes(chunk)
    }
    fn from_f64(number: f64) -> Self {
        if number.is_nan() || number.is_infinite() {
            return 0;
        }
        number
            .trunc()
            .clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
    }
    fn read_list(
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
        value: Value,
        src_offset: usize,
        src_length: usize,
    ) -> Vec<Self> {
        read_i32_list(vm, host, value, src_offset, src_length)
    }
}

impl UniformElem for u32 {
    const KIND: TypedArrayKind = TypedArrayKind::Uint32;
    const ZERO: Self = 0;
    fn decode_le(chunk: [u8; 4]) -> Self {
        Self::from_le_bytes(chunk)
    }
    fn from_f64(number: f64) -> Self {
        if number.is_nan() || number <= 0.0 {
            return 0;
        }
        if number >= f64::from(u32::MAX) {
            return u32::MAX;
        }
        number.trunc() as u32
    }
    fn read_list(
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
        value: Value,
        src_offset: usize,
        src_length: usize,
    ) -> Vec<Self> {
        read_u32_list(vm, host, value, src_offset, src_length)
    }
}

/// Decodes a small typed array into `out`; `None` defers to the generic reader.
fn read_typed_stack<T: UniformElem>(
    vm: &Vm,
    value: Value,
    src_offset: usize,
    src_length: usize,
    out: &mut [T; STACK_VALUES],
) -> Option<usize> {
    let (buffer, start, end, elements) =
        typed_slice_range(vm, value, T::KIND.code(), src_offset, src_length)?;
    if elements > STACK_VALUES {
        return None;
    }
    if elements == 0 {
        return Some(0);
    }
    let bytes = buffer_slice(vm, buffer)?;
    let slice = bytes.get(start..end)?;
    for (slot, chunk) in out.iter_mut().zip(slice.chunks_exact(4)) {
        *slot = T::decode_le([chunk[0], chunk[1], chunk[2], chunk[3]]);
    }
    Some(elements)
}

/// Reads a small JS array into `out`; `None` defers to the generic reader.
fn read_array_stack<T: UniformElem>(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    src_offset: usize,
    src_length: usize,
    out: &mut [T],
) -> Option<usize> {
    let id = value.as_object()?;
    if vm.heap.kind_of(id) != ObjectKind::Array {
        return None;
    }
    let available = array_like_len(vm, host, value);
    if src_offset >= available {
        return Some(0);
    }
    let count = if src_length > 0 {
        src_length.min(available - src_offset)
    } else {
        available - src_offset
    };
    if count > out.len() {
        return None;
    }
    for (slot, index) in out.iter_mut().zip(src_offset..src_offset + count) {
        let key = element_key(index);
        let item = get_element(vm, host, value, key).unwrap_or(Value::UNDEFINED);
        *slot = T::from_f64(array_number(vm, host, item));
    }
    Some(count)
}

/// Reads an array-like `length` the way `webgl::array_like_len` does.
fn array_like_len(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, val: Value) -> usize {
    if let Some(id) = val.as_object()
        && let Some(parts) = view_parts(vm, id)
    {
        return parts.length as usize;
    }
    let atom = vm.intern("length");
    let Ok(length) = get_property(vm, host, val, atom) else {
        return 0;
    };
    let number = array_number(vm, host, length);
    if number.is_finite() && number > 0.0 {
        number.min(f64::from(u32::MAX)) as usize
    } else {
        0
    }
}

/// Builds an element key matching `webgl::element_key`.
fn element_key(index: usize) -> Value {
    match u32::try_from(index) {
        Ok(key) => Value::from_u32(key),
        Err(_) => Value::from_number(index as f64),
    }
}

/// Converts an element to `f64` with `webgl::f64_of` semantics.
fn array_number(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> f64 {
    if let Some(number) = value.as_f64() {
        return number;
    }
    if let Some(boolean) = value.as_bool() {
        return if boolean { 1.0 } else { 0.0 };
    }
    if value.is_null() {
        return 0.0;
    }
    if value.is_undefined() {
        return f64::NAN;
    }
    if value.is_string() {
        let text = with_js_str(vm, value, |s| s.to_owned());
        return parse_numeric_string(&text);
    }
    if value.is_object() {
        let primitive = primitive_number(vm, host, value);
        return array_number(vm, host, primitive);
    }
    f64::NAN
}

/// Coerces an object to its first callable `valueOf`/`toString` primitive.
fn primitive_number(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> Value {
    if !value.is_object() {
        return value;
    }
    for method in ["valueOf", "toString"] {
        let atom = vm.intern(method);
        if let Ok(function) = get_property(vm, host, value, atom)
            && wind::vm::is_callable(vm, function)
            && let Ok(result) = vm.call_value(function, value, &[], host)
            && !result.is_object()
        {
            return result;
        }
    }
    Value::UNDEFINED
}

/// Parses a numeric string the way `webgl::parse_numeric_string` does.
fn parse_numeric_string(text: &str) -> f64 {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return 0.0;
    }
    if let Ok(number) = trimmed.parse::<f64>() {
        return number;
    }
    let stripped = trimmed.trim_end_matches(|c: char| c.is_ascii_alphabetic() || c == '%');
    stripped.parse::<f64>().unwrap_or(f64::NAN)
}

/// Calls `f` with array-like values, using a stack buffer for small inputs.
fn with_uniform_values<T: UniformElem, R>(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    src_offset: usize,
    src_length: usize,
    f: impl FnOnce(&mut Vm, &mut dyn HostHooks<Vm>, &[T]) -> R,
) -> R {
    let mut stack = [T::ZERO; STACK_VALUES];
    if let Some(elements) = read_typed_stack(vm, value, src_offset, src_length, &mut stack) {
        return f(vm, host, &stack[..elements]);
    }
    if let Some(elements) = read_array_stack(vm, host, value, src_offset, src_length, &mut stack) {
        return f(vm, host, &stack[..elements]);
    }
    let values = T::read_list(vm, host, value, src_offset, src_length);
    f(vm, host, &values)
}

fn uniform_vec_call(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    kind: UniformKind,
    count: usize,
) -> Result<Value, JsError> {
    let src_offset = element_offset_arg(vm, host, args, 2);
    let src_length = element_offset_arg(vm, host, args, 3);
    let value = arg(args, 1);
    match kind {
        UniformKind::Float => with_uniform_values(
            vm,
            host,
            value,
            src_offset,
            src_length,
            |vm, host, values: &[f32]| {
                with_uniform_loc(vm, host, this, args, |ctx, loc| {
                    apply_uniform_f32_vec(ctx, loc, count, values)
                })
            },
        ),
        UniformKind::Signed => with_uniform_values(
            vm,
            host,
            value,
            src_offset,
            src_length,
            |vm, host, values: &[i32]| {
                with_uniform_loc(vm, host, this, args, |ctx, loc| {
                    apply_uniform_i32_vec(ctx, loc, count, values)
                })
            },
        ),
        UniformKind::Unsigned => with_uniform_values(
            vm,
            host,
            value,
            src_offset,
            src_length,
            |vm, host, values: &[u32]| {
                with_uniform_loc(vm, host, this, args, |ctx, loc| {
                    apply_uniform_u32_vec(ctx, loc, count, values)
                })
            },
        ),
    }
}

fn uniform_matrix_call(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    shape: MatrixShape,
) -> Result<Value, JsError> {
    let transpose = arg_bool(vm, host, args, 1);
    let src_offset = element_offset_arg(vm, host, args, 3);
    let src_length = element_offset_arg(vm, host, args, 4);
    with_uniform_values(
        vm,
        host,
        arg(args, 2),
        src_offset,
        src_length,
        |vm, host, values: &[f32]| {
            with_uniform_loc(vm, host, this, args, |ctx, loc| {
                apply_uniform_matrix(ctx, loc, transpose, values, shape)
            })
        },
    )
}

macro_rules! uniform_f32_scalar {
    ($name:ident, $count:literal) => {
        fn $name(
            vm: &mut Vm,
            host: &mut dyn HostHooks<Vm>,
            this: Value,
            args: &[Value],
        ) -> Result<Value, JsError> {
            let x = arg_f32(vm, host, args, 1);
            let y = arg_f32(vm, host, args, 2);
            let z = arg_f32(vm, host, args, 3);
            let w = arg_f32(vm, host, args, 4);
            with_uniform_loc(vm, host, this, args, |ctx, loc| {
                apply_uniform_f32(ctx, loc, $count, [x, y, z, w])
            })
        }
    };
}

macro_rules! uniform_i32_scalar {
    ($name:ident, $count:literal) => {
        fn $name(
            vm: &mut Vm,
            host: &mut dyn HostHooks<Vm>,
            this: Value,
            args: &[Value],
        ) -> Result<Value, JsError> {
            let x = arg_i32(vm, host, args, 1);
            let y = arg_i32(vm, host, args, 2);
            let z = arg_i32(vm, host, args, 3);
            let w = arg_i32(vm, host, args, 4);
            with_uniform_loc(vm, host, this, args, |ctx, loc| {
                apply_uniform_i32(ctx, loc, $count, [x, y, z, w])
            })
        }
    };
}

macro_rules! uniform_u32_scalar {
    ($name:ident, $count:literal) => {
        fn $name(
            vm: &mut Vm,
            host: &mut dyn HostHooks<Vm>,
            this: Value,
            args: &[Value],
        ) -> Result<Value, JsError> {
            let x = arg_u32(vm, host, args, 1);
            let y = arg_u32(vm, host, args, 2);
            let z = arg_u32(vm, host, args, 3);
            let w = arg_u32(vm, host, args, 4);
            with_uniform_loc(vm, host, this, args, |ctx, loc| {
                apply_uniform_u32(ctx, loc, $count, [x, y, z, w])
            })
        }
    };
}

macro_rules! uniform_vec {
    ($name:ident, $kind:ident, $count:literal) => {
        fn $name(
            vm: &mut Vm,
            host: &mut dyn HostHooks<Vm>,
            this: Value,
            args: &[Value],
        ) -> Result<Value, JsError> {
            uniform_vec_call(vm, host, this, args, UniformKind::$kind, $count)
        }
    };
}

macro_rules! uniform_matrix {
    ($name:ident, $shape:ident) => {
        fn $name(
            vm: &mut Vm,
            host: &mut dyn HostHooks<Vm>,
            this: Value,
            args: &[Value],
        ) -> Result<Value, JsError> {
            uniform_matrix_call(vm, host, this, args, MatrixShape::$shape)
        }
    };
}

macro_rules! vertex_attrib_scalar {
    ($name:ident, $count:literal) => {
        fn $name(
            vm: &mut Vm,
            host: &mut dyn HostHooks<Vm>,
            this: Value,
            args: &[Value],
        ) -> Result<Value, JsError> {
            let index = arg_u32(vm, host, args, 0);
            let x = arg_f32(vm, host, args, 1);
            let y = if $count >= 2 {
                arg_f32(vm, host, args, 2)
            } else {
                0.0
            };
            let z = if $count >= 3 {
                arg_f32(vm, host, args, 3)
            } else {
                0.0
            };
            let w = if $count >= 4 {
                arg_f32(vm, host, args, 4)
            } else {
                1.0
            };
            vertex_attrib_f_call(vm, host, this, index, [x, y, z, w])
        }
    };
}

macro_rules! vertex_attrib_fv {
    ($name:ident, $count:literal) => {
        fn $name(
            vm: &mut Vm,
            host: &mut dyn HostHooks<Vm>,
            this: Value,
            args: &[Value],
        ) -> Result<Value, JsError> {
            set_vertex_attrib_fv(vm, host, this, args, $count)
        }
    };
}

uniform_f32_scalar!(uniform1f, 1);
uniform_f32_scalar!(uniform2f, 2);
uniform_f32_scalar!(uniform3f, 3);
uniform_f32_scalar!(uniform4f, 4);
uniform_i32_scalar!(uniform1i, 1);
uniform_i32_scalar!(uniform2i, 2);
uniform_i32_scalar!(uniform3i, 3);
uniform_i32_scalar!(uniform4i, 4);
uniform_u32_scalar!(uniform1ui, 1);
uniform_u32_scalar!(uniform2ui, 2);
uniform_u32_scalar!(uniform3ui, 3);
uniform_u32_scalar!(uniform4ui, 4);
uniform_vec!(uniform1fv, Float, 1);
uniform_vec!(uniform2fv, Float, 2);
uniform_vec!(uniform3fv, Float, 3);
uniform_vec!(uniform4fv, Float, 4);
uniform_vec!(uniform1iv, Signed, 1);
uniform_vec!(uniform2iv, Signed, 2);
uniform_vec!(uniform3iv, Signed, 3);
uniform_vec!(uniform4iv, Signed, 4);
uniform_vec!(uniform1uiv, Unsigned, 1);
uniform_vec!(uniform2uiv, Unsigned, 2);
uniform_vec!(uniform3uiv, Unsigned, 3);
uniform_vec!(uniform4uiv, Unsigned, 4);
uniform_matrix!(uniform_matrix2fv, Square2);
uniform_matrix!(uniform_matrix3fv, Square3);
uniform_matrix!(uniform_matrix4fv, Square4);
uniform_matrix!(uniform_matrix_2x3fv, Tall2x3);
uniform_matrix!(uniform_matrix_3x2fv, Wide3x2);
uniform_matrix!(uniform_matrix_2x4fv, Tall2x4);
uniform_matrix!(uniform_matrix_4x2fv, Wide4x2);
uniform_matrix!(uniform_matrix_3x4fv, Tall3x4);
uniform_matrix!(uniform_matrix_4x3fv, Wide4x3);
vertex_attrib_scalar!(vertex_attrib_1f, 1);
vertex_attrib_scalar!(vertex_attrib_2f, 2);
vertex_attrib_scalar!(vertex_attrib_3f, 3);
vertex_attrib_scalar!(vertex_attrib_4f, 4);
vertex_attrib_fv!(vertex_attrib_1fv, 1);
vertex_attrib_fv!(vertex_attrib_2fv, 2);
vertex_attrib_fv!(vertex_attrib_3fv, 3);
vertex_attrib_fv!(vertex_attrib_4fv, 4);

fn vertex_attrib_f_call(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    index: u32,
    values: [f32; 4],
) -> Result<Value, JsError> {
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.vertex_attrib_4f(index, values[0], values[1], values[2], values[3])
    });
    Ok(Value::UNDEFINED)
}

fn set_vertex_attrib_fv(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    count: usize,
) -> Result<Value, JsError> {
    let index = arg_u32(vm, host, args, 0);
    with_uniform_values(vm, host, arg(args, 1), 0, 0, |vm, host, values: &[f32]| {
        let x = values.first().copied().unwrap_or(0.0);
        let y = if count >= 2 {
            values.get(1).copied().unwrap_or(0.0)
        } else {
            0.0
        };
        let z = if count >= 3 {
            values.get(2).copied().unwrap_or(0.0)
        } else {
            0.0
        };
        let w = if count >= 4 {
            values.get(3).copied().unwrap_or(0.0)
        } else {
            1.0
        };
        vertex_attrib_f_call(vm, host, this, index, [x, y, z, w])
    })
}

fn set_vertex_attrib_i4v(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    unsigned: bool,
) -> Result<Value, JsError> {
    let index = arg_u32(vm, host, args, 0);
    if unsigned {
        with_uniform_values(vm, host, arg(args, 1), 0, 0, |vm, host, values: &[u32]| {
            let x = values.first().copied().unwrap_or(0);
            let y = values.get(1).copied().unwrap_or(0);
            let z = values.get(2).copied().unwrap_or(0);
            let w = values.get(3).copied().unwrap_or(0);
            let _ = with_gl(vm, host, this, true, |ctx, _| {
                ctx.vertex_attrib_i4ui(index, x, y, z, w)
            });
        });
    } else {
        with_uniform_values(vm, host, arg(args, 1), 0, 0, |vm, host, values: &[i32]| {
            let x = values.first().copied().unwrap_or(0);
            let y = values.get(1).copied().unwrap_or(0);
            let z = values.get(2).copied().unwrap_or(0);
            let w = values.get(3).copied().unwrap_or(0);
            let _ = with_gl(vm, host, this, true, |ctx, _| {
                ctx.vertex_attrib_i4i(index, x, y, z, w)
            });
        });
    }
    Ok(Value::UNDEFINED)
}

fn create_buffer(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, _)) = ctx_node(vm, host, this) else {
        return Ok(Value::NULL);
    };
    let id = with_gl(vm, host, this, true, |ctx, _| ctx.create_buffer()).unwrap_or(0);
    let handle = wrap_handle(vm, host, "WebGLBuffer", node, id);
    mark_live(vm, host, handle, true);
    Ok(handle)
}

fn delete_buffer(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((_, id)) = handle_id(vm, host, this, args, 0, "WebGLBuffer") else {
        return Ok(Value::UNDEFINED);
    };
    if id != 0 {
        let _ = with_gl(vm, host, this, true, |ctx, _| ctx.delete_buffer(id));
        mark_live(vm, host, arg(args, 0), false);
    }
    Ok(Value::UNDEFINED)
}

fn bind_buffer(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if let Some((_, id)) = handle_id(vm, host, this, args, 1, "WebGLBuffer") {
        let target = arg_u32(vm, host, args, 0);
        let _ = with_gl(vm, host, this, true, |ctx, _| ctx.bind_buffer(target, id));
    }
    Ok(Value::UNDEFINED)
}

fn is_buffer(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = arg(args, 0);
    let live = is_live(vm, host, target);
    let valid = live
        && matches!(
            handle_id(vm, host, this, args, 0, "WebGLBuffer"),
            Some((_, id)) if id != 0
        );
    Ok(bool_value(valid))
}

fn buffer_data(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = arg_u32(vm, host, args, 0);
    let data_arg = arg(args, 1);
    if data_arg.is_number() || data_arg.is_nullish() {
        let size = if data_arg.is_number() {
            arg_u32(vm, host, args, 1) as usize
        } else {
            0
        };
        let _ = with_gl(vm, host, this, true, |ctx, _| {
            ctx.buffer_data_zeroed(target, size)
        });
        return Ok(Value::UNDEFINED);
    }
    let src_offset = element_offset_arg(vm, host, args, 3);
    let src_length = element_offset_arg(vm, host, args, 4);
    let Some((node, is2)) = ctx_node(vm, host, this) else {
        return Ok(Value::UNDEFINED);
    };
    let written = with_buffer_bytes(vm, host, data_arg, src_offset, src_length, |bytes| {
        let _ = with_gl_by_node(node, is2, true, |ctx, _| ctx.buffer_data(target, bytes));
    });
    if !written {
        let _ = with_gl_by_node(node, is2, true, |ctx, _| ctx.buffer_data(target, &[]));
    }
    Ok(Value::UNDEFINED)
}

fn buffer_sub_data(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = arg_u32(vm, host, args, 0);
    let offset = byte_offset_arg(vm, host, args, 1);
    let src_offset = element_offset_arg(vm, host, args, 3);
    let src_length = element_offset_arg(vm, host, args, 4);
    let data_arg = arg(args, 2);
    let Some((node, is2)) = ctx_node(vm, host, this) else {
        return Ok(Value::UNDEFINED);
    };
    let _ = with_buffer_bytes(vm, host, data_arg, src_offset, src_length, |bytes| {
        let _ = with_gl_by_node(node, is2, true, |ctx, _| {
            ctx.buffer_sub_data(target, offset, bytes)
        });
    });
    Ok(Value::UNDEFINED)
}

fn get_buffer_parameter(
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
        ctx.get_buffer_parameter(target, pname)
    }) else {
        return Ok(Value::NULL);
    };
    Ok(param_to_js(vm, host, node, param))
}

fn enable_vertex_attrib_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let index = arg_u32(vm, host, args, 0);
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.enable_vertex_attrib_array(index)
    });
    Ok(Value::UNDEFINED)
}

fn disable_vertex_attrib_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let index = arg_u32(vm, host, args, 0);
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.disable_vertex_attrib_array(index)
    });
    Ok(Value::UNDEFINED)
}

fn vertex_attrib_pointer(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let index = arg_u32(vm, host, args, 0);
    let size = arg_i32(vm, host, args, 1);
    let ty = arg_u32(vm, host, args, 2);
    let normalized = arg_bool(vm, host, args, 3);
    let stride = arg_i32(vm, host, args, 4);
    let offset = arg_u32(vm, host, args, 5) as usize;
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.vertex_attrib_pointer(index, size, ty, normalized, stride, offset)
    });
    Ok(Value::UNDEFINED)
}

fn get_vertex_attrib(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, _)) = ctx_node(vm, host, this) else {
        return Ok(Value::NULL);
    };
    let index = arg_u32(vm, host, args, 0);
    let pname = arg_u32(vm, host, args, 1);
    let Some(Some(param)) = with_gl(vm, host, this, false, |ctx, _| {
        ctx.get_vertex_attrib(index, pname)
    }) else {
        return Ok(Value::NULL);
    };
    if pname == constants::VERTEX_ATTRIB_ARRAY_BUFFER_BINDING {
        let id = match &param {
            ParameterValue::Int(value) if *value > 0 => *value as u32,
            _ => 0,
        };
        return Ok(wrap_handle(vm, host, "WebGLBuffer", node, id));
    }
    Ok(param_to_js(vm, host, node, param))
}

fn get_vertex_attrib_offset(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let index = arg_u32(vm, host, args, 0);
    let pname = arg_u32(vm, host, args, 1);
    let offset = with_gl(vm, host, this, false, |ctx, _| {
        ctx.get_vertex_attrib_offset(index, pname)
    })
    .unwrap_or(0);
    Ok(Value::from_u32(offset))
}

fn create_shader(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, _)) = ctx_node(vm, host, this) else {
        return Ok(Value::NULL);
    };
    let stage = arg_u32(vm, host, args, 0);
    let id = with_gl(vm, host, this, true, |ctx, _| ctx.create_shader(stage)).unwrap_or(0);
    let handle = wrap_handle(vm, host, "WebGLShader", node, id);
    mark_live(vm, host, handle, true);
    Ok(handle)
}

fn delete_shader(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((_, id)) = handle_id(vm, host, this, args, 0, "WebGLShader") else {
        return Ok(Value::UNDEFINED);
    };
    if id != 0 {
        let _ = with_gl(vm, host, this, true, |ctx, _| ctx.delete_shader(id));
        mark_live(vm, host, arg(args, 0), false);
    }
    Ok(Value::UNDEFINED)
}

fn shader_source(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if let Some((_, id)) = handle_id(vm, host, this, args, 0, "WebGLShader") {
        let source = arg_str(vm, host, args, 1);
        let _ = with_gl(vm, host, this, true, |ctx, _| {
            ctx.shader_source(id, &source)
        });
    }
    Ok(Value::UNDEFINED)
}

fn compile_shader(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if let Some((_, id)) = handle_id(vm, host, this, args, 0, "WebGLShader") {
        let _ = with_gl(vm, host, this, true, |ctx, _| {
            let _ = ctx.compile_shader(id);
        });
    }
    Ok(Value::UNDEFINED)
}

fn is_shader(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = arg(args, 0);
    let live = is_live(vm, host, target);
    let Some((_, id)) = handle_id(vm, host, this, args, 0, "WebGLShader") else {
        return Ok(Value::FALSE);
    };
    let valid = live
        && id != 0
        && with_gl(vm, host, this, false, |ctx, _| {
            ctx.get_shader_parameter(id, constants::DELETE_STATUS)
                .is_some()
        })
        .unwrap_or(false);
    Ok(bool_value(valid))
}

fn get_shader_parameter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((_, id)) = handle_id(vm, host, this, args, 0, "WebGLShader") else {
        return Ok(Value::NULL);
    };
    let pname = arg_u32(vm, host, args, 1);
    let Some(value) = with_gl(vm, host, this, false, |ctx, _| {
        ctx.get_shader_parameter(id, pname)
    })
    .flatten() else {
        return Ok(Value::NULL);
    };
    if pname == constants::COMPILE_STATUS || pname == constants::DELETE_STATUS {
        return Ok(bool_value(value != 0));
    }
    Ok(Value::from_i32(value))
}

fn get_shader_info_log(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((_, id)) = handle_id(vm, host, this, args, 0, "WebGLShader") else {
        return Ok(intern_js_str(vm, ""));
    };
    let log = with_gl(vm, host, this, false, |ctx, _| {
        ctx.get_shader_info_log(id).to_string()
    })
    .unwrap_or_default();
    Ok(intern_js_str(vm, &log))
}

fn get_shader_source(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((_, id)) = handle_id(vm, host, this, args, 0, "WebGLShader") else {
        return Ok(Value::NULL);
    };
    let source = with_gl(vm, host, this, false, |ctx, _| ctx.get_shader_source(id)).flatten();
    match source {
        Some(source) => Ok(intern_js_str(vm, &source)),
        None => Ok(Value::NULL),
    }
}

fn create_program(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, _)) = ctx_node(vm, host, this) else {
        return Ok(Value::NULL);
    };
    let id = with_gl(vm, host, this, true, |ctx, _| ctx.create_program()).unwrap_or(0);
    if id != 0 {
        clear_tracked_program(node, id);
    }
    let handle = wrap_handle(vm, host, "WebGLProgram", node, id);
    mark_live(vm, host, handle, true);
    Ok(handle)
}

fn delete_program(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, id)) = handle_id(vm, host, this, args, 0, "WebGLProgram") else {
        return Ok(Value::UNDEFINED);
    };
    if id != 0 {
        let _ = with_gl(vm, host, this, true, |ctx, _| ctx.delete_program(id));
        clear_tracked_program(node, id);
        mark_live(vm, host, arg(args, 0), false);
    }
    Ok(Value::UNDEFINED)
}

fn attach_shader(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, program)) = handle_id(vm, host, this, args, 0, "WebGLProgram") else {
        return Ok(Value::UNDEFINED);
    };
    let Some((_, shader)) = handle_id(vm, host, this, args, 1, "WebGLShader") else {
        return Ok(Value::UNDEFINED);
    };
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.attach_shader(program, shader)
    });
    if program != 0 && shader != 0 {
        track_attach(node, program, shader);
    }
    Ok(Value::UNDEFINED)
}

fn detach_shader(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, program)) = handle_id(vm, host, this, args, 0, "WebGLProgram") else {
        return Ok(Value::UNDEFINED);
    };
    let Some((_, shader)) = handle_id(vm, host, this, args, 1, "WebGLShader") else {
        return Ok(Value::UNDEFINED);
    };
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.detach_shader(program, shader)
    });
    if program != 0 && shader != 0 {
        untrack_attach(node, program, shader);
    }
    Ok(Value::UNDEFINED)
}

fn link_program(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if let Some((_, id)) = handle_id(vm, host, this, args, 0, "WebGLProgram") {
        let _ = with_gl(vm, host, this, true, |ctx, _| {
            let _ = ctx.link_program(id);
            on_program_linked(ctx, id);
        });
    }
    Ok(Value::UNDEFINED)
}

fn use_program(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if let Some((_, id)) = handle_id(vm, host, this, args, 0, "WebGLProgram") {
        let _ = with_gl(vm, host, this, true, |ctx, _| ctx.use_program(id));
    }
    Ok(Value::UNDEFINED)
}

fn validate_program(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if let Some((_, id)) = handle_id(vm, host, this, args, 0, "WebGLProgram") {
        let _ = with_gl(vm, host, this, false, |ctx, _| {
            let _ = ctx.get_program_linked(id);
        });
    }
    Ok(Value::UNDEFINED)
}

fn is_program(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = arg(args, 0);
    let live = is_live(vm, host, target);
    let Some((_, id)) = handle_id(vm, host, this, args, 0, "WebGLProgram") else {
        return Ok(Value::FALSE);
    };
    let valid = live
        && id != 0
        && with_gl(vm, host, this, false, |ctx, _| {
            ctx.get_program_parameter(id, constants::DELETE_STATUS)
                .is_some()
        })
        .unwrap_or(false);
    Ok(bool_value(valid))
}

fn get_program_parameter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((_, id)) = handle_id(vm, host, this, args, 0, "WebGLProgram") else {
        return Ok(Value::NULL);
    };
    let pname = arg_u32(vm, host, args, 1);
    let Some(value) = with_gl(vm, host, this, false, |ctx, _| {
        ctx.get_program_parameter(id, pname)
    })
    .flatten() else {
        return Ok(Value::NULL);
    };
    match pname {
        constants::LINK_STATUS | constants::VALIDATE_STATUS | constants::DELETE_STATUS => {
            Ok(bool_value(value != 0))
        }
        _ => Ok(Value::from_i32(value)),
    }
}

fn get_program_info_log(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((_, id)) = handle_id(vm, host, this, args, 0, "WebGLProgram") else {
        return Ok(intern_js_str(vm, ""));
    };
    let log = with_gl(vm, host, this, false, |ctx, _| {
        ctx.get_program_info_log(id).to_string()
    })
    .unwrap_or_default();
    Ok(intern_js_str(vm, &log))
}

fn get_attached_shaders(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, program)) = handle_id(vm, host, this, args, 0, "WebGLProgram") else {
        return Ok(Value::NULL);
    };
    let ids = tracked_shaders(node, program);
    let mut items = Vec::with_capacity(ids.len());
    for id in ids {
        items.push(wrap_handle(vm, host, "WebGLShader", node, id));
    }
    Ok(make_js_array(vm, host, &items, None))
}

fn bind_attrib_location(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if let Some((_, id)) = handle_id(vm, host, this, args, 0, "WebGLProgram") {
        let index = arg_u32(vm, host, args, 1);
        let name = arg_str(vm, host, args, 2);
        let _ = with_gl(vm, host, this, true, |ctx, _| {
            ctx.bind_attrib_location(id, index, &name)
        });
    }
    Ok(Value::UNDEFINED)
}

fn get_attrib_location(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((_, id)) = handle_id(vm, host, this, args, 0, "WebGLProgram") else {
        return Ok(Value::from_i32(-1));
    };
    let name = arg_str(vm, host, args, 1);
    let location = with_gl(vm, host, this, false, |ctx, _| {
        ctx.get_attrib_location(id, &name)
    })
    .unwrap_or(-1);
    Ok(Value::from_i32(location))
}

fn get_active_info(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    uniforms: bool,
) -> Result<Value, JsError> {
    let Some((_, id)) = handle_id(vm, host, this, args, 0, "WebGLProgram") else {
        return Ok(Value::NULL);
    };
    let index = arg_u32(vm, host, args, 1) as usize;
    let info = with_gl(vm, host, this, false, |ctx, _| {
        if uniforms {
            ctx.active_uniforms(id).into_iter().nth(index)
        } else {
            ctx.get_active_attribs(id).into_iter().nth(index)
        }
    })
    .flatten();
    match info {
        Some((name, size, ty)) => Ok(make_active_info(vm, host, &name, size as i32, ty)),
        None => Ok(Value::NULL),
    }
}

fn get_active_attrib(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    get_active_info(vm, host, this, args, false)
}

fn get_active_uniform(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    get_active_info(vm, host, this, args, true)
}

fn get_uniform_location(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, program)) = handle_id(vm, host, this, args, 0, "WebGLProgram") else {
        return Ok(Value::NULL);
    };
    let name = arg_str(vm, host, args, 1);
    let location = with_gl(vm, host, this, false, |ctx, _| {
        ctx.get_uniform_location(program, &name)
    })
    .unwrap_or(-1);
    Ok(wrap_uniform_loc(vm, host, node, program, location))
}

fn get_uniform(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, program)) = handle_id(vm, host, this, args, 0, "WebGLProgram") else {
        return Ok(Value::NULL);
    };
    let Some((prog_id, location)) = unwrap_uniform_loc(vm, host, arg(args, 1), node) else {
        return Ok(Value::NULL);
    };
    if prog_id != program {
        return Ok(Value::NULL);
    }
    let param = with_gl(vm, host, this, false, |ctx, _| {
        ctx.get_uniform(program, location)
    })
    .flatten();
    match param {
        Some(param) => Ok(param_to_js(vm, host, node, param)),
        None => Ok(Value::NULL),
    }
}

fn create_vertex_array(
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

fn delete_vertex_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((_, id)) = handle_id(vm, host, this, args, 0, "WebGLVertexArrayObject") else {
        return Ok(Value::UNDEFINED);
    };
    if id != 0 {
        let _ = with_gl(vm, host, this, true, |ctx, _| ctx.delete_vertex_array(id));
        mark_live(vm, host, arg(args, 0), false);
    }
    Ok(Value::UNDEFINED)
}

fn bind_vertex_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if let Some((_, id)) = handle_id(vm, host, this, args, 0, "WebGLVertexArrayObject") {
        let _ = with_gl(vm, host, this, true, |ctx, _| ctx.bind_vertex_array(id));
    }
    Ok(Value::UNDEFINED)
}

fn is_vertex_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = arg(args, 0);
    let live = is_live(vm, host, target);
    let valid = live
        && matches!(
            handle_id(vm, host, this, args, 0, "WebGLVertexArrayObject"),
            Some((_, id)) if id != 0
        );
    Ok(bool_value(valid))
}

fn bind_buffer_base(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if let Some((_, id)) = handle_id(vm, host, this, args, 2, "WebGLBuffer") {
        let target = arg_u32(vm, host, args, 0);
        let index = arg_u32(vm, host, args, 1);
        let _ = with_gl(vm, host, this, true, |ctx, _| {
            ctx.bind_buffer_base(target, index, id)
        });
    }
    Ok(Value::UNDEFINED)
}

fn bind_buffer_range(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if let Some((_, id)) = handle_id(vm, host, this, args, 2, "WebGLBuffer") {
        let target = arg_u32(vm, host, args, 0);
        let index = arg_u32(vm, host, args, 1);
        let offset = byte_offset_arg(vm, host, args, 3);
        let size = byte_offset_arg(vm, host, args, 4);
        let _ = with_gl(vm, host, this, true, |ctx, _| {
            ctx.bind_buffer_range(target, index, id, offset, size)
        });
    }
    Ok(Value::UNDEFINED)
}

fn copy_buffer_sub_data(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let read_target = arg_u32(vm, host, args, 0);
    let write_target = arg_u32(vm, host, args, 1);
    let read_offset = byte_offset_arg(vm, host, args, 2);
    let write_offset = byte_offset_arg(vm, host, args, 3);
    let size = byte_offset_arg(vm, host, args, 4);
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.copy_buffer_sub_data(read_target, write_target, read_offset, write_offset, size)
    });
    Ok(Value::UNDEFINED)
}

fn get_buffer_sub_data(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = arg_u32(vm, host, args, 0);
    let src_offset = byte_offset_arg(vm, host, args, 1);
    let dst = arg(args, 2);
    let dst_offset = element_offset_arg(vm, host, args, 3);
    let length = element_offset_arg(vm, host, args, 4);
    let Some(target_bytes) = read_buffer_bytes(vm, host, dst, dst_offset, length) else {
        return Ok(Value::UNDEFINED);
    };
    let mut out = vec![0u8; target_bytes.len()];
    let present = with_gl(vm, host, this, false, |ctx, _| {
        ctx.get_buffer_sub_data(target, src_offset, &mut out)
    });
    if present.is_none() {
        return Ok(Value::UNDEFINED);
    }
    let _ = write_buffer_bytes(vm, host, dst, dst_offset, &out);
    Ok(Value::UNDEFINED)
}

fn vertex_attrib_i_pointer(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let index = arg_u32(vm, host, args, 0);
    let size = arg_i32(vm, host, args, 1);
    let ty = arg_u32(vm, host, args, 2);
    let stride = arg_i32(vm, host, args, 3);
    let offset = arg_u32(vm, host, args, 4) as usize;
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.vertex_attrib_i_pointer(index, size, ty, stride, offset)
    });
    Ok(Value::UNDEFINED)
}

fn vertex_attrib_divisor(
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

fn vertex_attrib_i4i(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let index = arg_u32(vm, host, args, 0);
    let x = arg_i32(vm, host, args, 1);
    let y = arg_i32(vm, host, args, 2);
    let z = arg_i32(vm, host, args, 3);
    let w = arg_i32(vm, host, args, 4);
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.vertex_attrib_i4i(index, x, y, z, w)
    });
    Ok(Value::UNDEFINED)
}

fn vertex_attrib_i4ui(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let index = arg_u32(vm, host, args, 0);
    let x = arg_u32(vm, host, args, 1);
    let y = arg_u32(vm, host, args, 2);
    let z = arg_u32(vm, host, args, 3);
    let w = arg_u32(vm, host, args, 4);
    let _ = with_gl(vm, host, this, true, |ctx, _| {
        ctx.vertex_attrib_i4ui(index, x, y, z, w)
    });
    Ok(Value::UNDEFINED)
}

fn vertex_attrib_i4iv(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    set_vertex_attrib_i4v(vm, host, this, args, false)
}

fn vertex_attrib_i4uiv(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    set_vertex_attrib_i4v(vm, host, this, args, true)
}

fn get_uniform_block_index(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((_, program)) = handle_id(vm, host, this, args, 0, "WebGLProgram") else {
        return Ok(Value::from_u32(constants::INVALID_INDEX));
    };
    let name = arg_str(vm, host, args, 1);
    let index = with_gl(vm, host, this, false, |ctx, _| {
        ctx.get_uniform_block_index(program, &name)
    })
    .unwrap_or(constants::INVALID_INDEX);
    Ok(Value::from_u32(index))
}

fn uniform_block_binding(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if let Some((_, program)) = handle_id(vm, host, this, args, 0, "WebGLProgram") {
        let block_index = arg_u32(vm, host, args, 1);
        let binding = arg_u32(vm, host, args, 2);
        let _ = with_gl(vm, host, this, true, |ctx, _| {
            ctx.uniform_block_binding(program, block_index, binding)
        });
    }
    Ok(Value::UNDEFINED)
}

fn get_active_uniform_block_parameter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((node, program)) = handle_id(vm, host, this, args, 0, "WebGLProgram") else {
        return Ok(Value::NULL);
    };
    let block_index = arg_u32(vm, host, args, 1);
    let pname = arg_u32(vm, host, args, 2);
    let param = with_gl(vm, host, this, false, |ctx, _| {
        ctx.get_active_uniform_block_parameter(program, block_index, pname)
    })
    .flatten();
    match param {
        Some(param) => Ok(param_to_js(vm, host, node, param)),
        None => Ok(Value::NULL),
    }
}

fn get_active_uniform_block_name(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((_, program)) = handle_id(vm, host, this, args, 0, "WebGLProgram") else {
        return Ok(Value::NULL);
    };
    let block_index = arg_u32(vm, host, args, 1);
    let name = with_gl(vm, host, this, false, |ctx, _| {
        ctx.get_active_uniform_block_name(program, block_index)
    })
    .flatten();
    match name {
        Some(name) => Ok(intern_js_str(vm, &name)),
        None => Ok(Value::NULL),
    }
}

fn get_uniform_indices(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((_, program)) = handle_id(vm, host, this, args, 0, "WebGLProgram") else {
        return Ok(Value::NULL);
    };
    let names = read_string_list(vm, host, arg(args, 1));
    let indices = with_gl(vm, host, this, false, |ctx, _| {
        ctx.get_uniform_indices(program, &names)
    })
    .flatten();
    let Some(indices) = indices else {
        return Ok(Value::NULL);
    };
    let items: Vec<Value> = indices
        .iter()
        .map(|&index| Value::from_u32(index))
        .collect();
    Ok(make_js_array(vm, host, &items, None))
}

fn get_active_uniforms(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((_, program)) = handle_id(vm, host, this, args, 0, "WebGLProgram") else {
        return Ok(Value::NULL);
    };
    let indices = read_u32_list(vm, host, arg(args, 1), 0, 0);
    let pname = arg_u32(vm, host, args, 2);
    let values = with_gl(vm, host, this, false, |ctx, _| {
        ctx.get_active_uniforms(program, &indices, pname)
    })
    .flatten();
    let Some(values) = values else {
        return Ok(Value::NULL);
    };
    let items: Vec<Value> = values.iter().map(|&value| Value::from_i32(value)).collect();
    Ok(make_js_array(vm, host, &items, None))
}

fn get_frag_data_location(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some((_, program)) = handle_id(vm, host, this, args, 0, "WebGLProgram") else {
        return Ok(Value::from_i32(-1));
    };
    let name = arg_str(vm, host, args, 1);
    let location = with_gl(vm, host, this, false, |ctx, _| {
        ctx.get_frag_data_location(program, &name)
    })
    .unwrap_or(-1);
    Ok(Value::from_i32(location))
}

const GL1_METHODS: &[(&str, NativeFnPtr)] = &[
    ("createBuffer", create_buffer),
    ("deleteBuffer", delete_buffer),
    ("bindBuffer", bind_buffer),
    ("isBuffer", is_buffer),
    ("bufferData", buffer_data),
    ("bufferSubData", buffer_sub_data),
    ("getBufferParameter", get_buffer_parameter),
    ("enableVertexAttribArray", enable_vertex_attrib_array),
    ("disableVertexAttribArray", disable_vertex_attrib_array),
    ("vertexAttribPointer", vertex_attrib_pointer),
    ("vertexAttrib1f", vertex_attrib_1f),
    ("vertexAttrib2f", vertex_attrib_2f),
    ("vertexAttrib3f", vertex_attrib_3f),
    ("vertexAttrib4f", vertex_attrib_4f),
    ("vertexAttrib1fv", vertex_attrib_1fv),
    ("vertexAttrib2fv", vertex_attrib_2fv),
    ("vertexAttrib3fv", vertex_attrib_3fv),
    ("vertexAttrib4fv", vertex_attrib_4fv),
    ("getVertexAttrib", get_vertex_attrib),
    ("getVertexAttribOffset", get_vertex_attrib_offset),
    ("createShader", create_shader),
    ("deleteShader", delete_shader),
    ("shaderSource", shader_source),
    ("compileShader", compile_shader),
    ("isShader", is_shader),
    ("getShaderParameter", get_shader_parameter),
    ("getShaderInfoLog", get_shader_info_log),
    ("getShaderSource", get_shader_source),
    ("createProgram", create_program),
    ("deleteProgram", delete_program),
    ("attachShader", attach_shader),
    ("detachShader", detach_shader),
    ("linkProgram", link_program),
    ("useProgram", use_program),
    ("validateProgram", validate_program),
    ("isProgram", is_program),
    ("getProgramParameter", get_program_parameter),
    ("getProgramInfoLog", get_program_info_log),
    ("getAttachedShaders", get_attached_shaders),
    ("bindAttribLocation", bind_attrib_location),
    ("getAttribLocation", get_attrib_location),
    ("getActiveAttrib", get_active_attrib),
    ("getUniformLocation", get_uniform_location),
    ("getActiveUniform", get_active_uniform),
    ("getUniform", get_uniform),
    ("uniform1f", uniform1f),
    ("uniform2f", uniform2f),
    ("uniform3f", uniform3f),
    ("uniform4f", uniform4f),
    ("uniform1i", uniform1i),
    ("uniform2i", uniform2i),
    ("uniform3i", uniform3i),
    ("uniform4i", uniform4i),
    ("uniform1fv", uniform1fv),
    ("uniform2fv", uniform2fv),
    ("uniform3fv", uniform3fv),
    ("uniform4fv", uniform4fv),
    ("uniform1iv", uniform1iv),
    ("uniform2iv", uniform2iv),
    ("uniform3iv", uniform3iv),
    ("uniform4iv", uniform4iv),
    ("uniformMatrix2fv", uniform_matrix2fv),
    ("uniformMatrix3fv", uniform_matrix3fv),
    ("uniformMatrix4fv", uniform_matrix4fv),
];

const GL2_METHODS: &[(&str, NativeFnPtr)] = &[
    ("createVertexArray", create_vertex_array),
    ("deleteVertexArray", delete_vertex_array),
    ("bindVertexArray", bind_vertex_array),
    ("isVertexArray", is_vertex_array),
    ("bindBufferBase", bind_buffer_base),
    ("bindBufferRange", bind_buffer_range),
    ("copyBufferSubData", copy_buffer_sub_data),
    ("getBufferSubData", get_buffer_sub_data),
    ("vertexAttribIPointer", vertex_attrib_i_pointer),
    ("vertexAttribDivisor", vertex_attrib_divisor),
    ("vertexAttribI4i", vertex_attrib_i4i),
    ("vertexAttribI4ui", vertex_attrib_i4ui),
    ("vertexAttribI4iv", vertex_attrib_i4iv),
    ("vertexAttribI4uiv", vertex_attrib_i4uiv),
    ("uniform1ui", uniform1ui),
    ("uniform2ui", uniform2ui),
    ("uniform3ui", uniform3ui),
    ("uniform4ui", uniform4ui),
    ("uniform1uiv", uniform1uiv),
    ("uniform2uiv", uniform2uiv),
    ("uniform3uiv", uniform3uiv),
    ("uniform4uiv", uniform4uiv),
    ("uniformMatrix2x3fv", uniform_matrix_2x3fv),
    ("uniformMatrix3x2fv", uniform_matrix_3x2fv),
    ("uniformMatrix2x4fv", uniform_matrix_2x4fv),
    ("uniformMatrix4x2fv", uniform_matrix_4x2fv),
    ("uniformMatrix3x4fv", uniform_matrix_3x4fv),
    ("uniformMatrix4x3fv", uniform_matrix_4x3fv),
    ("getUniformBlockIndex", get_uniform_block_index),
    ("uniformBlockBinding", uniform_block_binding),
    (
        "getActiveUniformBlockParameter",
        get_active_uniform_block_parameter,
    ),
    ("getActiveUniformBlockName", get_active_uniform_block_name),
    ("getUniformIndices", get_uniform_indices),
    ("getActiveUniforms", get_active_uniforms),
    ("getFragDataLocation", get_frag_data_location),
];

fn install_methods(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    proto: ObjectId,
    methods: &[(&str, NativeFnPtr)],
) {
    for &(name, function) in methods {
        install_fn(vm, host, proto, name, function);
    }
}

pub(super) fn install_buffers_shaders(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    gl1_proto: ObjectId,
    gl2_proto: ObjectId,
) {
    install_methods(vm, host, gl1_proto, GL1_METHODS);
    install_methods(vm, host, gl2_proto, GL2_METHODS);
}
