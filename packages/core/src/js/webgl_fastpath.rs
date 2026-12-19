// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Whitelisted Boa WebGL calls run against the shared `GlContext` inside the wasm.
//! V8's queued command bytes flush once per V8 epoch, and anything the fast path
//! cannot reproduce falls back to the generic bridge.

use std::cell::{Cell, RefCell};
use std::panic;
use std::rc::Weak;

use rustc_hash::FxHashMap;

use boa_engine::{
    builtins::typed_array::TypedArrayKind,
    js_string,
    native_function::NativeFunction,
    object::{
        builtins::{JsArray, JsArrayBuffer, JsTypedArray},
        FunctionObjectBuilder, JsObject, WeakJsObject,
    },
    Context, JsValue as BoaValue,
};
use js_sys::Function;
use wasm_bindgen::JsCast;
use wasm_bindgen::JsValue;

use crate::js::boa_bridge::{boa_to_v8, bridged_v8_handle, get_v8, v8_to_boa, with_v8, with_v8_quiet};
use crate::paint::webgl::WebGlRegistry;
use kitesurf_webgl::gl::{constants, GlContext};

const OP_ENABLE: u8 = 0;
const OP_DISABLE: u8 = 1;
const OP_VIEWPORT: u8 = 2;
const OP_SCISSOR: u8 = 3;
const OP_COLOR_MASK: u8 = 4;
const OP_DEPTH_MASK: u8 = 5;
const OP_DEPTH_FUNC: u8 = 6;
const OP_BLEND_FUNC: u8 = 7;
const OP_BLEND_FUNC_SEPARATE: u8 = 8;
const OP_BLEND_EQUATION: u8 = 9;
const OP_BLEND_EQUATION_SEPARATE: u8 = 10;
const OP_CULL_FACE: u8 = 11;
const OP_FRONT_FACE: u8 = 12;
const OP_CLEAR: u8 = 13;
const OP_DRAW_ARRAYS: u8 = 14;
const OP_DRAW_ELEMENTS: u8 = 15;
const OP_DRAW_ARRAYS_INSTANCED: u8 = 16;
const OP_DRAW_ELEMENTS_INSTANCED: u8 = 17;
const OP_UNIFORM1F: u8 = 18;
const OP_UNIFORM2F: u8 = 19;
const OP_UNIFORM3F: u8 = 20;
const OP_UNIFORM4F: u8 = 21;
const OP_UNIFORM1I: u8 = 22;
const OP_UNIFORM2I: u8 = 23;
const OP_UNIFORM3I: u8 = 24;
const OP_UNIFORM4I: u8 = 25;
const OP_UNIFORM1UI: u8 = 26;
const OP_UNIFORM2UI: u8 = 27;
const OP_UNIFORM3UI: u8 = 28;
const OP_UNIFORM4UI: u8 = 29;
const OP_UNIFORM1FV: u8 = 30;
const OP_UNIFORM2FV: u8 = 31;
const OP_UNIFORM3FV: u8 = 32;
const OP_UNIFORM4FV: u8 = 33;
const OP_UNIFORM1IV: u8 = 34;
const OP_UNIFORM2IV: u8 = 35;
const OP_UNIFORM3IV: u8 = 36;
const OP_UNIFORM4IV: u8 = 37;
const OP_UNIFORM1UIV: u8 = 38;
const OP_UNIFORM2UIV: u8 = 39;
const OP_UNIFORM3UIV: u8 = 40;
const OP_UNIFORM4UIV: u8 = 41;
const OP_UNIFORM_MATRIX2FV: u8 = 42;
const OP_UNIFORM_MATRIX3FV: u8 = 43;
const OP_UNIFORM_MATRIX4FV: u8 = 44;
const OP_USE_PROGRAM: u8 = 45;
const OP_ACTIVE_TEXTURE: u8 = 46;
const OP_BIND_BUFFER: u8 = 47;
const OP_BIND_TEXTURE: u8 = 48;
const OP_BUFFER_SUB_DATA: u8 = 49;
const OP_BIND_VERTEX_ARRAY: u8 = 50;
const OP_ENABLE_VERTEX_ATTRIB_ARRAY: u8 = 51;
const OP_DISABLE_VERTEX_ATTRIB_ARRAY: u8 = 52;
const OP_VERTEX_ATTRIB_POINTER: u8 = 53;
const OP_VERTEX_ATTRIB_DIVISOR: u8 = 54;
const OP_VERTEX_ATTRIB_I_POINTER: u8 = 55;
const OP_COUNT: usize = 56;
// `Brand.shadowed` packs one bit per op.
const _: () = assert!(OP_COUNT <= 64);

// Indexed by op code; `op_for_key` below must keep the same order.
const OP_NAMES: [&str; OP_COUNT] = [
    "enable",
    "disable",
    "viewport",
    "scissor",
    "colorMask",
    "depthMask",
    "depthFunc",
    "blendFunc",
    "blendFuncSeparate",
    "blendEquation",
    "blendEquationSeparate",
    "cullFace",
    "frontFace",
    "clear",
    "drawArrays",
    "drawElements",
    "drawArraysInstanced",
    "drawElementsInstanced",
    "uniform1f",
    "uniform2f",
    "uniform3f",
    "uniform4f",
    "uniform1i",
    "uniform2i",
    "uniform3i",
    "uniform4i",
    "uniform1ui",
    "uniform2ui",
    "uniform3ui",
    "uniform4ui",
    "uniform1fv",
    "uniform2fv",
    "uniform3fv",
    "uniform4fv",
    "uniform1iv",
    "uniform2iv",
    "uniform3iv",
    "uniform4iv",
    "uniform1uiv",
    "uniform2uiv",
    "uniform3uiv",
    "uniform4uiv",
    "uniformMatrix2fv",
    "uniformMatrix3fv",
    "uniformMatrix4fv",
    "useProgram",
    "activeTexture",
    "bindBuffer",
    "bindTexture",
    "bufferSubData",
    "bindVertexArray",
    "enableVertexAttribArray",
    "disableVertexAttribArray",
    "vertexAttribPointer",
    "vertexAttribDivisor",
    "vertexAttribIPointer",
];

fn op_for_key(key: &str) -> Option<u8> {
    Some(match key {
        "enable" => OP_ENABLE,
        "disable" => OP_DISABLE,
        "viewport" => OP_VIEWPORT,
        "scissor" => OP_SCISSOR,
        "colorMask" => OP_COLOR_MASK,
        "depthMask" => OP_DEPTH_MASK,
        "depthFunc" => OP_DEPTH_FUNC,
        "blendFunc" => OP_BLEND_FUNC,
        "blendFuncSeparate" => OP_BLEND_FUNC_SEPARATE,
        "blendEquation" => OP_BLEND_EQUATION,
        "blendEquationSeparate" => OP_BLEND_EQUATION_SEPARATE,
        "cullFace" => OP_CULL_FACE,
        "frontFace" => OP_FRONT_FACE,
        "clear" => OP_CLEAR,
        "drawArrays" => OP_DRAW_ARRAYS,
        "drawElements" => OP_DRAW_ELEMENTS,
        "drawArraysInstanced" => OP_DRAW_ARRAYS_INSTANCED,
        "drawElementsInstanced" => OP_DRAW_ELEMENTS_INSTANCED,
        "uniform1f" => OP_UNIFORM1F,
        "uniform2f" => OP_UNIFORM2F,
        "uniform3f" => OP_UNIFORM3F,
        "uniform4f" => OP_UNIFORM4F,
        "uniform1i" => OP_UNIFORM1I,
        "uniform2i" => OP_UNIFORM2I,
        "uniform3i" => OP_UNIFORM3I,
        "uniform4i" => OP_UNIFORM4I,
        "uniform1ui" => OP_UNIFORM1UI,
        "uniform2ui" => OP_UNIFORM2UI,
        "uniform3ui" => OP_UNIFORM3UI,
        "uniform4ui" => OP_UNIFORM4UI,
        "uniform1fv" => OP_UNIFORM1FV,
        "uniform2fv" => OP_UNIFORM2FV,
        "uniform3fv" => OP_UNIFORM3FV,
        "uniform4fv" => OP_UNIFORM4FV,
        "uniform1iv" => OP_UNIFORM1IV,
        "uniform2iv" => OP_UNIFORM2IV,
        "uniform3iv" => OP_UNIFORM3IV,
        "uniform4iv" => OP_UNIFORM4IV,
        "uniform1uiv" => OP_UNIFORM1UIV,
        "uniform2uiv" => OP_UNIFORM2UIV,
        "uniform3uiv" => OP_UNIFORM3UIV,
        "uniform4uiv" => OP_UNIFORM4UIV,
        "uniformMatrix2fv" => OP_UNIFORM_MATRIX2FV,
        "uniformMatrix3fv" => OP_UNIFORM_MATRIX3FV,
        "uniformMatrix4fv" => OP_UNIFORM_MATRIX4FV,
        "useProgram" => OP_USE_PROGRAM,
        "activeTexture" => OP_ACTIVE_TEXTURE,
        "bindBuffer" => OP_BIND_BUFFER,
        "bindTexture" => OP_BIND_TEXTURE,
        "bufferSubData" => OP_BUFFER_SUB_DATA,
        "bindVertexArray" => OP_BIND_VERTEX_ARRAY,
        "enableVertexAttribArray" => OP_ENABLE_VERTEX_ATTRIB_ARRAY,
        "disableVertexAttribArray" => OP_DISABLE_VERTEX_ATTRIB_ARRAY,
        "vertexAttribPointer" => OP_VERTEX_ATTRIB_POINTER,
        "vertexAttribDivisor" => OP_VERTEX_ATTRIB_DIVISOR,
        "vertexAttribIPointer" => OP_VERTEX_ATTRIB_I_POINTER,
        _ => return None,
    })
}

fn method_name(op: u8) -> &'static str {
    OP_NAMES.get(op as usize).copied().unwrap_or("")
}

// The WebGL 2-only entry points; a WebGL 1 context must not answer them.
fn is_webgl2_op(op: u8) -> bool {
    matches!(
        op,
        OP_DRAW_ARRAYS_INSTANCED
            | OP_DRAW_ELEMENTS_INSTANCED
            | OP_UNIFORM1UI..=OP_UNIFORM4UI
            | OP_UNIFORM1UIV..=OP_UNIFORM4UIV
            | OP_BIND_VERTEX_ARRAY
            | OP_VERTEX_ATTRIB_DIVISOR
            | OP_VERTEX_ATTRIB_I_POINTER
    )
}

fn marks_drawn(op: u8) -> bool {
    matches!(
        op,
        OP_CLEAR
            | OP_DRAW_ARRAYS
            | OP_DRAW_ELEMENTS
            | OP_DRAW_ARRAYS_INSTANCED
            | OP_DRAW_ELEMENTS_INSTANCED
    )
}

// The required argument count of each entry point, as `Function.prototype.length` reports it.
fn arity(op: u8) -> usize {
    match op {
        OP_ENABLE | OP_DISABLE | OP_DEPTH_MASK | OP_DEPTH_FUNC | OP_BLEND_EQUATION
        | OP_CULL_FACE | OP_FRONT_FACE | OP_CLEAR => 1,
        OP_BLEND_FUNC | OP_BLEND_EQUATION_SEPARATE => 2,
        OP_VIEWPORT | OP_SCISSOR | OP_COLOR_MASK | OP_BLEND_FUNC_SEPARATE => 4,
        OP_DRAW_ARRAYS => 3,
        OP_DRAW_ELEMENTS | OP_DRAW_ARRAYS_INSTANCED => 4,
        OP_DRAW_ELEMENTS_INSTANCED => 5,
        OP_UNIFORM1F..=OP_UNIFORM4F => usize::from(op - OP_UNIFORM1F) + 2,
        OP_UNIFORM1I..=OP_UNIFORM4I => usize::from(op - OP_UNIFORM1I) + 2,
        OP_UNIFORM1UI..=OP_UNIFORM4UI => usize::from(op - OP_UNIFORM1UI) + 2,
        OP_UNIFORM_MATRIX2FV..=OP_UNIFORM_MATRIX4FV => 3,
        OP_USE_PROGRAM | OP_ACTIVE_TEXTURE => 1,
        OP_BIND_BUFFER | OP_BIND_TEXTURE => 2,
        OP_BUFFER_SUB_DATA => 3,
        OP_BIND_VERTEX_ARRAY | OP_ENABLE_VERTEX_ATTRIB_ARRAY | OP_DISABLE_VERTEX_ATTRIB_ARRAY => 1,
        OP_VERTEX_ATTRIB_POINTER => 6,
        OP_VERTEX_ATTRIB_DIVISOR => 2,
        OP_VERTEX_ATTRIB_I_POINTER => 5,
        _ => 2,
    }
}

// WeakRef keeps the V8 context and closures owned by the page, not this registry, so
// the canvas wrapper can still be finalized and its context released.
fn weak_new(value: &JsValue) -> Option<JsValue> {
    let global: JsValue = js_sys::global().into();
    let ctor = js_sys::Reflect::get(&global, &JsValue::from_str("WeakRef")).ok()?;
    let ctor: Function = ctor.dyn_into().ok()?;
    js_sys::Reflect::construct(&ctor, &js_sys::Array::of1(value)).ok()
}

fn weak_deref(weak: &JsValue) -> Option<JsValue> {
    let value = with_v8_typed_meta(|meta| match meta.weak_deref.as_ref() {
        Some(deref) => deref.call0(weak).ok(),
        None => {
            let deref = js_sys::Reflect::get(weak, &JsValue::from_str("deref")).ok()?;
            let deref: Function = deref.dyn_into().ok()?;
            deref.call0(weak).ok()
        }
    })?;
    (!value.is_undefined() && !value.is_null()).then_some(value)
}

// One live context's callbacks, each held weakly; the registry link is shared.
struct CtxBind {
    node_id: u32,
    webgl2: bool,
    gl: JsValue,
    flush: JsValue,
    mark_drawn: JsValue,
    extract_handle: JsValue,
}

impl CtxBind {
    fn gl(&self) -> Option<JsValue> {
        weak_deref(&self.gl)
    }

    fn flush(&self) -> Option<Function> {
        weak_deref(&self.flush)?.dyn_into().ok()
    }

    fn mark_drawn(&self) -> Option<Function> {
        weak_deref(&self.mark_drawn)?.dyn_into().ok()
    }

    fn extract_handle(&self) -> Option<Function> {
        weak_deref(&self.extract_handle)?.dyn_into().ok()
    }
}

struct Binding {
    webgl: Weak<RefCell<WebGlRegistry>>,
    contexts: Vec<CtxBind>,
}

// Upper bounds on own-key inspection and cached handle verdicts.
const MAX_BRAND_OWN_KEYS: u32 = 128;
const MAX_CTX_CACHE_ENTRIES: usize = 4096;

#[derive(Clone, Copy)]
struct Brand {
    node: i32,
    epoch: u64,
    webgl2: bool,
    shadowed: u64,
}

const NO_BRAND: Brand = Brand {
    node: -1,
    epoch: 0,
    webgl2: false,
    shadowed: u64::MAX,
};

struct PrimaryFastFns {
    node_id: u32,
    ops: [Option<WeakJsObject>; OP_COUNT],
}

thread_local! {
    static BINDING: RefCell<Option<Binding>> = const { RefCell::new(None) };
    // Advanced whenever V8 code may have run, mirroring dom_fastpath's hook.
    static V8_EPOCH: Cell<u64> = const { Cell::new(1) };
    static CTX_BY_HANDLE: RefCell<FxHashMap<u64, Brand>> = RefCell::new(FxHashMap::default());
    // One-slot mirror of CTX_BY_HANDLE for the hot handle's verdict.
    static LAST_BRAND: Cell<(u64, Brand)> = const { Cell::new((u64::MAX, NO_BRAND)) };
    static HANDLE_INFO_BY_V8: RefCell<FxHashMap<u64, (u8, i32)>> =
        RefCell::new(FxHashMap::default());
    static LAST_FLUSH_EPOCH: RefCell<FxHashMap<u32, u64>> = RefCell::new(FxHashMap::default());
    // Mirrors LAST_FLUSH_EPOCH's hot node so a flush check skips the map borrow.
    static LAST_FLUSH_FAST: Cell<(u32, u64)> = const { Cell::new((u32::MAX, 0)) };
    // Weak because each method holds its receiver, so a strong entry would pin the context.
    static FASTFN_CACHE: RefCell<FxHashMap<(u32, u8), WeakJsObject>> =
        RefCell::new(FxHashMap::default());
    // Primary context's fast methods sit in a flat array, avoiding map hashing.
    static FASTFN_PRIMARY: RefCell<Option<PrimaryFastFns>> = const { RefCell::new(None) };
    static FLOAT_SCRATCH: RefCell<Vec<f32>> = const { RefCell::new(Vec::new()) };
    static INT_SCRATCH: RefCell<Vec<i32>> = const { RefCell::new(Vec::new()) };
    static UINT_SCRATCH: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) };
    static BYTE_SCRATCH: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    static V8_TYPED_META: RefCell<Option<V8TypedMeta>> = const { RefCell::new(None) };
}

struct V8TypedMeta {
    f32_proto: JsValue,
    i32_proto: JsValue,
    u32_proto: JsValue,
    u8_proto: JsValue,
    i8_proto: JsValue,
    u8c_proto: JsValue,
    u16_proto: JsValue,
    i16_proto: JsValue,
    f64_proto: JsValue,
    length_key: JsValue,
    buffer_key: JsValue,
    byte_offset_key: JsValue,
    byte_length_key: JsValue,
    weak_deref: Option<Function>,
}

fn find_weak_deref() -> Option<Function> {
    let global: JsValue = js_sys::global().into();
    let ctor = js_sys::Reflect::get(&global, &JsValue::from_str("WeakRef")).ok()?;
    let proto = js_sys::Reflect::get(&ctor, &JsValue::from_str("prototype")).ok()?;
    let deref = js_sys::Reflect::get(&proto, &JsValue::from_str("deref")).ok()?;
    deref.dyn_into::<Function>().ok()
}

impl V8TypedMeta {
    fn init() -> Self {
        Self {
            f32_proto: js_sys::Object::get_prototype_of(&js_sys::Float32Array::new_with_length(0))
                .into(),
            i32_proto: js_sys::Object::get_prototype_of(&js_sys::Int32Array::new_with_length(0))
                .into(),
            u32_proto: js_sys::Object::get_prototype_of(&js_sys::Uint32Array::new_with_length(0))
                .into(),
            u8_proto: js_sys::Object::get_prototype_of(&js_sys::Uint8Array::new_with_length(0))
                .into(),
            i8_proto: js_sys::Object::get_prototype_of(&js_sys::Int8Array::new_with_length(0))
                .into(),
            u8c_proto: js_sys::Object::get_prototype_of(
                &js_sys::Uint8ClampedArray::new_with_length(0),
            )
            .into(),
            u16_proto: js_sys::Object::get_prototype_of(&js_sys::Uint16Array::new_with_length(0))
                .into(),
            i16_proto: js_sys::Object::get_prototype_of(&js_sys::Int16Array::new_with_length(0))
                .into(),
            f64_proto: js_sys::Object::get_prototype_of(&js_sys::Float64Array::new_with_length(0))
                .into(),
            length_key: JsValue::from_str("length"),
            buffer_key: JsValue::from_str("buffer"),
            byte_offset_key: JsValue::from_str("byteOffset"),
            byte_length_key: JsValue::from_str("byteLength"),
            weak_deref: find_weak_deref(),
        }
    }
}

fn with_v8_typed_meta<R>(f: impl FnOnce(&V8TypedMeta) -> R) -> R {
    V8_TYPED_META.with(|cell| {
        let mut slot = cell.borrow_mut();
        let meta = slot.get_or_insert_with(V8TypedMeta::init);
        f(meta)
    })
}

pub(crate) fn bind(
    webgl: Weak<RefCell<WebGlRegistry>>,
    gl: JsValue,
    node_id: u32,
    flush: Function,
    mark_drawn: Function,
    extract_handle: Function,
) {
    let webgl2 = js_sys::Reflect::has(&gl, &JsValue::from_str("uniform1ui")).unwrap_or(false);
    let (Some(gl), Some(flush), Some(mark_drawn), Some(extract_handle)) = (
        weak_new(&gl),
        weak_new(flush.as_ref()),
        weak_new(mark_drawn.as_ref()),
        weak_new(extract_handle.as_ref()),
    ) else {
        release(node_id);
        return;
    };
    BINDING.with(|b| {
        let Ok(mut slot) = b.try_borrow_mut() else {
            return;
        };
        let reuse = slot
            .as_ref()
            .is_some_and(|binding| Weak::ptr_eq(&binding.webgl, &webgl));
        if !reuse {
            *slot = Some(Binding {
                webgl,
                contexts: Vec::new(),
            });
        }
        let Some(binding) = slot.as_mut() else {
            return;
        };
        binding.contexts.retain(|ctx| ctx.node_id != node_id);
        binding.contexts.push(CtxBind {
            node_id,
            webgl2,
            gl,
            flush,
            mark_drawn,
            extract_handle,
        });
    });
    CTX_BY_HANDLE.with(|m| {
        if let Ok(mut map) = m.try_borrow_mut() {
            map.clear();
        }
    });
    HANDLE_INFO_BY_V8.with(|m| {
        if let Ok(mut map) = m.try_borrow_mut() {
            map.clear();
        }
    });
    LAST_FLUSH_EPOCH.with(|m| {
        if let Ok(mut map) = m.try_borrow_mut() {
            map.remove(&node_id);
        }
    });
    LAST_FLUSH_FAST.with(|c| {
        if c.get().0 == node_id {
            c.set((u32::MAX, 0));
        }
    });
    LAST_BRAND.with(|c| c.set((u64::MAX, NO_BRAND)));
    FASTFN_CACHE.with(|m| {
        if let Ok(mut map) = m.try_borrow_mut() {
            map.retain(|(node, _), _| *node != node_id);
        }
    });
    FASTFN_PRIMARY.with(|cell| {
        let Ok(mut slot) = cell.try_borrow_mut() else {
            return;
        };
        if slot
            .as_ref()
            .is_some_and(|primary| primary.node_id == node_id)
        {
            *slot = None;
        }
        drop(slot);
    });
    arm_v8_ran();
}

pub(crate) fn release(node_id: u32) {
    BINDING.with(|b| {
        if let Ok(mut slot) = b.try_borrow_mut() {
            if let Some(binding) = slot.as_mut() {
                binding.contexts.retain(|ctx| ctx.node_id != node_id);
            }
        }
    });
    CTX_BY_HANDLE.with(|m| {
        if let Ok(mut map) = m.try_borrow_mut() {
            map.retain(|_, brand| brand.node != node_id as i32);
        }
    });
    HANDLE_INFO_BY_V8.with(|m| {
        if let Ok(mut map) = m.try_borrow_mut() {
            map.clear();
        }
    });
    LAST_FLUSH_EPOCH.with(|m| {
        if let Ok(mut map) = m.try_borrow_mut() {
            map.remove(&node_id);
        }
    });
    LAST_FLUSH_FAST.with(|c| {
        if c.get().0 == node_id {
            c.set((u32::MAX, 0));
        }
    });
    LAST_BRAND.with(|c| c.set((u64::MAX, NO_BRAND)));
    FASTFN_CACHE.with(|m| {
        if let Ok(mut map) = m.try_borrow_mut() {
            map.retain(|(node, _), _| *node != node_id);
        }
    });
    FASTFN_PRIMARY.with(|cell| {
        let Ok(mut slot) = cell.try_borrow_mut() else {
            return;
        };
        if slot
            .as_ref()
            .is_some_and(|primary| primary.node_id == node_id)
        {
            *slot = None;
        }
        drop(slot);
    });
}

pub(crate) fn evict_handle(handle: u64) {
    CTX_BY_HANDLE.with(|m| {
        m.borrow_mut().remove(&handle);
    });
    LAST_BRAND.with(|c| {
        if c.get().0 == handle {
            c.set((u64::MAX, NO_BRAND));
        }
    });
    HANDLE_INFO_BY_V8.with(|m| {
        m.borrow_mut().remove(&handle);
    });
}

pub(crate) fn arm_v8_ran() {
    V8_EPOCH.with(|epoch| {
        let next = epoch.get().wrapping_add(1);
        epoch.set(if next == 0 { 1 } else { next });
    });
}

fn callback<T>(node_id: u32, pick: impl FnOnce(&CtxBind) -> T) -> Option<T> {
    BINDING.with(|b| {
        let mut b = b.borrow_mut();
        let binding = b.as_mut()?;
        let index = binding
            .contexts
            .iter()
            .position(|ctx| ctx.node_id == node_id)?;
        if binding.contexts.get(index)?.gl().is_none() {
            binding.contexts.remove(index);
            return None;
        }
        Some(pick(binding.contexts.get(index)?))
    })
}

// Bitmask of whitelisted method names shadowed by own properties on `v8`. Too many keys or
// a failed key scan fail closed for this epoch instead of disabling the context forever.
fn shadowed_mask_for_names<'a>(names: impl IntoIterator<Item = &'a str>) -> u64 {
    let mut mask = 0u64;
    for name in names {
        if let Some(op) = op_for_key(name) {
            mask |= 1u64 << op;
        }
    }
    mask
}

fn own_shadowed_mask(v8: &JsValue, ctx: &mut Context) -> u64 {
    let keys = match with_v8_quiet(ctx, || js_sys::Reflect::own_keys(v8)) {
        Ok(keys) => keys,
        Err(_) => return u64::MAX,
    };
    let len = keys.length();
    if len == 0 {
        return 0;
    }
    if len > MAX_BRAND_OWN_KEYS {
        return u64::MAX;
    }
    let mut mask = 0u64;
    for index in 0..len {
        if let Some(name) = keys.get(index).as_string() {
            mask |= shadowed_mask_for_names(std::iter::once(name.as_str()));
        }
    }
    mask
}

// A verdict keyed by V8 pin handle. Negative verdicts never change, positive ones re-check
// once per epoch so page-added own properties shadow only the methods they replace.
fn brand(handle: u64, epoch: u64, ctx: &mut Context) -> Brand {
    let miss = Brand {
        node: -1,
        epoch,
        webgl2: false,
        shadowed: u64::MAX,
    };
    let v8 = get_v8(handle);
    if !v8.is_object() {
        return miss;
    }
    let found = BINDING.with(|b| {
        let b = b.borrow();
        let binding = b.as_ref()?;
        binding
            .contexts
            .iter()
            .find(|ctx| ctx.gl().is_some_and(|gl| gl == v8))
            .map(|ctx| (ctx.node_id as i32, ctx.webgl2))
    });
    let Some((node, webgl2)) = found else {
        return miss;
    };
    let shadowed = own_shadowed_mask(&v8, ctx);
    Brand {
        node,
        epoch,
        webgl2,
        shadowed,
    }
}

fn brand_for(handle: u64, ctx: &mut Context) -> Option<Brand> {
    let epoch = V8_EPOCH.with(Cell::get);
    let (last_handle, last) = LAST_BRAND.with(Cell::get);
    if last_handle == handle && (last.node < 0 || last.epoch == epoch) {
        return (last.node >= 0).then_some(last);
    }
    if let Some(cached) = CTX_BY_HANDLE.with(|m| m.borrow().get(&handle).copied()) {
        if cached.node < 0 || cached.epoch == epoch {
            LAST_BRAND.with(|c| c.set((handle, cached)));
            return (cached.node >= 0).then_some(cached);
        }
    }
    let verdict = brand(handle, epoch, ctx);
    CTX_BY_HANDLE.with(|m| {
        m.borrow_mut().insert(handle, verdict);
    });
    LAST_BRAND.with(|c| c.set((handle, verdict)));
    (verdict.node >= 0).then_some(verdict)
}

/// Gate for `op_for_key`'s 56-arm match: a page with no bound context pays one borrow, and
/// each bridged handle's verdict is cached, so a DOM node repeats no V8 identity checks.
pub(crate) fn has_context(v8_id: u64) -> bool {
    let bound = BINDING.with(|b| {
        b.borrow()
            .as_ref()
            .is_some_and(|binding| !binding.contexts.is_empty())
    });
    if !bound {
        return false;
    }
    let (last_handle, last) = LAST_BRAND.with(Cell::get);
    if last_handle == v8_id {
        return last.node >= 0;
    }
    if let Some(cached) = CTX_BY_HANDLE.with(|m| m.borrow().get(&v8_id).copied()) {
        return cached.node >= 0;
    }
    let v8 = get_v8(v8_id);
    let node = if v8.is_object() {
        BINDING.with(|b| {
            b.borrow().as_ref().and_then(|binding| {
                binding
                    .contexts
                    .iter()
                    .find(|ctx| ctx.gl().is_some_and(|gl| gl == v8))
                    .map(|ctx| ctx.node_id)
            })
        })
    } else {
        None
    };
    let node = node.map_or(-1, |id| id as i32);
    // Epoch 0 marks a context-only verdict, so `brand_for` still fills `webgl2` and
    // `shadowed` on the first property read because live epochs start at 1.
    let verdict = Brand {
        node,
        epoch: 0,
        webgl2: false,
        shadowed: u64::MAX,
    };
    let inserted = CTX_BY_HANDLE.with(|m| {
        let Ok(mut map) = m.try_borrow_mut() else {
            return false;
        };
        if map.len() >= MAX_CTX_CACHE_ENTRIES {
            map.clear();
        }
        map.insert(v8_id, verdict);
        drop(map);
        true
    });
    if inserted {
        LAST_BRAND.with(|c| c.set((v8_id, verdict)));
    }
    node >= 0
}

// One non-generic catch_unwind so hot GL code never inlines into an unwind region.
#[inline(never)]
fn run_gl_fast_dyn(node_id: u32, f: &mut dyn FnMut(&mut GlContext)) -> Option<()> {
    let registry = BINDING.with(|b| {
        b.borrow()
            .as_ref()
            .and_then(|binding| binding.webgl.upgrade())
    })?;
    let mut registry = registry.try_borrow_mut().ok()?;
    let result = match registry.contexts.get_mut(&node_id) {
        Some(ctx) if !ctx.is_context_lost() => {
            let ctx: &mut GlContext = ctx;
            panic::catch_unwind(panic::AssertUnwindSafe(|| f(ctx)))
        }
        _ => return None,
    };
    match result {
        Ok(()) => Some(()),
        Err(_) => {
            registry.contexts.remove(&node_id);
            None
        }
    }
}

fn run_gl_fast(node_id: u32, mut f: impl FnMut(&mut GlContext)) -> Option<()> {
    run_gl_fast_dyn(node_id, &mut f)
}

fn ensure_flushed(node_id: u32, ctx: &mut Context) -> bool {
    let epoch = V8_EPOCH.with(Cell::get);
    if LAST_FLUSH_FAST.with(Cell::get) == (node_id, epoch) {
        return true;
    }
    if LAST_FLUSH_EPOCH.with(|m| m.borrow().get(&node_id).copied()) == Some(epoch) {
        LAST_FLUSH_FAST.with(|c| c.set((node_id, epoch)));
        return true;
    }
    let Some(flush) = callback(node_id, |binding| binding.flush()).flatten() else {
        return false;
    };
    with_v8(ctx, || {
        let _ = flush.call1(&JsValue::NULL, &JsValue::from_f64(f64::from(node_id)));
    });
    let after = V8_EPOCH.with(Cell::get);
    LAST_FLUSH_EPOCH.with(|m| {
        m.borrow_mut().insert(node_id, after);
    });
    LAST_FLUSH_FAST.with(|c| c.set((node_id, after)));
    true
}

fn mark_drawn_once(node_id: u32) -> bool {
    let Some(registry) = BINDING.with(|b| {
        b.borrow()
            .as_ref()
            .and_then(|binding| binding.webgl.upgrade())
    }) else {
        return false;
    };
    let Ok(mut registry) = registry.try_borrow_mut() else {
        return false;
    };
    registry.drawn_notified.insert(node_id)
}

fn mark_drawn(node_id: u32, ctx: &mut Context) {
    let Some(mark) = callback(node_id, |binding| binding.mark_drawn()).flatten() else {
        return;
    };
    with_v8(ctx, || {
        let _ = mark.call1(&JsValue::NULL, &JsValue::from_f64(f64::from(node_id)));
    });
}

fn foreign_receiver(this: &BoaValue, handle: u64, ctx: &mut Context) -> bool {
    let Some(obj) = this.as_object() else {
        return true;
    };
    bridged_v8_handle(&obj, ctx) != Some(handle)
}

fn slow_method_call(
    this: &BoaValue,
    handle: u64,
    op: u8,
    args: &[BoaValue],
    ctx: &mut Context,
) -> boa_engine::JsResult<BoaValue> {
    let holder = get_v8(handle);
    let recv = boa_to_v8(this, ctx);
    let mut marshalled: Vec<JsValue> = Vec::with_capacity(args.len());
    for arg in args {
        marshalled.push(boa_to_v8(arg, ctx));
    }
    let method = method_name(op);
    let out = with_v8(ctx, || {
        // Read from the prototype so a saved fast method never recurses into an own wrapper.
        let proto: JsValue = js_sys::Object::get_prototype_of(&holder).into();
        if !proto.is_object() {
            return None;
        }
        let member = js_sys::Reflect::get(&proto, &JsValue::from_str(method)).ok()?;
        let function: &Function = member.dyn_ref::<Function>()?;
        let list = js_sys::Array::new();
        list.push_many(&marshalled);
        Some(js_sys::Reflect::apply(function, &recv, &list))
    });
    match out {
        Some(Ok(value)) => Ok(v8_to_boa(value, ctx)),
        Some(Err(error)) => Err(boa_engine::JsError::from_opaque(v8_to_boa(error, ctx))),
        None => Ok(BoaValue::undefined()),
    }
}

fn make_gl_method(
    node_id: u32,
    handle: u64,
    op: u8,
    receiver: &JsObject,
    ctx: &mut Context,
) -> JsObject {
    let native = NativeFunction::from_copy_closure_with_captures(
        move |this, args, _receiver: &JsObject, ctx: &mut Context| {
            if foreign_receiver(this, handle, ctx) {
                return slow_method_call(this, handle, op, args, ctx);
            }
            if !ensure_flushed(node_id, ctx) {
                return slow_method_call(this, handle, op, args, ctx);
            }
            let Some(()) = run_op(node_id, op, args, ctx) else {
                return slow_method_call(this, handle, op, args, ctx);
            };
            if marks_drawn(op) && mark_drawn_once(node_id) {
                mark_drawn(node_id, ctx);
            }
            Ok(BoaValue::undefined())
        },
        receiver.clone(),
    );
    FunctionObjectBuilder::new(ctx.realm(), native)
        .name(js_string!(method_name(op)))
        .length(arity(op))
        .build()
        .into()
}

#[cfg_attr(hotpath_wasm, hotpath::measure)]
pub(crate) fn try_fast_get(
    handle: u64,
    key: &str,
    receiver: &JsObject,
    ctx: &mut Context,
) -> Option<BoaValue> {
    let op = op_for_key(key)?;
    let brand = brand_for(handle, ctx)?;
    if !brand.webgl2 && is_webgl2_op(op) {
        return None;
    }
    if (brand.shadowed & (1u64 << op)) != 0 {
        return None;
    }
    let node_id = brand.node as u32;
    let op_index = usize::from(op);
    if op_index < OP_COUNT {
        let primary = FASTFN_PRIMARY.with(|cell| {
            let mut slot = cell.borrow_mut();
            if slot.is_none() {
                *slot = Some(PrimaryFastFns {
                    node_id,
                    ops: std::array::from_fn(|_| None),
                });
            }
            let hit = match slot.as_ref() {
                Some(entry) if entry.node_id == node_id => {
                    Some(entry.ops[op_index].as_ref().and_then(WeakJsObject::upgrade))
                }
                _ => None,
            };
            drop(slot);
            hit
        });
        if let Some(cached) = primary {
            let function = match cached {
                Some(function) => function,
                None => {
                    let function = make_gl_method(node_id, handle, op, receiver, ctx);
                    FASTFN_PRIMARY.with(|cell| {
                        let mut slot = cell.borrow_mut();
                        if let Some(entry) = slot.as_mut() {
                            if entry.node_id == node_id {
                                entry.ops[op_index] = Some(function.downgrade());
                            }
                        }
                        drop(slot);
                    });
                    function
                }
            };
            return Some(BoaValue::from(function));
        }
    }
    let cached = FASTFN_CACHE.with(|m| {
        m.borrow()
            .get(&(node_id, op))
            .and_then(WeakJsObject::upgrade)
    });
    let function = match cached {
        Some(function) => function,
        None => {
            let function = make_gl_method(node_id, handle, op, receiver, ctx);
            FASTFN_CACHE.with(|m| {
                m.borrow_mut().insert((node_id, op), function.downgrade());
            });
            function
        }
    };
    Some(BoaValue::from(function))
}

enum Loc {
    NoOp,
    Fast(i32),
    Slow,
}

// The wrapper kinds `extractHandle` in webgl.ts encodes as `(kind << 28) | id`.
const KIND_LOCATION: u8 = 1;
const KIND_PROGRAM: u8 = 2;
const KIND_BUFFER: u8 = 3;
const KIND_TEXTURE: u8 = 4;
const KIND_VERTEX_ARRAY: u8 = 5;
const HANDLE_SHIFT: u32 = 28;
const HANDLE_ID_MASK: i32 = (1 << HANDLE_SHIFT) - 1;
// A cached verdict for a null argument and for an object of another kind.
const HANDLE_INACTIVE: u8 = 0;
const HANDLE_WRONG: u8 = 0xff;

// The kind and GL name behind one wrapper argument, cached by V8 pin handle. A null,
// undefined or non-object argument binds GL name 0 without a V8 call; a miss asks the
// shim's extractor once per wrapper, so later frames never cross.
fn handle_info(node_id: u32, args: &[BoaValue], index: usize, ctx: &mut Context) -> (u8, i32) {
    let Some(arg) = args.get(index) else {
        return (HANDLE_INACTIVE, 0);
    };
    if arg.is_null() || arg.is_undefined() {
        return (HANDLE_INACTIVE, 0);
    }
    let Some(obj) = arg.as_object() else {
        return (HANDLE_INACTIVE, 0);
    };
    let Some(handle) = bridged_v8_handle(&obj, ctx) else {
        return (HANDLE_WRONG, 0);
    };
    if let Some(info) = HANDLE_INFO_BY_V8.with(|m| m.borrow().get(&handle).copied()) {
        return info;
    }
    let info = extract_handle(node_id, handle, ctx);
    HANDLE_INFO_BY_V8.with(|m| {
        m.borrow_mut().insert(handle, info);
    });
    info
}

fn extract_handle(node_id: u32, handle: u64, ctx: &mut Context) -> (u8, i32) {
    let Some(extract) = callback(node_id, |binding| binding.extract_handle()).flatten() else {
        return (HANDLE_WRONG, 0);
    };
    let v8 = get_v8(handle);
    let raw = with_v8_quiet(ctx, || {
        extract
            .call1(&JsValue::NULL, &v8)
            .ok()
            .and_then(|value| value.as_f64())
            .map(|value| value as i32)
            .unwrap_or(-2)
    });
    if raw == -1 {
        return (HANDLE_INACTIVE, 0);
    }
    if raw < 0 {
        return (HANDLE_WRONG, 0);
    }
    let kind = ((raw as u32) >> HANDLE_SHIFT) as u8;
    if !(KIND_LOCATION..=KIND_VERTEX_ARRAY).contains(&kind) {
        return (HANDLE_WRONG, 0);
    }
    (kind, raw & HANDLE_ID_MASK)
}

// The GL name of the argument when it carries `kind`; a null argument is GL name 0.
fn handle_id(
    node_id: u32,
    args: &[BoaValue],
    index: usize,
    kind: u8,
    ctx: &mut Context,
) -> Option<i32> {
    match handle_info(node_id, args, index, ctx) {
        (HANDLE_INACTIVE, _) => Some(0),
        (found, id) if found == kind => Some(id),
        _ => None,
    }
}

fn fast_location(node_id: u32, args: &[BoaValue], index: usize, ctx: &mut Context) -> Loc {
    match handle_info(node_id, args, index, ctx) {
        (HANDLE_INACTIVE, _) => Loc::NoOp,
        (KIND_LOCATION, id) => Loc::Fast(id),
        _ => Loc::Slow,
    }
}

// JavaScript ToInt32/ToUint32, which the shim applies with `| 0` and `>>> 0`.
fn to_int32(value: f64) -> i32 {
    if (-2_147_483_648.0..4_294_967_296.0).contains(&value) {
        return (value as i64) as i32;
    }
    if !value.is_finite() {
        return 0;
    }
    let rest = value.trunc() % 4_294_967_296.0;
    let unsigned = if rest < 0.0 {
        rest + 4_294_967_296.0
    } else {
        rest
    };
    unsigned as u32 as i32
}

fn to_uint32(value: f64) -> u32 {
    to_int32(value) as u32
}

fn number_at(args: &[BoaValue], index: usize) -> Option<f64> {
    args.get(index)?.as_number()
}

fn u32_at(args: &[BoaValue], index: usize) -> Option<u32> {
    Some(to_uint32(number_at(args, index)?))
}

fn bool_at(args: &[BoaValue], index: usize) -> bool {
    args.get(index).is_some_and(BoaValue::to_boolean)
}

fn src_offset_arg(args: &[BoaValue], index: usize) -> Option<usize> {
    match args.get(index) {
        None => Some(0),
        Some(arg) if arg.is_undefined() => Some(0),
        Some(arg) => arg.as_number().map(|value| to_int32(value).max(0) as usize),
    }
}

fn src_length_arg(args: &[BoaValue], index: usize) -> Option<Option<usize>> {
    match args.get(index) {
        None => Some(None),
        Some(arg) if arg.is_undefined() => Some(None),
        Some(arg) => arg
            .as_number()
            .map(|value| Some(to_int32(value).max(0) as usize)),
    }
}

// Cap on elements one fast-path uniform copy may pull from a JS array or view.
const MAX_FASTPATH_ARRAY_ELEMS: usize = 65_536;
// Cap on bytes one fast-path bufferSubData copy may pull from a bridged V8 view.
const MAX_FASTPATH_BUFFER_BYTES: usize = 4 * 1024 * 1024;
// Scratch vectors above the first bound shrink back to the second after each call.
const SCRATCH_MAX_CAPACITY: usize = 4_096;
const SCRATCH_KEEP_CAPACITY: usize = 1_024;

fn trim_scratch<T>(values: &mut Vec<T>) {
    if values.capacity() > SCRATCH_MAX_CAPACITY {
        values.clear();
        values.shrink_to(SCRATCH_KEEP_CAPACITY);
    }
}

fn collect_typed<T: Copy>(
    array: &JsTypedArray,
    kind: TypedArrayKind,
    ctx: &mut Context,
    offset: usize,
    length: Option<usize>,
    out: &mut Vec<T>,
    decode: impl Fn([u8; 4]) -> T,
) -> bool {
    if array.kind() != Some(kind) {
        return false;
    }
    let Ok(buffer) = array.buffer(ctx) else {
        return false;
    };
    let Ok(byte_offset) = array.byte_offset(ctx) else {
        return false;
    };
    let Ok(byte_length) = array.byte_length(ctx) else {
        return false;
    };
    let Some(buffer) = buffer.as_object() else {
        return false;
    };
    let Ok(buffer) = JsArrayBuffer::from_object(buffer.clone()) else {
        return false;
    };
    let Some(bytes) = buffer.data() else {
        return false;
    };
    let Some(end) = byte_offset.checked_add(byte_length) else {
        return false;
    };
    let Some(slice) = bytes.get(byte_offset..end) else {
        return false;
    };
    let elements = slice.len() / 4;
    let start = offset.min(elements);
    let take = length.map_or(elements - start, |want| want.min(elements - start));
    if take > MAX_FASTPATH_ARRAY_ELEMS {
        return false;
    }
    let Some(window) = slice.get(start * 4..(start + take) * 4) else {
        return false;
    };
    let start_len = out.len();
    out.reserve(take);
    let mut written = 0;
    for chunk in window.chunks_exact(4) {
        let Ok(bytes) = <[u8; 4]>::try_from(chunk) else {
            return false;
        };
        let value = decode(bytes);
        let Some(slot) = out.spare_capacity_mut().get_mut(written) else {
            break;
        };
        slot.write(value);
        written += 1;
    }
    // SAFETY: the loop wrote `written` values into the spare capacity reserved above.
    unsafe {
        out.set_len(start_len + written);
    }
    true
}

// Keeps the owned `JsValue` drop out of the collection loop.
#[inline(never)]
fn array_number_at(array: &JsArray, index: u32, ctx: &mut Context) -> Option<f64> {
    array.get(index, ctx).ok()?.as_number()
}

fn collect_array<T>(
    array: &JsArray,
    ctx: &mut Context,
    offset: usize,
    length: Option<usize>,
    out: &mut Vec<T>,
    decode: impl Fn(f64) -> T,
) -> bool {
    let Ok(len) = array.length(ctx) else {
        return false;
    };
    let Ok(len) = usize::try_from(len) else {
        return false;
    };
    if len > MAX_FASTPATH_ARRAY_ELEMS {
        return false;
    }
    let start = offset.min(len);
    let take = length.map_or(len - start, |want| want.min(len - start));
    let start_len = out.len();
    out.reserve(take);
    let mut written = 0;
    for index in start..start + take {
        let Some(number) = array_number_at(array, index as u32, ctx) else {
            // SAFETY: the loop wrote `written` values into the spare capacity reserved above.
            unsafe {
                out.set_len(start_len + written);
            }
            return false;
        };
        let Some(slot) = out.spare_capacity_mut().get_mut(written) else {
            break;
        };
        slot.write(decode(number));
        written += 1;
    }
    // SAFETY: the loop wrote `written` values into the spare capacity reserved above.
    unsafe {
        out.set_len(start_len + written);
    }
    true
}

fn collect_v8_typed_slice<T: Copy>(
    len: usize,
    byte_len: usize,
    offset: usize,
    length: Option<usize>,
    zero: T,
    out: &mut Vec<T>,
    copy_to: impl FnOnce(&mut [T]),
) -> bool {
    if byte_len != len.saturating_mul(std::mem::size_of::<T>()) || len > MAX_FASTPATH_ARRAY_ELEMS {
        return false;
    }
    let start = offset.min(len);
    let take = length.map_or(len - start, |want| want.min(len - start));
    if take == 0 {
        return true;
    }
    let start_len = out.len();
    out.resize(start_len + len, zero);
    copy_to(&mut out[start_len..start_len + len]);
    if start > 0 {
        out.copy_within(start_len + start..start_len + start + take, start_len);
    }
    out.truncate(start_len + take);
    true
}

fn is_plain_v8_view_after_is_view(
    v8: &JsValue,
    expected_proto: &JsValue,
    length_key: &JsValue,
) -> bool {
    JsValue::from(js_sys::Object::get_prototype_of(v8)) == *expected_proto
        && !js_sys::Object::has_own(v8.unchecked_ref::<js_sys::Object>(), length_key)
}

fn collect_v8_floats(
    obj: &JsObject,
    ctx: &mut Context,
    offset: usize,
    length: Option<usize>,
    out: &mut Vec<f32>,
) -> bool {
    let Some(handle) = bridged_v8_handle(obj, ctx) else {
        return false;
    };
    let v8 = get_v8(handle);
    if !js_sys::ArrayBuffer::is_view(&v8) {
        return false;
    }
    with_v8_quiet(ctx, || {
        with_v8_typed_meta(|meta| {
            if !is_plain_v8_view_after_is_view(&v8, &meta.f32_proto, &meta.length_key) {
                return false;
            }
            let Some(array) = v8.dyn_ref::<js_sys::Float32Array>() else {
                return false;
            };
            collect_v8_typed_slice(
                array.length() as usize,
                array.byte_length() as usize,
                offset,
                length,
                0.0,
                out,
                |dst| array.copy_to(dst),
            )
        })
    })
}

fn collect_v8_ints(
    obj: &JsObject,
    ctx: &mut Context,
    offset: usize,
    length: Option<usize>,
    out: &mut Vec<i32>,
) -> bool {
    let Some(handle) = bridged_v8_handle(obj, ctx) else {
        return false;
    };
    let v8 = get_v8(handle);
    if !js_sys::ArrayBuffer::is_view(&v8) {
        return false;
    }
    with_v8_quiet(ctx, || {
        with_v8_typed_meta(|meta| {
            if !is_plain_v8_view_after_is_view(&v8, &meta.i32_proto, &meta.length_key) {
                return false;
            }
            let Some(array) = v8.dyn_ref::<js_sys::Int32Array>() else {
                return false;
            };
            collect_v8_typed_slice(
                array.length() as usize,
                array.byte_length() as usize,
                offset,
                length,
                0,
                out,
                |dst| array.copy_to(dst),
            )
        })
    })
}

fn collect_v8_uints(
    obj: &JsObject,
    ctx: &mut Context,
    offset: usize,
    length: Option<usize>,
    out: &mut Vec<u32>,
) -> bool {
    let Some(handle) = bridged_v8_handle(obj, ctx) else {
        return false;
    };
    let v8 = get_v8(handle);
    if !js_sys::ArrayBuffer::is_view(&v8) {
        return false;
    }
    with_v8_quiet(ctx, || {
        with_v8_typed_meta(|meta| {
            if !is_plain_v8_view_after_is_view(&v8, &meta.u32_proto, &meta.length_key) {
                return false;
            }
            let Some(array) = v8.dyn_ref::<js_sys::Uint32Array>() else {
                return false;
            };
            collect_v8_typed_slice(
                array.length() as usize,
                array.byte_length() as usize,
                offset,
                length,
                0,
                out,
                |dst| array.copy_to(dst),
            )
        })
    })
}

// Copies a small Boa Float32Array straight into a stack buffer, skipping scratch borrows.
fn collect_boa_f32_inline(
    value: Option<&BoaValue>,
    ctx: &mut Context,
    offset: usize,
    length: Option<usize>,
    out: &mut [f32; 16],
) -> Option<usize> {
    let obj = value.and_then(BoaValue::as_object)?;
    let byte_offset = {
        let ta = obj.downcast_ref::<boa_engine::builtins::typed_array::TypedArray>()?;
        if ta.kind() != TypedArrayKind::Float32 {
            return None;
        }
        usize::try_from(ta.byte_offset()).ok()?
    };
    let array = JsTypedArray::from_object(obj.clone()).ok()?;
    let buffer = array.buffer(ctx).ok()?;
    let buffer = JsArrayBuffer::from_object(buffer.as_object()?.clone()).ok()?;
    let bytes = buffer.data()?;
    let byte_length = {
        let ta = obj.downcast_ref::<boa_engine::builtins::typed_array::TypedArray>()?;
        usize::try_from(ta.byte_length(bytes.len())).ok()?
    };
    let end = byte_offset.checked_add(byte_length)?;
    let slice = bytes.get(byte_offset..end)?;
    let elements = slice.len() / 4;
    let start = offset.min(elements);
    let take = length.map_or(elements - start, |want| want.min(elements - start));
    if take > out.len() {
        return None;
    }
    let window = slice.get(start * 4..(start + take) * 4)?;
    for (slot, chunk) in out[..take].iter_mut().zip(window.chunks_exact(4)) {
        *slot = f32::from_le_bytes(<[u8; 4]>::try_from(chunk).ok()?);
    }
    Some(take)
}

fn collect_floats(
    value: Option<&BoaValue>,
    ctx: &mut Context,
    offset: usize,
    length: Option<usize>,
    out: &mut Vec<f32>,
) -> bool {
    let Some(obj) = value.and_then(BoaValue::as_object) else {
        return false;
    };
    if let Ok(array) = JsTypedArray::from_object(obj.clone()) {
        return collect_typed(
            &array,
            TypedArrayKind::Float32,
            ctx,
            offset,
            length,
            out,
            f32::from_le_bytes,
        );
    }
    if let Ok(array) = JsArray::from_object(obj.clone()) {
        return collect_array(&array, ctx, offset, length, out, |number| {
            if number.is_nan() {
                0.0
            } else {
                number as f32
            }
        });
    }
    collect_v8_floats(&obj, ctx, offset, length, out)
}

fn collect_ints(
    value: Option<&BoaValue>,
    ctx: &mut Context,
    offset: usize,
    length: Option<usize>,
    out: &mut Vec<i32>,
) -> bool {
    let Some(obj) = value.and_then(BoaValue::as_object) else {
        return false;
    };
    if let Ok(array) = JsTypedArray::from_object(obj.clone()) {
        return collect_typed(
            &array,
            TypedArrayKind::Int32,
            ctx,
            offset,
            length,
            out,
            i32::from_le_bytes,
        );
    }
    if let Ok(array) = JsArray::from_object(obj.clone()) {
        return collect_array(&array, ctx, offset, length, out, to_int32);
    }
    collect_v8_ints(&obj, ctx, offset, length, out)
}

fn collect_uints(
    value: Option<&BoaValue>,
    ctx: &mut Context,
    offset: usize,
    length: Option<usize>,
    out: &mut Vec<u32>,
) -> bool {
    let Some(obj) = value.and_then(BoaValue::as_object) else {
        return false;
    };
    if let Ok(array) = JsTypedArray::from_object(obj.clone()) {
        return collect_typed(
            &array,
            TypedArrayKind::Uint32,
            ctx,
            offset,
            length,
            out,
            u32::from_le_bytes,
        );
    }
    if let Ok(array) = JsArray::from_object(obj.clone()) {
        return collect_array(&array, ctx, offset, length, out, to_uint32);
    }
    collect_v8_uints(&obj, ctx, offset, length, out)
}

fn scalar_f32(node_id: u32, comps: u8, args: &[BoaValue], ctx: &mut Context) -> Option<()> {
    let loc = match fast_location(node_id, args, 0, ctx) {
        Loc::NoOp => return Some(()),
        Loc::Slow => return None,
        Loc::Fast(loc) => loc,
    };
    let mut values = [0.0f32; 4];
    for (index, slot) in values.iter_mut().take(comps as usize).enumerate() {
        *slot = number_at(args, index + 1)? as f32;
    }
    run_gl_fast(node_id, |gl| match comps {
        1 => gl.uniform1f(loc, values[0]),
        2 => gl.uniform2f(loc, values[0], values[1]),
        3 => gl.uniform3f(loc, values[0], values[1], values[2]),
        _ => gl.uniform4f(loc, values[0], values[1], values[2], values[3]),
    })
}

fn scalar_i32(node_id: u32, comps: u8, args: &[BoaValue], ctx: &mut Context) -> Option<()> {
    let loc = match fast_location(node_id, args, 0, ctx) {
        Loc::NoOp => return Some(()),
        Loc::Slow => return None,
        Loc::Fast(loc) => loc,
    };
    let mut values = [0i32; 4];
    for (index, slot) in values.iter_mut().take(comps as usize).enumerate() {
        *slot = to_int32(number_at(args, index + 1)?);
    }
    run_gl_fast(node_id, |gl| match comps {
        1 => gl.uniform1i(loc, values[0]),
        2 => gl.uniform2i(loc, values[0], values[1]),
        3 => gl.uniform3i(loc, values[0], values[1], values[2]),
        _ => gl.uniform4i(loc, values[0], values[1], values[2], values[3]),
    })
}

fn scalar_u32(node_id: u32, comps: u8, args: &[BoaValue], ctx: &mut Context) -> Option<()> {
    let loc = match fast_location(node_id, args, 0, ctx) {
        Loc::NoOp => return Some(()),
        Loc::Slow => return None,
        Loc::Fast(loc) => loc,
    };
    let mut values = [0u32; 4];
    for (index, slot) in values.iter_mut().take(comps as usize).enumerate() {
        *slot = to_uint32(number_at(args, index + 1)?);
    }
    run_gl_fast(node_id, |gl| match comps {
        1 => gl.uniform_1uiv(loc, &values[..1]),
        2 => gl.uniform_2uiv(loc, &values[..2]),
        3 => gl.uniform_3uiv(loc, &values[..3]),
        _ => gl.uniform_4uiv(loc, &values[..4]),
    })
}

fn uniform_floats(node_id: u32, comps: u8, args: &[BoaValue], ctx: &mut Context) -> Option<()> {
    let loc = match fast_location(node_id, args, 0, ctx) {
        Loc::NoOp => return Some(()),
        Loc::Slow => return None,
        Loc::Fast(loc) => loc,
    };
    let offset = src_offset_arg(args, 2)?;
    let length = src_length_arg(args, 3)?;
    let mut inline = [0.0f32; 16];
    if let Some(n) = collect_boa_f32_inline(args.get(1), ctx, offset, length, &mut inline) {
        return run_gl_fast(node_id, |gl| match comps {
            1 => gl.uniform1fv(loc, &inline[..n]),
            2 => gl.uniform2fv(loc, &inline[..n]),
            3 => gl.uniform3fv(loc, &inline[..n]),
            _ => gl.uniform4fv(loc, &inline[..n]),
        });
    }
    FLOAT_SCRATCH.with(|scratch| {
        let mut values = scratch.try_borrow_mut().ok()?;
        values.clear();
        let result = if collect_floats(args.get(1), ctx, offset, length, &mut values) {
            run_gl_fast(node_id, |gl| match comps {
                1 => gl.uniform1fv(loc, values.as_slice()),
                2 => gl.uniform2fv(loc, values.as_slice()),
                3 => gl.uniform3fv(loc, values.as_slice()),
                _ => gl.uniform4fv(loc, values.as_slice()),
            })
        } else {
            None
        };
        trim_scratch(&mut values);
        result
    })
}

fn uniform_ints(node_id: u32, comps: u8, args: &[BoaValue], ctx: &mut Context) -> Option<()> {
    let loc = match fast_location(node_id, args, 0, ctx) {
        Loc::NoOp => return Some(()),
        Loc::Slow => return None,
        Loc::Fast(loc) => loc,
    };
    let offset = src_offset_arg(args, 2)?;
    let length = src_length_arg(args, 3)?;
    INT_SCRATCH.with(|scratch| {
        let mut values = scratch.try_borrow_mut().ok()?;
        values.clear();
        let result = if collect_ints(args.get(1), ctx, offset, length, &mut values) {
            run_gl_fast(node_id, |gl| match comps {
                1 => gl.uniform1iv(loc, values.as_slice()),
                2 => gl.uniform2iv(loc, values.as_slice()),
                3 => gl.uniform3iv(loc, values.as_slice()),
                _ => gl.uniform4iv(loc, values.as_slice()),
            })
        } else {
            None
        };
        trim_scratch(&mut values);
        result
    })
}

fn uniform_uints(node_id: u32, comps: u8, args: &[BoaValue], ctx: &mut Context) -> Option<()> {
    let loc = match fast_location(node_id, args, 0, ctx) {
        Loc::NoOp => return Some(()),
        Loc::Slow => return None,
        Loc::Fast(loc) => loc,
    };
    let offset = src_offset_arg(args, 2)?;
    let length = src_length_arg(args, 3)?;
    UINT_SCRATCH.with(|scratch| {
        let mut values = scratch.try_borrow_mut().ok()?;
        values.clear();
        let result = if collect_uints(args.get(1), ctx, offset, length, &mut values) {
            run_gl_fast(node_id, |gl| match comps {
                1 => gl.uniform_1uiv(loc, values.as_slice()),
                2 => gl.uniform_2uiv(loc, values.as_slice()),
                3 => gl.uniform_3uiv(loc, values.as_slice()),
                _ => gl.uniform_4uiv(loc, values.as_slice()),
            })
        } else {
            None
        };
        trim_scratch(&mut values);
        result
    })
}

fn uniform_matrix(node_id: u32, dim: u8, args: &[BoaValue], ctx: &mut Context) -> Option<()> {
    let loc = match fast_location(node_id, args, 0, ctx) {
        Loc::NoOp => return Some(()),
        Loc::Slow => return None,
        Loc::Fast(loc) => loc,
    };
    let transpose = bool_at(args, 1);
    let offset = src_offset_arg(args, 3)?;
    let length = src_length_arg(args, 4)?;
    let mut inline = [0.0f32; 16];
    if let Some(n) = collect_boa_f32_inline(args.get(2), ctx, offset, length, &mut inline) {
        return run_gl_fast(node_id, |gl| match dim {
            2 => gl.uniform_matrix2fv(loc, transpose, &inline[..n]),
            3 => gl.uniform_matrix3fv(loc, transpose, &inline[..n]),
            _ => gl.uniform_matrix4fv(loc, transpose, &inline[..n]),
        });
    }
    FLOAT_SCRATCH.with(|scratch| {
        let mut values = scratch.try_borrow_mut().ok()?;
        values.clear();
        let result = if collect_floats(args.get(2), ctx, offset, length, &mut values) {
            run_gl_fast(node_id, |gl| match dim {
                2 => gl.uniform_matrix2fv(loc, transpose, values.as_slice()),
                3 => gl.uniform_matrix3fv(loc, transpose, values.as_slice()),
                _ => gl.uniform_matrix4fv(loc, transpose, values.as_slice()),
            })
        } else {
            None
        };
        trim_scratch(&mut values);
        result
    })
}

// The backing ArrayBuffer and byte window of a Boa typed array or ArrayBuffer, with the
// element width `srcOffset`/`srcLength` count in. None for any other value, which takes
// the generic bridge.
fn boa_buffer_window(obj: &JsObject, ctx: &mut Context) -> Option<(BoaValue, usize, usize, usize)> {
    if let Ok(array) = JsTypedArray::from_object(obj.clone()) {
        let per = match array.kind()? {
            TypedArrayKind::Int8 | TypedArrayKind::Uint8 | TypedArrayKind::Uint8Clamped => 1,
            TypedArrayKind::Int16 | TypedArrayKind::Uint16 => 2,
            TypedArrayKind::Int32 | TypedArrayKind::Uint32 | TypedArrayKind::Float32 => 4,
            TypedArrayKind::BigInt64 | TypedArrayKind::BigUint64 | TypedArrayKind::Float64 => 8,
        };
        let buffer = array.buffer(ctx).ok()?;
        let offset = array.byte_offset(ctx).ok()?;
        let length = array.byte_length(ctx).ok()?;
        return Some((buffer, offset, length, per));
    }
    let buffer = JsArrayBuffer::from_object(obj.clone()).ok()?;
    let length = buffer.byte_length();
    Some((BoaValue::from(buffer), 0, length, 1))
}

fn v8_typed_view_window(v8: &JsValue) -> Option<(JsValue, usize, usize, usize)> {
    if !js_sys::ArrayBuffer::is_view(v8) {
        return None;
    }
    let obj: &js_sys::Object = v8.unchecked_ref();
    let proto: JsValue = js_sys::Object::get_prototype_of(v8).into();
    with_v8_typed_meta(|meta| {
        if js_sys::Object::has_own(obj, &meta.buffer_key)
            || js_sys::Object::has_own(obj, &meta.byte_offset_key)
            || js_sys::Object::has_own(obj, &meta.byte_length_key)
        {
            return None;
        }
        if proto == meta.f32_proto {
            let a = v8.dyn_ref::<js_sys::Float32Array>()?;
            return Some((
                a.buffer().into(),
                a.byte_offset() as usize,
                a.byte_length() as usize,
                4,
            ));
        }
        if proto == meta.u8_proto {
            let a = v8.dyn_ref::<js_sys::Uint8Array>()?;
            return Some((
                a.buffer().into(),
                a.byte_offset() as usize,
                a.byte_length() as usize,
                1,
            ));
        }
        if proto == meta.u16_proto {
            let a = v8.dyn_ref::<js_sys::Uint16Array>()?;
            return Some((
                a.buffer().into(),
                a.byte_offset() as usize,
                a.byte_length() as usize,
                2,
            ));
        }
        if proto == meta.i32_proto {
            let a = v8.dyn_ref::<js_sys::Int32Array>()?;
            return Some((
                a.buffer().into(),
                a.byte_offset() as usize,
                a.byte_length() as usize,
                4,
            ));
        }
        if proto == meta.u32_proto {
            let a = v8.dyn_ref::<js_sys::Uint32Array>()?;
            return Some((
                a.buffer().into(),
                a.byte_offset() as usize,
                a.byte_length() as usize,
                4,
            ));
        }
        if proto == meta.i16_proto {
            let a = v8.dyn_ref::<js_sys::Int16Array>()?;
            return Some((
                a.buffer().into(),
                a.byte_offset() as usize,
                a.byte_length() as usize,
                2,
            ));
        }
        if proto == meta.i8_proto {
            let a = v8.dyn_ref::<js_sys::Int8Array>()?;
            return Some((
                a.buffer().into(),
                a.byte_offset() as usize,
                a.byte_length() as usize,
                1,
            ));
        }
        if proto == meta.u8c_proto {
            let a = v8.dyn_ref::<js_sys::Uint8ClampedArray>()?;
            return Some((
                a.buffer().into(),
                a.byte_offset() as usize,
                a.byte_length() as usize,
                1,
            ));
        }
        if proto == meta.f64_proto {
            let a = v8.dyn_ref::<js_sys::Float64Array>()?;
            return Some((
                a.buffer().into(),
                a.byte_offset() as usize,
                a.byte_length() as usize,
                8,
            ));
        }
        None
    })
}

fn v8_buffer_sub_data(
    node_id: u32,
    target: u32,
    offset: usize,
    data: &JsObject,
    elem_offset: usize,
    elem_count: Option<usize>,
    ctx: &mut Context,
) -> Option<()> {
    let handle = bridged_v8_handle(data, ctx)?;
    let v8 = get_v8(handle);
    BYTE_SCRATCH.with(|scratch| {
        let mut bytes = scratch.try_borrow_mut().ok()?;
        bytes.clear();
        let copied = with_v8_quiet(ctx, || {
            let (buffer, view_offset, view_len, per) = v8_typed_view_window(&v8)?;
            let shift = match per {
                1 => 0,
                2 => 1,
                4 => 2,
                8 => 3,
                _ => return None,
            };
            let available = (view_len >> shift).saturating_sub(elem_offset);
            let take = elem_count.map_or(available, |count| count.min(available));
            let start = view_offset.checked_add(elem_offset.checked_mul(per)?)?;
            let take_bytes = take.checked_mul(per)?;
            if take_bytes > MAX_FASTPATH_BUFFER_BYTES {
                return None;
            }
            let start_u32 = u32::try_from(start).ok()?;
            let len_u32 = u32::try_from(take_bytes).ok()?;
            if take_bytes > 0 {
                let view = js_sys::Uint8Array::new_with_byte_offset_and_length(
                    &buffer, start_u32, len_u32,
                );
                if view.length() as usize != take_bytes {
                    return None;
                }
                bytes.resize(take_bytes, 0);
                view.copy_to(&mut bytes[..take_bytes]);
            }
            Some(())
        });
        let result = copied.and_then(|()| {
            run_gl_fast(node_id, |gl| {
                gl.buffer_sub_data(target, offset, bytes.as_slice())
            })
        });
        trim_scratch(&mut bytes);
        result
    })
}

// `bufferSubData` straight from a Boa or bridged V8 view's bytes: no V8 command-buffer
// bounce or epoch bump. A missing or exotic source falls back to the generic bridge.
#[inline(never)]
fn buffer_sub_data(node_id: u32, args: &[BoaValue], ctx: &mut Context) -> Option<()> {
    let target = u32_at(args, 0)?;
    let offset = to_int32(number_at(args, 1)?).max(0) as usize;
    let data = args.get(2)?.as_object()?;
    let elem_offset = src_offset_arg(args, 3)?;
    let elem_count = src_length_arg(args, 4)?;
    let Some((buffer, view_offset, view_len, per)) = boa_buffer_window(&data, ctx) else {
        return v8_buffer_sub_data(node_id, target, offset, &data, elem_offset, elem_count, ctx);
    };
    let bytes = JsArrayBuffer::from_object(buffer.as_object()?.clone()).ok()?;
    let bytes = bytes.data()?;
    let shift = match per {
        1 => 0,
        2 => 1,
        4 => 2,
        8 => 3,
        _ => return None,
    };
    let available = (view_len >> shift).saturating_sub(elem_offset);
    let take = elem_count.map_or(available, |count| count.min(available));
    let start = view_offset.checked_add(elem_offset.checked_mul(per)?)?;
    let end = start.checked_add(take.checked_mul(per)?)?;
    let slice = bytes.get(start..end)?;
    run_gl_fast(node_id, |gl| gl.buffer_sub_data(target, offset, slice))
}

#[inline(never)]
fn draw_arrays_instanced(node_id: u32, args: &[BoaValue]) -> Option<()> {
    let mode = u32_at(args, 0)?;
    let first = to_int32(number_at(args, 1)?);
    let count = to_int32(number_at(args, 2)?);
    let instances = to_int32(number_at(args, 3)?);
    run_gl_fast(node_id, |gl| {
        gl.draw_arrays_instanced(mode, first, count, instances)
    })
}

#[inline(never)]
fn draw_elements_instanced(node_id: u32, args: &[BoaValue]) -> Option<()> {
    let mode = u32_at(args, 0)?;
    let count = to_int32(number_at(args, 1)?);
    let ty = u32_at(args, 2)?;
    let offset = u32_at(args, 3)? as usize;
    let instances = to_int32(number_at(args, 4)?);
    run_gl_fast(node_id, |gl| {
        gl.draw_elements_instanced(mode, count, ty, offset, instances)
    })
}

#[inline(never)]
#[cfg_attr(hotpath_wasm, hotpath::measure)]
fn run_op(node_id: u32, op: u8, args: &[BoaValue], ctx: &mut Context) -> Option<()> {
    match op {
        OP_ENABLE => {
            let cap = u32_at(args, 0)?;
            run_gl_fast(node_id, |gl| gl.enable(cap))
        }
        OP_DISABLE => {
            let cap = u32_at(args, 0)?;
            run_gl_fast(node_id, |gl| gl.disable(cap))
        }
        OP_VIEWPORT => {
            let x = to_int32(number_at(args, 0)?);
            let y = to_int32(number_at(args, 1)?);
            let width = to_int32(number_at(args, 2)?);
            let height = to_int32(number_at(args, 3)?);
            run_gl_fast(node_id, |gl| gl.viewport(x, y, width, height))
        }
        OP_SCISSOR => {
            let x = to_int32(number_at(args, 0)?);
            let y = to_int32(number_at(args, 1)?);
            let width = to_int32(number_at(args, 2)?);
            let height = to_int32(number_at(args, 3)?);
            run_gl_fast(node_id, |gl| gl.scissor(x, y, width, height))
        }
        OP_COLOR_MASK => {
            let red = bool_at(args, 0);
            let green = bool_at(args, 1);
            let blue = bool_at(args, 2);
            let alpha = bool_at(args, 3);
            run_gl_fast(node_id, |gl| gl.color_mask(red, green, blue, alpha))
        }
        OP_DEPTH_MASK => {
            let flag = bool_at(args, 0);
            run_gl_fast(node_id, |gl| gl.depth_mask(flag))
        }
        OP_DEPTH_FUNC => {
            let func = u32_at(args, 0)?;
            run_gl_fast(node_id, |gl| gl.depth_func(func))
        }
        OP_BLEND_FUNC => {
            let sfactor = u32_at(args, 0)?;
            let dfactor = u32_at(args, 1)?;
            run_gl_fast(node_id, |gl| gl.blend_func(sfactor, dfactor))
        }
        OP_BLEND_FUNC_SEPARATE => {
            let src_rgb = u32_at(args, 0)?;
            let dst_rgb = u32_at(args, 1)?;
            let src_alpha = u32_at(args, 2)?;
            let dst_alpha = u32_at(args, 3)?;
            run_gl_fast(node_id, |gl| {
                gl.blend_func_separate(src_rgb, dst_rgb, src_alpha, dst_alpha)
            })
        }
        OP_BLEND_EQUATION => {
            let mode = u32_at(args, 0)?;
            run_gl_fast(node_id, |gl| gl.blend_equation(mode))
        }
        OP_BLEND_EQUATION_SEPARATE => {
            let rgb = u32_at(args, 0)?;
            let alpha = u32_at(args, 1)?;
            run_gl_fast(node_id, |gl| gl.blend_equation_separate(rgb, alpha))
        }
        OP_CULL_FACE => {
            let mode = u32_at(args, 0)?;
            run_gl_fast(node_id, |gl| gl.cull_face(mode))
        }
        OP_FRONT_FACE => {
            let mode = u32_at(args, 0)?;
            run_gl_fast(node_id, |gl| gl.front_face(mode))
        }
        OP_CLEAR => {
            let mask = u32_at(args, 0)?;
            run_gl_fast(node_id, |gl| gl.clear(mask))
        }
        OP_DRAW_ARRAYS => {
            let mode = u32_at(args, 0)?;
            let first = to_int32(number_at(args, 1)?);
            let count = to_int32(number_at(args, 2)?);
            run_gl_fast(node_id, |gl| gl.draw_arrays(mode, first, count))
        }
        OP_DRAW_ELEMENTS => {
            let mode = u32_at(args, 0)?;
            let count = to_int32(number_at(args, 1)?);
            let ty = u32_at(args, 2)?;
            let offset = u32_at(args, 3)? as usize;
            run_gl_fast(node_id, |gl| gl.draw_elements(mode, count, ty, offset))
        }
        OP_DRAW_ARRAYS_INSTANCED => draw_arrays_instanced(node_id, args),
        OP_DRAW_ELEMENTS_INSTANCED => draw_elements_instanced(node_id, args),
        OP_UNIFORM1F => scalar_f32(node_id, 1, args, ctx),
        OP_UNIFORM2F => scalar_f32(node_id, 2, args, ctx),
        OP_UNIFORM3F => scalar_f32(node_id, 3, args, ctx),
        OP_UNIFORM4F => scalar_f32(node_id, 4, args, ctx),
        OP_UNIFORM1I => scalar_i32(node_id, 1, args, ctx),
        OP_UNIFORM2I => scalar_i32(node_id, 2, args, ctx),
        OP_UNIFORM3I => scalar_i32(node_id, 3, args, ctx),
        OP_UNIFORM4I => scalar_i32(node_id, 4, args, ctx),
        OP_UNIFORM1UI => scalar_u32(node_id, 1, args, ctx),
        OP_UNIFORM2UI => scalar_u32(node_id, 2, args, ctx),
        OP_UNIFORM3UI => scalar_u32(node_id, 3, args, ctx),
        OP_UNIFORM4UI => scalar_u32(node_id, 4, args, ctx),
        OP_UNIFORM1FV => uniform_floats(node_id, 1, args, ctx),
        OP_UNIFORM2FV => uniform_floats(node_id, 2, args, ctx),
        OP_UNIFORM3FV => uniform_floats(node_id, 3, args, ctx),
        OP_UNIFORM4FV => uniform_floats(node_id, 4, args, ctx),
        OP_UNIFORM1IV => uniform_ints(node_id, 1, args, ctx),
        OP_UNIFORM2IV => uniform_ints(node_id, 2, args, ctx),
        OP_UNIFORM3IV => uniform_ints(node_id, 3, args, ctx),
        OP_UNIFORM4IV => uniform_ints(node_id, 4, args, ctx),
        OP_UNIFORM1UIV => uniform_uints(node_id, 1, args, ctx),
        OP_UNIFORM2UIV => uniform_uints(node_id, 2, args, ctx),
        OP_UNIFORM3UIV => uniform_uints(node_id, 3, args, ctx),
        OP_UNIFORM4UIV => uniform_uints(node_id, 4, args, ctx),
        OP_UNIFORM_MATRIX2FV => uniform_matrix(node_id, 2, args, ctx),
        OP_UNIFORM_MATRIX3FV => uniform_matrix(node_id, 3, args, ctx),
        OP_UNIFORM_MATRIX4FV => uniform_matrix(node_id, 4, args, ctx),
        OP_USE_PROGRAM => {
            let program = handle_id(node_id, args, 0, KIND_PROGRAM, ctx)?;
            run_gl_fast(node_id, |gl| gl.use_program(program as u32))
        }
        OP_ACTIVE_TEXTURE => {
            let unit = u32_at(args, 0)?;
            run_gl_fast(node_id, |gl| gl.active_texture(unit))
        }
        OP_BIND_BUFFER => {
            let target = u32_at(args, 0)?;
            // Every other target keeps its binding in the shim's shadow, which only a
            // slow-path call may update.
            if target != constants::ARRAY_BUFFER && target != constants::ELEMENT_ARRAY_BUFFER {
                return None;
            }
            let buffer = handle_id(node_id, args, 1, KIND_BUFFER, ctx)?;
            run_gl_fast(node_id, |gl| gl.bind_buffer(target, buffer as u32))
        }
        OP_BIND_TEXTURE => {
            let target = u32_at(args, 0)?;
            let texture = handle_id(node_id, args, 1, KIND_TEXTURE, ctx)?;
            run_gl_fast(node_id, |gl| gl.bind_texture(target, texture as u32))
        }
        OP_BUFFER_SUB_DATA => buffer_sub_data(node_id, args, ctx),
        OP_BIND_VERTEX_ARRAY => {
            let vao = handle_id(node_id, args, 0, KIND_VERTEX_ARRAY, ctx)?;
            run_gl_fast(node_id, |gl| gl.bind_vertex_array(vao as u32))
        }
        OP_ENABLE_VERTEX_ATTRIB_ARRAY => {
            let index = u32_at(args, 0)?;
            run_gl_fast(node_id, |gl| gl.enable_vertex_attrib_array(index))
        }
        OP_DISABLE_VERTEX_ATTRIB_ARRAY => {
            let index = u32_at(args, 0)?;
            run_gl_fast(node_id, |gl| gl.disable_vertex_attrib_array(index))
        }
        OP_VERTEX_ATTRIB_POINTER => {
            let index = u32_at(args, 0)?;
            let size = to_int32(number_at(args, 1)?);
            let ty = u32_at(args, 2)?;
            let normalized = bool_at(args, 3);
            let stride = to_int32(number_at(args, 4)?);
            let offset = to_int32(number_at(args, 5)?).max(0) as usize;
            run_gl_fast(node_id, |gl| {
                gl.vertex_attrib_pointer(index, size, ty, normalized, stride, offset)
            })
        }
        OP_VERTEX_ATTRIB_DIVISOR => {
            let index = u32_at(args, 0)?;
            let divisor = u32_at(args, 1)?;
            run_gl_fast(node_id, |gl| gl.vertex_attrib_divisor(index, divisor))
        }
        OP_VERTEX_ATTRIB_I_POINTER => {
            let index = u32_at(args, 0)?;
            let size = to_int32(number_at(args, 1)?);
            let ty = u32_at(args, 2)?;
            let stride = to_int32(number_at(args, 3)?);
            let offset = to_int32(number_at(args, 4)?).max(0) as usize;
            run_gl_fast(node_id, |gl| {
                gl.vertex_attrib_i_pointer(index, size, ty, stride, offset)
            })
        }
        _ => None,
    }
}
