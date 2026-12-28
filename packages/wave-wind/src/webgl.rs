// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! WebGL 1 and WebGL 2 bindings over `kitesurf_webgl`: context lifecycle, Wind byte access,
//! opaque handle wrappers, parameter conversion, and KSC0 canvas image extraction.

mod buffers_shaders;
mod constants;
mod state_ops;
mod textures_fbos_draw;

use std::cell::RefCell;

use kitesurf_webgl::gl::{ContextConfig, GlContext, GlQuality, ParameterValue};
use kitesurf_webgl::shader::gale::CompiledFragShader;
use kitesurf_webgl::shader::ir::GlApi;
use kitesurf_webgl::target::MAX_TARGET_DIM;
use markup5ever::LocalName;
use rustc_hash::{FxHashMap, FxHashSet};
use wave_dom::NodeId;
use wave_layout::geometry::PhysicalRect;
use wind::builtins::typed_array::view::{buffer_byte_len, view_parts, write_view_bytes};
use wind::error::JsError;
use wind::heap::{ObjHeader, ObjectKind, SlabClass};
use wind::host::{HostHooks, PropDesc};
use wind::realm::{
    TYPED_BIGINT64, TYPED_BIGUINT64, TYPED_DATA_VIEW, TYPED_FLOAT16, TYPED_FLOAT32, TYPED_FLOAT64,
    TYPED_INT8, TYPED_INT16, TYPED_INT32, TYPED_UINT8, TYPED_UINT8_CLAMPED, TYPED_UINT16,
    TYPED_UINT32,
};
use wind::value::{ObjectId, Value};
use wind::vm::{NativeFnPtr, Vm, get_element, set_element};

use crate::state::{
    WaveWindState, install_accessor, install_ctor, install_data, install_method, make_js_array,
    make_proto, type_error, with_state, with_state_mut,
};
use crate::strings::{intern_js_str, with_js_str};
use crate::traits::{WaveElement, WavePage};

const DEFAULT_CANVAS_WIDTH: u32 = 300;
const DEFAULT_CANVAS_HEIGHT: u32 = 150;
const WEBGL_MAX_MEMORY_BYTES: usize = 76 * 1024 * 1024;
const WEBGL_ISOLATE_MAX_MEMORY_BYTES: usize = 88 * 1024 * 1024;
const WEBGL_IMAGE_FORMAT_RGBA8: u8 = 0;
const WEBGL_IMAGE_FORMAT_KSQ2: u8 = 5;
const KSQ2_MAGIC: &[u8; 4] = b"KSQ2";
const CANVAS_HASH_MIX: u64 = 0x9E37_79B9_7F4A_7C15;

const HANDLE_CTORS: [&str; 15] = [
    "WebGLBuffer",
    "WebGLTexture",
    "WebGLShader",
    "WebGLProgram",
    "WebGLFramebuffer",
    "WebGLRenderbuffer",
    "WebGLVertexArrayObject",
    "WebGLUniformLocation",
    "WebGLActiveInfo",
    "WebGLShaderPrecisionFormat",
    "WebGLSampler",
    "WebGLSync",
    "WebGLQuery",
    "WebGLTransformFeedback",
    "WebGLContextEvent",
];

struct CachedFrame {
    width: u32,
    height: u32,
    hash: u64,
    format: u8,
    bytes: Vec<u8>,
}

struct ContextEntry {
    ctx: GlContext,
    is_webgl2: bool,
    premultiplied_alpha: bool,
    last_hash: Option<u64>,
    cached_frame: Option<CachedFrame>,
    frame_gen: u64,
    seq: u64,
}

#[derive(Default)]
struct WebGlRegistry {
    contexts: FxHashMap<u32, ContextEntry>,
    next_seq: u64,
}

impl WebGlRegistry {
    fn insert_context(&mut self, node_raw: u32, entry: ContextEntry) {
        let new_bytes = entry.ctx.memory_used_bytes();
        let mut total: usize = self
            .contexts
            .values()
            .map(|item| item.ctx.memory_used_bytes())
            .sum();
        while total.saturating_add(new_bytes) > WEBGL_ISOLATE_MAX_MEMORY_BYTES {
            let Some(oldest) = self.oldest_node() else {
                break;
            };
            let Some(removed) = self.contexts.remove(&oldest) else {
                break;
            };
            total = total.saturating_sub(removed.ctx.memory_used_bytes());
        }
        self.contexts.insert(node_raw, entry);
    }

    fn oldest_node(&self) -> Option<u32> {
        self.contexts
            .iter()
            .min_by_key(|(_, entry)| entry.seq)
            .map(|(&node_raw, _)| node_raw)
    }
}

thread_local! {
    static WEBGL_REGISTRY: RefCell<WebGlRegistry> = RefCell::new(WebGlRegistry::default());
}

#[derive(Default)]
struct GaleRegistry {
    slots: FxHashMap<String, (u32, u8, u16, bool)>,
    emitted_seen: FxHashSet<String>,
    pending_emits: Vec<(String, u8, u16, bool, Vec<u8>)>,
    attached_count: u32,
}

thread_local! {
    static GALE_REGISTRY: RefCell<GaleRegistry> = RefCell::new(GaleRegistry::default());
}

const GALE_BASE64_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Registers a Gale `__indirect_function_table` slot for a 32-byte program digest.
pub fn register_gale_slot(
    digest_hex: String,
    slot: u32,
    inputs: u8,
    uniforms: u16,
    has_discard: bool,
) -> bool {
    if slot == 0 || digest_hex.is_empty() {
        return false;
    }
    GALE_REGISTRY.with(|cell| {
        cell.borrow_mut()
            .slots
            .insert(digest_hex, (slot, inputs, uniforms, has_discard));
        true
    })
}

/// Drains the emitted Gale shader modules as a JSON array with base64 Wasm bytes.
pub fn take_gale_emitted_json() -> String {
    harvest_spec_variants();
    let entries = GALE_REGISTRY.with(|cell| std::mem::take(&mut cell.borrow_mut().pending_emits));
    let mut out = String::from("[");
    for (index, (digest, inputs, uniforms, has_discard, wasm)) in entries.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str("{\"digest\":");
        push_json_text(&mut out, digest);
        // Bit 8 of `inputs` carries `has_discard` so worker.js forwards it untouched.
        let encoded_inputs = u32::from(*inputs) | (u32::from(*has_discard) << 8);
        out.push_str(&format!(
            ",\"inputs\":{},\"uniforms\":{},\"hasDiscard\":{},\"wasmBase64\":\"{}\"}}",
            encoded_inputs,
            uniforms,
            has_discard,
            gale_base64_encode(wasm)
        ));
    }
    out.push(']');
    out
}

/// Returns `{"slots":S,"attached":A,"emitted":E}` counters for diagnostics.
pub fn gale_stats_json() -> String {
    GALE_REGISTRY.with(|cell| {
        let registry = cell.borrow();
        format!(
            "{{\"slots\":{},\"attached\":{},\"emitted\":{}}}",
            registry.slots.len(),
            registry.attached_count,
            registry.emitted_seen.len()
        )
    })
}

/// Attaches the kernel registered under `key` with `attach`; true when `key` was registered.
fn attach_registered(key: &str, attach: impl FnOnce(CompiledFragShader) -> bool) -> bool {
    let registered = GALE_REGISTRY.with(|cell| cell.borrow().slots.get(key).copied());
    let Some((slot, inputs, uniforms, has_discard)) = registered else {
        return false;
    };
    let compiled = unsafe {
        crate::webgl_gale::compiled_frag_shader_from_table_index(
            slot,
            inputs,
            uniforms,
            has_discard,
            false,
        )
    };
    if compiled.is_some_and(attach) {
        GALE_REGISTRY.with(|cell| cell.borrow_mut().attached_count += 1);
    }
    true
}

/// Attaches a registered Gale kernel or queues a newly emitted module after a link.
pub(super) fn on_program_linked(ctx: &mut GlContext, prog: u32) {
    let Some(digest) = ctx.program_digest(prog) else {
        return;
    };
    let key = digest_hex(&digest);
    if attach_registered(&key, |shader| ctx.attach_compiled_fs(prog, shader)) {
        return;
    }
    let seen = GALE_REGISTRY.with(|cell| cell.borrow().emitted_seen.contains(&key));
    if seen {
        return;
    }
    let Some(emitted) = ctx.emit_program_wasm(prog) else {
        return;
    };
    queue_gale_emitted(key, emitted);
}

/// Queues an emitted Gale module once per digest, unless its slot is already registered.
fn queue_gale_emitted(key: String, emitted: kitesurf_webgl::shader::gale::EmittedShaderModule) {
    GALE_REGISTRY.with(|cell| {
        let mut registry = cell.borrow_mut();
        if registry.slots.contains_key(&key) || registry.emitted_seen.contains(&key) {
            return;
        }
        registry.emitted_seen.insert(key.clone());
        registry.pending_emits.push((
            key,
            emitted.inputs,
            emitted.uniforms,
            emitted.has_discard,
            emitted.wasm_bytes,
        ));
    });
}

/// Attaches a registered Gale kernel to one specialized fragment variant.
fn attach_registered_variant(ctx: &mut GlContext, prog: u32, digest: [u8; 32]) {
    let key = digest_hex(&digest);
    attach_registered(&key, |shader| {
        ctx.attach_compiled_fs_variant(prog, digest, shader)
    });
}

/// Attaches already-registered specialized variants and queues new ones for emission.
fn harvest_spec_variants() {
    WEBGL_REGISTRY.with(|cell| {
        let mut registry = cell.borrow_mut();
        for entry in registry.contexts.values_mut() {
            for prog in entry.ctx.linked_program_ids() {
                for digest in entry.ctx.spec_variant_digests(prog) {
                    attach_registered_variant(&mut entry.ctx, prog, digest);
                }
                for emitted in entry.ctx.emit_spec_variants(prog) {
                    let key = digest_hex(&emitted.program_digest);
                    queue_gale_emitted(key, emitted);
                }
            }
        }
    });
}

/// Reattaches registered Gale kernels to every linked program in every live GL context.
pub fn reattach_all_gale_shaders() -> u32 {
    let before = GALE_REGISTRY.with(|cell| cell.borrow().attached_count);
    WEBGL_REGISTRY.with(|cell| {
        let mut registry = cell.borrow_mut();
        for entry in registry.contexts.values_mut() {
            for prog in entry.ctx.linked_program_ids() {
                on_program_linked(&mut entry.ctx, prog);
                for digest in entry.ctx.spec_variant_digests(prog) {
                    attach_registered_variant(&mut entry.ctx, prog, digest);
                }
            }
        }
    });
    let after = GALE_REGISTRY.with(|cell| cell.borrow().attached_count);
    after.saturating_sub(before)
}

fn push_json_text(out: &mut String, text: &str) {
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

fn gale_base64_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(*chunk.get(1).unwrap_or(&0));
        let b2 = u32::from(*chunk.get(2).unwrap_or(&0));
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(GALE_BASE64_ALPHABET[((triple >> 18) & 0x3F) as usize] as char);
        out.push(GALE_BASE64_ALPHABET[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(GALE_BASE64_ALPHABET[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(GALE_BASE64_ALPHABET[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn digest_hex(digest: &[u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for &byte in digest {
        out.push(HEX[usize::from(byte >> 4)] as char);
        out.push(HEX[usize::from(byte & 0x0F)] as char);
    }
    out
}

struct ContextAttrs {
    alpha: bool,
    depth: bool,
    stencil: bool,
    antialias: bool,
    premultiplied_alpha: bool,
    preserve_drawing_buffer: bool,
}

/// Installs WebGL prototypes, constructors, handle wrappers, and all method tables.
pub fn install_webgl(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let gl1_proto = make_proto(vm, None);
    let gl2_proto = make_proto(vm, Some(gl1_proto));
    declare_hidden_proto(vm, "__ks_gl1_proto", gl1_proto);
    declare_hidden_proto(vm, "__ks_gl2_proto", gl2_proto);
    install_accessor(vm, host, gl1_proto, "canvas", Some(gl_canvas_get), None);
    install_accessor(
        vm,
        host,
        gl1_proto,
        "drawingBufferWidth",
        Some(drawing_buffer_width_get),
        None,
    );
    install_accessor(
        vm,
        host,
        gl1_proto,
        "drawingBufferHeight",
        Some(drawing_buffer_height_get),
        None,
    );
    install_accessor(
        vm,
        host,
        gl1_proto,
        "drawingBufferColorSpace",
        Some(drawing_buffer_color_space_get),
        None,
    );
    let gl1_ctor = install_ctor(
        vm,
        host,
        "WebGLRenderingContext",
        gl1_proto,
        illegal_constructor,
    );
    let gl2_ctor = install_ctor(
        vm,
        host,
        "WebGL2RenderingContext",
        gl2_proto,
        illegal_constructor,
    );
    install_handle_ctors(vm, host);
    constants::install_constants(vm, host, gl1_ctor, gl1_proto, gl2_ctor, gl2_proto);
    state_ops::install_state_ops(vm, host, gl1_proto, gl2_proto);
    buffers_shaders::install_buffers_shaders(vm, host, gl1_proto, gl2_proto);
    textures_fbos_draw::install_textures_fbos_draw(vm, host, gl1_proto, gl2_proto);
}

fn install_handle_ctors(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    for name in HANDLE_CTORS {
        let proto = make_proto(vm, None);
        let _ = install_ctor(vm, host, name, proto, illegal_constructor);
        let hidden = format!("__ks_gl_handle_{name}");
        declare_hidden_proto(vm, &hidden, proto);
    }
}

fn illegal_constructor(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Err(type_error("Illegal constructor"))
}

fn gl_canvas_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    if ctx_node(vm, host, this).is_none() {
        return Err(type_error("Illegal invocation"));
    }
    Ok(get_internal(vm, host, this, "__ks_gl_canvas").unwrap_or(Value::NULL))
}

fn drawing_buffer_width_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let width = with_gl(vm, host, this, false, |ctx, _| ctx.logical_dimensions().0)
        .ok_or_else(|| type_error("Illegal invocation"))?;
    Ok(Value::from_u32(width))
}

fn drawing_buffer_height_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let height = with_gl(vm, host, this, false, |ctx, _| ctx.logical_dimensions().1)
        .ok_or_else(|| type_error("Illegal invocation"))?;
    Ok(Value::from_u32(height))
}

fn drawing_buffer_color_space_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    if ctx_node(vm, host, this).is_none() {
        return Err(type_error("Illegal invocation"));
    }
    Ok(str_value(vm, "srgb"))
}

/// Returns the canvas's WebGL context, or `null` when another context type owns the canvas.
pub fn get_or_create_context(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    canvas_val: Value,
    node: NodeId,
    is_webgl2: bool,
    attrs: Value,
) -> Result<Value, JsError> {
    let node_raw = node.raw();
    let existing = WEBGL_REGISTRY.with(|cell| {
        cell.borrow()
            .contexts
            .get(&node_raw)
            .map(|entry| entry.is_webgl2)
    });
    if let Some(existing_is_webgl2) = existing {
        if existing_is_webgl2 != is_webgl2 {
            return Ok(Value::NULL);
        }
        if let Some(cached) = get_internal(vm, host, canvas_val, "__ks_ctx_webgl")
            && cached.is_object()
        {
            return Ok(cached);
        }
        let ctx_val = wrap_context(vm, host, canvas_val, node_raw, is_webgl2);
        set_internal(vm, host, canvas_val, "__ks_ctx_webgl", ctx_val);
        return Ok(ctx_val);
    }
    Ok(create_gl_context(
        vm, host, canvas_val, node, is_webgl2, attrs,
    ))
}

fn create_gl_context(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    canvas_val: Value,
    node: NodeId,
    is_webgl2: bool,
    attrs: Value,
) -> Value {
    let parsed = parse_context_attrs(vm, host, attrs);
    let width = canvas_dimension(node, "width", DEFAULT_CANVAS_WIDTH).clamp(1, MAX_TARGET_DIM);
    let height = canvas_dimension(node, "height", DEFAULT_CANVAS_HEIGHT).clamp(1, MAX_TARGET_DIM);
    let config = ContextConfig {
        width,
        height,
        api: if is_webgl2 {
            GlApi::WebGl2
        } else {
            GlApi::WebGl1
        },
        depth: parsed.depth,
        stencil: parsed.stencil,
        alpha: parsed.alpha,
        premultiplied_alpha: parsed.premultiplied_alpha,
        preserve_drawing_buffer: parsed.preserve_drawing_buffer,
        max_memory_bytes: WEBGL_MAX_MEMORY_BYTES,
    };
    let Ok(mut ctx) = GlContext::new(config) else {
        return Value::NULL;
    };
    let mut quality = GlQuality::balanced();
    quality.bilinear_mipmaps = true;
    // Cap secondary 1024+ textures at 512 once past 16 MiB so Workers stays well under 128 MiB.
    quality.pressure_downscale_bytes = 16 * 1024 * 1024;
    // Pack 256x256+ opaque diffuse levels as RGB565 (2 B/px), halving their Wasm RAM.
    quality.pack_min_texels = 65_536;
    // Allow 2x2 VRS on GL_NEAREST textures on large targets (Minecraft-style scenes).
    quality.vrs_nearest = true;
    ctx.set_quality(quality);
    ctx.set_antialias(parsed.antialias);
    let node_raw = node.raw();
    let seq = WEBGL_REGISTRY.with(|cell| {
        let mut registry = cell.borrow_mut();
        registry.next_seq = registry.next_seq.wrapping_add(1);
        registry.next_seq
    });
    WEBGL_REGISTRY.with(|cell| {
        let entry = ContextEntry {
            ctx,
            is_webgl2,
            premultiplied_alpha: parsed.premultiplied_alpha,
            last_hash: None,
            cached_frame: None,
            frame_gen: 0,
            seq,
        };
        cell.borrow_mut().insert_context(node_raw, entry);
    });
    let ctx_val = wrap_context(vm, host, canvas_val, node_raw, is_webgl2);
    set_internal(vm, host, canvas_val, "__ks_ctx_webgl", ctx_val);
    ctx_val
}

fn parse_context_attrs(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, attrs: Value) -> ContextAttrs {
    ContextAttrs {
        alpha: attrs_bool(vm, host, attrs, "alpha", true),
        depth: attrs_bool(vm, host, attrs, "depth", true),
        stencil: attrs_bool(vm, host, attrs, "stencil", false),
        antialias: attrs_bool(vm, host, attrs, "antialias", true),
        premultiplied_alpha: attrs_bool(vm, host, attrs, "premultipliedAlpha", true),
        preserve_drawing_buffer: attrs_bool(vm, host, attrs, "preserveDrawingBuffer", false),
    }
}

fn attrs_bool(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    attrs: Value,
    name: &str,
    default: bool,
) -> bool {
    if !attrs.is_object() {
        return default;
    }
    match get_prop(vm, host, attrs, name) {
        Ok(value) if !value.is_undefined() => bool_of(vm, value),
        _ => default,
    }
}

fn canvas_dimension(node: NodeId, name: &str, default: u32) -> u32 {
    let local = LocalName::from(name);
    with_state(|state| {
        state
            .page
            .get_attribute(node, &local)
            .map(|(_, value)| value.to_owned())
    })
    .and_then(|value| value.trim().parse::<u32>().ok())
    .unwrap_or(default)
}

fn wrap_context(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    canvas_val: Value,
    node_raw: u32,
    is_webgl2: bool,
) -> Value {
    let proto_name = if is_webgl2 {
        "__ks_gl2_proto"
    } else {
        "__ks_gl1_proto"
    };
    let proto = hidden_proto(vm, proto_name).or_else(|| hidden_proto(vm, "__ks_gl1_proto"));
    let val = Value::from_object(make_object_with_proto(vm, proto));
    set_internal(
        vm,
        host,
        val,
        "__ks_gl_node",
        Value::from_i32(node_raw as i32),
    );
    set_internal(vm, host, val, "__ks_gl_is2", bool_value(is_webgl2));
    set_internal(vm, host, val, "__ks_gl_canvas", canvas_val);
    val
}

/// Resizes the node's WebGL drawing buffer, preserving its pixels when the size is unchanged.
pub fn resize_canvas(node: NodeId, width: u32, height: u32) {
    let target = (width.max(1), height.max(1));
    let node_raw = node.raw();
    WEBGL_REGISTRY.with(|cell| {
        let mut registry = cell.borrow_mut();
        let Some(entry) = registry.contexts.get_mut(&node_raw) else {
            return;
        };
        if entry.ctx.logical_dimensions() == target {
            return;
        }
        let _ = entry.ctx.resize(target.0, target.1);
        entry.last_hash = None;
        entry.cached_frame = None;
        entry.frame_gen = entry.frame_gen.wrapping_add(1);
    });
}

/// True while a live WebGL context exists for the node.
pub fn has_webgl_context(node_raw: u32) -> bool {
    WEBGL_REGISTRY.with(|cell| cell.borrow().contexts.contains_key(&node_raw))
}

/// Drops every WebGL context (called when a page is replaced).
pub fn clear_all_contexts() {
    WEBGL_REGISTRY.with(|cell| cell.borrow_mut().contexts.clear());
}

/// Extracts straight-alpha RGBA8 or KSQ2 bytes for every live WebGL canvas.
pub fn collect_canvas_images(page: &WavePage) -> Vec<(u32, u64, u32, u32, u8, Vec<u8>)> {
    WEBGL_REGISTRY.with(|cell| {
        let mut registry = cell.borrow_mut();
        let mut images = Vec::with_capacity(registry.contexts.len());
        for (&node_raw, entry) in registry.contexts.iter_mut() {
            apply_display_size(page, node_raw, &mut entry.ctx);
            let dirty = entry.ctx.take_dirty();
            let (width, height) = entry.ctx.dimensions();
            if !dirty
                && let Some((hash, cw, ch, format, bytes)) = cached_frame_for(entry, width, height)
            {
                entry.last_hash = Some(hash);
                images.push((node_raw, hash, cw, ch, format, bytes));
                continue;
            }
            entry.cached_frame = None;
            if dirty {
                entry.frame_gen = entry.frame_gen.wrapping_add(1);
            }
            let (width, height, rgba) =
                extract_straight_rgba8(&entry.ctx, entry.premultiplied_alpha);
            let hash = canvas_image_hash(node_raw, width, height, entry.frame_gen);
            let (format, bytes) = match encode_ksq2_rgba(&rgba, width, height) {
                Some(ksq2) => (WEBGL_IMAGE_FORMAT_KSQ2, ksq2),
                None => (WEBGL_IMAGE_FORMAT_RGBA8, rgba),
            };
            entry.last_hash = Some(hash);
            if bytes.len() <= 1024 * 1024 {
                entry.cached_frame = Some(CachedFrame {
                    width,
                    height,
                    hash,
                    format,
                    bytes: bytes.clone(),
                });
            }
            images.push((node_raw, hash, width, height, format, bytes));
        }
        images
    })
}

fn cached_frame_for(
    entry: &ContextEntry,
    width: u32,
    height: u32,
) -> Option<(u64, u32, u32, u8, Vec<u8>)> {
    let cached = entry.cached_frame.as_ref()?;
    if cached.width != width || cached.height != height {
        return None;
    }
    Some((
        cached.hash,
        cached.width,
        cached.height,
        cached.format,
        cached.bytes.clone(),
    ))
}

fn apply_display_size(page: &WavePage, node_raw: u32, ctx: &mut GlContext) {
    let Some((display_w, display_h)) = canvas_display_box(page, node_raw) else {
        return;
    };
    if display_w < 256 || display_h < 256 {
        return;
    }
    if ctx.get_context_attributes().preserve_drawing_buffer {
        return;
    }
    ctx.set_display_size(display_w, display_h);
}

fn canvas_display_box(page: &WavePage, node_raw: u32) -> Option<(u32, u32)> {
    let node = NodeId::from_raw(node_raw)?;
    let rect = page.layout.bounding_client_rect(node)?;
    if !rect.width.is_finite() || !rect.height.is_finite() {
        return None;
    }
    let width = rect.width.max(0.0).round() as u32;
    let height = rect.height.max(0.0).round() as u32;
    Some((width, height))
}

fn extract_straight_rgba8(ctx: &GlContext, premultiplied_alpha: bool) -> (u32, u32, Vec<u8>) {
    let (width, height) = ctx.dimensions();
    let mut rgba = ctx
        .copy_framebuffer_rgba8()
        .unwrap_or_else(|| ctx.framebuffer_rgba8().to_vec());
    if premultiplied_alpha && !is_all_opaque_rgba8(&rgba) {
        unpremultiply_alpha(&mut rgba);
    }
    (width, height, rgba)
}

/// Decodes a DOM image, canvas, or `ImageData` source into top-down RGBA8 pixels.
pub(super) fn decode_dom_image_rgba8(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    source: Value,
) -> Option<(u32, u32, Vec<u8>)> {
    let id = source.as_object()?;
    if let Some(node) = WaveWindState::unwrap_node(vm, source) {
        return decode_node_image_rgba8(node);
    }
    if matches!(
        vm.heap.kind_of(id),
        ObjectKind::TypedArray | ObjectKind::ArrayBuffer
    ) {
        return None;
    }
    decode_image_data_rgba8(vm, host, source)
}

fn decode_node_image_rgba8(node: NodeId) -> Option<(u32, u32, Vec<u8>)> {
    let tag = with_state(|s| s.page.local_name(node).map(|name| name.to_string()))?;
    match tag.as_str() {
        "canvas" => straight_canvas_rgba8(node.raw()),
        "img" => decode_img_node_rgba8(node),
        _ => None,
    }
}

fn straight_canvas_rgba8(node_raw: u32) -> Option<(u32, u32, Vec<u8>)> {
    WEBGL_REGISTRY
        .with(|cell| {
            let registry = cell.borrow();
            let entry = registry.contexts.get(&node_raw)?;
            Some(extract_straight_rgba8(
                &entry.ctx,
                entry.premultiplied_alpha,
            ))
        })
        .or_else(|| crate::dom_bindings::canvas2d::snapshot_2d_canvas_rgba8(node_raw))
}

fn decode_img_node_rgba8(node: NodeId) -> Option<(u32, u32, Vec<u8>)> {
    let (raw, resolved) = with_state(|s| {
        let (_, value) = s.page.get_attribute(node, &LocalName::from("src"))?;
        let raw = value.trim().to_owned();
        if raw.is_empty() {
            return None;
        }
        let resolved = crate::state::resolve_against(s.page.doc.base_url(), &raw);
        Some((raw, resolved))
    })?;
    let bytes = img_source_bytes(&raw, &resolved)?;
    decode_encoded_rgba8(&bytes)
}

fn img_source_bytes(raw: &str, resolved: &str) -> Option<Vec<u8>> {
    let from_store = with_state(|s| {
        let base = resolved.split_once('#').map_or(resolved, |(base, _)| base);
        let candidates = [resolved, base, raw];
        for url in candidates {
            let Some(&hash) = s.resources.image_by_url.get(url) else {
                continue;
            };
            let Some(asset) = s.resources.images.get(&hash) else {
                continue;
            };
            if !asset.bytes.is_empty() {
                return Some(asset.bytes.clone());
            }
        }
        for url in candidates {
            let Some(response) = s.preloaded_resources.get(url) else {
                continue;
            };
            if response.status < 400 && !response.body.is_empty() {
                return Some(response.body.clone());
            }
        }
        None
    });
    if from_store.is_some() {
        return from_store;
    }
    crate::state::decode_data_url(raw)
}

/// Decodes encoded image bytes to temporary RGBA8 pixels that drop after texture upload.
fn decode_encoded_rgba8(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let rgba = image::load_from_memory(bytes).ok()?.to_rgba8();
    let (width, height) = (rgba.width(), rgba.height());
    if width == 0 || height == 0 {
        return None;
    }
    Some((width, height, rgba.into_raw()))
}

fn decode_image_data_rgba8(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    source: Value,
) -> Option<(u32, u32, Vec<u8>)> {
    let width = image_data_dim(vm, host, source, "width")?;
    let height = image_data_dim(vm, host, source, "height")?;
    let data = get_prop(vm, host, source, "data").ok()?;
    if !data.is_object() {
        return None;
    }
    let bytes = read_buffer_bytes(vm, host, data, 0, 0)?;
    Some((width, height, bytes))
}

fn image_data_dim(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    source: Value,
    name: &str,
) -> Option<u32> {
    let value = get_prop(vm, host, source, name).ok()?;
    let dim = f64_to_u32(f64_of(vm, host, value));
    (dim > 0).then_some(dim)
}

fn is_all_opaque_rgba8(rgba: &[u8]) -> bool {
    const OPAQUE_PAIR: u64 = 0xFF00_0000_FF00_0000;
    let mut chunks = rgba.chunks_exact(8);
    for chunk in &mut chunks {
        let word = u64::from_le_bytes(chunk.try_into().expect("8-byte chunk"));
        if word & OPAQUE_PAIR != OPAQUE_PAIR {
            return false;
        }
    }
    let rest = chunks.remainder();
    rest.len().is_multiple_of(4) && rest.chunks_exact(4).all(|pixel| pixel[3] == 255)
}

fn unpremultiply_alpha(rgba: &mut [u8]) {
    for pixel in rgba.chunks_exact_mut(4) {
        let alpha = u32::from(pixel[3]);
        if alpha > 0 && alpha < 255 {
            for channel in &mut pixel[..3] {
                let value = (u32::from(*channel) * 255 + alpha / 2) / alpha;
                *channel = value.min(255) as u8;
            }
        }
    }
}

fn canvas_image_hash(node_raw: u32, width: u32, height: u32, frame_gen: u64) -> u64 {
    let mut hash = CANVAS_HASH_MIX;
    hash = (hash ^ u64::from(node_raw)).wrapping_mul(CANVAS_HASH_MIX);
    hash = (hash ^ u64::from(width)).wrapping_mul(CANVAS_HASH_MIX);
    hash = (hash ^ u64::from(height)).wrapping_mul(CANVAS_HASH_MIX);
    hash = (hash ^ frame_gen).wrapping_mul(CANVAS_HASH_MIX);
    hash ^= hash >> 32;
    if hash == 0 { 1 } else { hash }
}

/// Encodes RGBA8 as `KSQ2`, returning `None` when output exceeds 75% of raw size.
fn encode_ksq2_rgba(rgba: &[u8], width: u32, height: u32) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity((rgba.len() / 2).min(256 * 1024));
    encode_ksq2_rgba_into(rgba, width, height, &mut out).then_some(out)
}

#[inline]
fn ksq2_row_all_equal_px(row: &[u8], px: u32) -> bool {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use core::arch::wasm32::{i32x4_all_true, u32x4_eq, u32x4_splat, v128_load};
        let target = u32x4_splat(px);
        let chunks = row.len() / 16;
        let ptr = row.as_ptr();
        for i in 0..chunks {
            // SAFETY: i * 16 + 16 <= row.len().
            let v = unsafe { v128_load(ptr.add(i * 16).cast()) };
            if !i32x4_all_true(u32x4_eq(v, target)) {
                return false;
            }
        }
        let Some(tail) = row.get(chunks * 16..) else {
            return false;
        };
        let px_bytes = px.to_ne_bytes();
        for c in tail.chunks_exact(4) {
            if c != px_bytes {
                return false;
            }
        }
        true
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let px_bytes = px.to_ne_bytes();
        row.chunks_exact(4).all(|c| c == px_bytes)
    }
}

/// Restores `out` to `start` and reports the encode as failed.
#[inline]
fn ksq2_abort(out: &mut Vec<u8>, start: usize) -> bool {
    out.truncate(start);
    false
}

/// Appends one 8-byte quad pair, deduped to its top half when all four pixels match;
/// returns `None` when the rows do not hold a full quad at `x`.
#[inline]
fn ksq2_append_quad(row0: &[u8], row1: &[u8], x: usize, out: &mut Vec<u8>) -> Option<bool> {
    let top = row0.get(x..x + 8)?;
    let bot = row1.get(x..x + 8)?;
    let (tl, tr) = top.split_at_checked(4)?;
    let (bl, br) = bot.split_at_checked(4)?;
    if tl == tr && tl == bl && tl == br {
        out.extend_from_slice(tl);
        Some(true)
    } else {
        out.extend_from_slice(top);
        out.extend_from_slice(bot);
        Some(false)
    }
}

/// Encodes RGBA8 as 2x2 quad-dedup with solid 2-row band shortcut (`KSQ2`).
/// Returns `false` and restores `out` when output exceeds 75% of raw size.
#[inline(never)]
fn encode_ksq2_rgba_into(rgba: &[u8], width: u32, height: u32, out: &mut Vec<u8>) -> bool {
    let w = width as usize;
    let h = height as usize;
    if w < 2 || h < 2 {
        return false;
    }
    let expected = match w.checked_mul(h).and_then(|p| p.checked_mul(4)) {
        Some(n) => n,
        None => return false,
    };
    if rgba.len() != expected {
        return false;
    }
    let max_encoded = expected / 4 * 3;
    let start = out.len();
    out.extend_from_slice(KSQ2_MAGIC);
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());

    let row_stride = w * 4;
    let quad_rows = h / 2;
    let quad_cols = w / 2;
    let full_mask_bytes = quad_cols / 8;
    let tail_quads = quad_cols % 8;
    let mask_bytes = quad_cols.div_ceil(8);
    let odd_w = (w & 1) != 0;

    for qy in 0..quad_rows {
        if qy >= 16 {
            let raw_done = qy * 2 * row_stride;
            if out.len() - start > raw_done / 5 * 4 {
                out.truncate(start);
                return false;
            }
        }
        let Some(row0) = rgba.get((qy * 2) * row_stride..(qy * 2 + 1) * row_stride) else {
            return ksq2_abort(out, start);
        };
        let Some(row1) = rgba.get((qy * 2 + 1) * row_stride..(qy * 2 + 2) * row_stride) else {
            return ksq2_abort(out, start);
        };
        let Some(first) = row0.first_chunk::<4>() else {
            return ksq2_abort(out, start);
        };
        let first_px = u32::from_ne_bytes(*first);
        if ksq2_row_all_equal_px(row0, first_px) && ksq2_row_all_equal_px(row1, first_px) {
            out.push(0x00);
            out.extend_from_slice(first);
            if out.len() - start > max_encoded {
                out.truncate(start);
                return false;
            }
            continue;
        }
        out.push(0x01);
        let mask_pos = out.len();
        out.resize(mask_pos + mask_bytes, 0);

        for mb in 0..full_mask_bytes {
            let x_base = mb * 64;
            #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
            {
                use core::arch::wasm32::{
                    i32x4_bitmask, i32x4_shuffle, i64x2_shuffle, u32x4_eq, v128, v128_and,
                    v128_load, v128_store,
                };
                #[inline(always)]
                fn pair_mask(t: v128, b: v128) -> u8 {
                    let eq_v = u32x4_eq(t, b);
                    let eq_h = u32x4_eq(t, i32x4_shuffle::<1, 0, 3, 2>(t, t));
                    let m = i32x4_bitmask(v128_and(eq_v, eq_h));
                    ((m & 0b0011 == 0b0011) as u8) | (((m & 0b1100 == 0b1100) as u8) << 1)
                }
                // SAFETY: x_base + 64 <= full_mask_bytes * 64 <= quad_cols * 8 <= row_stride.
                let (t0, t1, t2, t3, b0, b1, b2, b3) = unsafe {
                    let p0 = row0.as_ptr().add(x_base);
                    let p1 = row1.as_ptr().add(x_base);
                    (
                        v128_load(p0.cast()),
                        v128_load(p0.add(16).cast()),
                        v128_load(p0.add(32).cast()),
                        v128_load(p0.add(48).cast()),
                        v128_load(p1.cast()),
                        v128_load(p1.add(16).cast()),
                        v128_load(p1.add(32).cast()),
                        v128_load(p1.add(48).cast()),
                    )
                };
                let mask = pair_mask(t0, b0)
                    | (pair_mask(t1, b1) << 2)
                    | (pair_mask(t2, b2) << 4)
                    | (pair_mask(t3, b3) << 6);
                if let Some(slot) = out.get_mut(mask_pos + mb) {
                    *slot = mask;
                }
                if mask == 0xFF {
                    let p0 = i32x4_shuffle::<0, 2, 4, 6>(t0, t1);
                    let p1 = i32x4_shuffle::<0, 2, 4, 6>(t2, t3);
                    out.reserve(32);
                    let cur = out.len();
                    // SAFETY: reserved 32 bytes; both v128_store writes initialize cur..cur+32.
                    unsafe {
                        let dst = out.as_mut_ptr().add(cur);
                        v128_store(dst.cast(), p0);
                        v128_store(dst.add(16).cast(), p1);
                        out.set_len(cur + 32);
                    }
                    continue;
                }
                if mask == 0x00 {
                    out.reserve(128);
                    let cur = out.len();
                    // SAFETY: reserved 128 bytes; 8 v128_store writes initialize cur..cur+128.
                    unsafe {
                        let dst = out.as_mut_ptr().add(cur);
                        v128_store(dst.cast(), i64x2_shuffle::<0, 2>(t0, b0));
                        v128_store(dst.add(16).cast(), i64x2_shuffle::<1, 3>(t0, b0));
                        v128_store(dst.add(32).cast(), i64x2_shuffle::<0, 2>(t1, b1));
                        v128_store(dst.add(48).cast(), i64x2_shuffle::<1, 3>(t1, b1));
                        v128_store(dst.add(64).cast(), i64x2_shuffle::<0, 2>(t2, b2));
                        v128_store(dst.add(80).cast(), i64x2_shuffle::<1, 3>(t2, b2));
                        v128_store(dst.add(96).cast(), i64x2_shuffle::<0, 2>(t3, b3));
                        v128_store(dst.add(112).cast(), i64x2_shuffle::<1, 3>(t3, b3));
                        out.set_len(cur + 128);
                    }
                    continue;
                }
                for k in 0..8 {
                    let x = x_base + k * 8;
                    if (mask >> k) & 1 != 0 {
                        let Some(src) = row0.get(x..x + 4) else {
                            return ksq2_abort(out, start);
                        };
                        out.extend_from_slice(src);
                    } else {
                        let Some(top) = row0.get(x..x + 8) else {
                            return ksq2_abort(out, start);
                        };
                        let Some(bot) = row1.get(x..x + 8) else {
                            return ksq2_abort(out, start);
                        };
                        out.extend_from_slice(top);
                        out.extend_from_slice(bot);
                    }
                }
            }
            #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
            {
                let mut mask = 0u8;
                for k in 0..8 {
                    let x = x_base + k * 8;
                    let Some(dedup) = ksq2_append_quad(row0, row1, x, out) else {
                        return ksq2_abort(out, start);
                    };
                    if dedup {
                        mask |= 1u8 << k;
                    }
                }
                if let Some(slot) = out.get_mut(mask_pos + mb) {
                    *slot = mask;
                }
            }
        }
        if tail_quads > 0 {
            let x_base = full_mask_bytes * 64;
            let mut mask = 0u8;
            for k in 0..tail_quads {
                let x = x_base + k * 8;
                let Some(dedup) = ksq2_append_quad(row0, row1, x, out) else {
                    return ksq2_abort(out, start);
                };
                if dedup {
                    mask |= 1u8 << k;
                }
            }
            if let Some(slot) = out.get_mut(mask_pos + full_mask_bytes) {
                *slot = mask;
            }
        }
        if odd_w {
            let Some(tail0) = row0.get(row_stride - 4..row_stride) else {
                return ksq2_abort(out, start);
            };
            let Some(tail1) = row1.get(row_stride - 4..row_stride) else {
                return ksq2_abort(out, start);
            };
            out.extend_from_slice(tail0);
            out.extend_from_slice(tail1);
        }
        if out.len() - start > max_encoded {
            out.truncate(start);
            return false;
        }
    }
    if (h & 1) != 0 {
        let Some(last) = rgba.get((h - 1) * row_stride..) else {
            return ksq2_abort(out, start);
        };
        out.extend_from_slice(last);
        if out.len() - start > max_encoded {
            return ksq2_abort(out, start);
        }
    }
    true
}

/// Draws the node's last extracted WebGL image when one exists.
pub fn draw_webgl_canvas(
    node_raw: u32,
    rect: PhysicalRect,
    sink: &mut dyn wave_paint::PaintSink,
) -> bool {
    let hash = WEBGL_REGISTRY.with(|cell| {
        cell.borrow()
            .contexts
            .get(&node_raw)
            .and_then(|entry| entry.last_hash)
    });
    let Some(hash) = hash else {
        return false;
    };
    if hash == 0 {
        return false;
    }
    sink.draw_image_ref(rect, hash);
    true
}

/// Reads the node id and WebGL version tag from a context object.
pub(super) fn ctx_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
) -> Option<(u32, bool)> {
    let node_val = get_internal(vm, host, this, "__ks_gl_node")?;
    let node_raw = f64_to_u32(f64_of(vm, host, node_val));
    let is_webgl2 = get_internal(vm, host, this, "__ks_gl_is2").is_some_and(|v| bool_of(vm, v));
    Some((node_raw, is_webgl2))
}

/// Runs `f` on the context for an already-unwrapped `(node_raw, is_webgl2)` pair.
pub(super) fn with_gl_by_node<R>(
    node_raw: u32,
    is_webgl2: bool,
    mutates: bool,
    f: impl FnOnce(&mut GlContext, bool) -> R,
) -> Option<R> {
    let result = WEBGL_REGISTRY.with(|cell| {
        let mut registry = cell.borrow_mut();
        let entry = registry.contexts.get_mut(&node_raw)?;
        Some(f(&mut entry.ctx, is_webgl2))
    });
    if mutates && result.is_some() {
        with_state_mut(|state| state.page.mark_mutated());
    }
    result
}

/// Runs `f` on the context owning `this`, marking the page mutated when requested.
pub(super) fn with_gl<R>(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    mutates: bool,
    f: impl FnOnce(&mut GlContext, bool) -> R,
) -> Option<R> {
    let (node_raw, is_webgl2) = ctx_node(vm, host, this)?;
    with_gl_by_node(node_raw, is_webgl2, mutates, f)
}

/// Wraps a GL object id in its opaque WebGL handle object, or `null` for id `0`.
pub(super) fn wrap_handle(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    ctor_name: &str,
    ctx_node: u32,
    gl_id: u32,
) -> Value {
    if gl_id == 0 {
        return Value::NULL;
    }
    let hidden = format!("__ks_gl_handle_{ctor_name}");
    let proto = hidden_proto(vm, &hidden);
    let val = Value::from_object(make_object_with_proto(vm, proto));
    let kind_val = str_value(vm, ctor_name);
    set_internal(vm, host, val, "__ks_gl_kind", kind_val);
    set_internal(vm, host, val, "__ks_gl_ctx", Value::from_u32(ctx_node));
    set_internal(vm, host, val, "__ks_gl_id", Value::from_u32(gl_id));
    val
}

/// Unwraps a handle for the same context and type; `null` unbinds as id `0`.
pub(super) fn unwrap_handle(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    val: Value,
    expected_ctor: &str,
    ctx_node: u32,
) -> Option<u32> {
    if val.is_null() || val.is_undefined() {
        return Some(0);
    }
    let kind = get_internal(vm, host, val, "__ks_gl_kind")?;
    if str_of(vm, host, kind) != expected_ctor {
        return None;
    }
    let node_val = get_internal(vm, host, val, "__ks_gl_ctx")?;
    if f64_to_u32(f64_of(vm, host, node_val)) != ctx_node {
        return None;
    }
    let id_val = get_internal(vm, host, val, "__ks_gl_id")?;
    Some(f64_to_u32(f64_of(vm, host, id_val)))
}

/// Wraps a uniform location, or returns `null` when the location is inactive.
pub(super) fn wrap_uniform_loc(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    ctx_node: u32,
    prog_id: u32,
    loc: i32,
) -> Value {
    if loc < 0 {
        return Value::NULL;
    }
    let proto = hidden_proto(vm, "__ks_gl_handle_WebGLUniformLocation");
    let val = Value::from_object(make_object_with_proto(vm, proto));
    let kind_val = str_value(vm, "WebGLUniformLocation");
    set_internal(vm, host, val, "__ks_gl_kind", kind_val);
    set_internal(vm, host, val, "__ks_gl_ctx", Value::from_u32(ctx_node));
    set_internal(vm, host, val, "__ks_gl_prog", Value::from_u32(prog_id));
    set_internal(vm, host, val, "__ks_gl_loc", Value::from_i32(loc));
    val
}

/// Unwraps a uniform location into its program id and location index.
pub(super) fn unwrap_uniform_loc(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    val: Value,
    ctx_node: u32,
) -> Option<(u32, i32)> {
    if val.is_null() || val.is_undefined() || !val.is_object() {
        return None;
    }
    let kind = get_internal(vm, host, val, "__ks_gl_kind")?;
    if str_of(vm, host, kind) != "WebGLUniformLocation" {
        return None;
    }
    let node_val = get_internal(vm, host, val, "__ks_gl_ctx")?;
    if f64_to_u32(f64_of(vm, host, node_val)) != ctx_node {
        return None;
    }
    let prog_val = get_internal(vm, host, val, "__ks_gl_prog")?;
    let loc_val = get_internal(vm, host, val, "__ks_gl_loc")?;
    let prog_id = f64_to_u32(f64_of(vm, host, prog_val));
    let loc = f64_to_i32(f64_of(vm, host, loc_val));
    Some((prog_id, loc))
}

/// Reads a byte range from a TypedArray, DataView, ArrayBuffer, or buffer-view object.
pub(super) fn read_buffer_bytes(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    val: Value,
    src_offset: usize,
    length: usize,
) -> Option<Vec<u8>> {
    let id = val.as_object()?;
    match vm.heap.kind_of(id) {
        ObjectKind::TypedArray => read_view_bytes(vm, host, id, src_offset, length),
        ObjectKind::ArrayBuffer => read_array_buffer_bytes(vm, host, id, src_offset, length),
        _ => read_buffer_prop_bytes(vm, host, val, src_offset, length),
    }
}

fn read_view_bytes(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    src_offset: usize,
    length: usize,
) -> Option<Vec<u8>> {
    let parts = view_parts(vm, id)?;
    let elem_size = elem_size_of_kind(parts.kind)?;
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
    crate::web_apis::wasm_bridge::copy_buffer_range(vm, host, parts.buffer, start, end)
}

fn read_array_buffer_bytes(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    src_offset: usize,
    length: usize,
) -> Option<Vec<u8>> {
    let total = buffer_byte_len(vm, id);
    if src_offset > total {
        return None;
    }
    let end = if length > 0 {
        let end = src_offset.checked_add(length)?;
        if end > total {
            return None;
        }
        end
    } else {
        total
    };
    crate::web_apis::wasm_bridge::copy_buffer_range(vm, host, id, src_offset, end)
}

fn read_buffer_prop_bytes(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    src_offset: usize,
    length: usize,
) -> Option<Vec<u8>> {
    let buffer_val = get_prop(vm, host, value, "buffer").ok()?;
    let buffer_id = buffer_val.as_object()?;
    if vm.heap.kind_of(buffer_id) != ObjectKind::ArrayBuffer {
        return None;
    }
    let base_offset = match get_prop(vm, host, value, "byteOffset") {
        Ok(offset) => f64_to_u32(f64_of(vm, host, offset)) as usize,
        Err(_) => 0,
    };
    let byte_length = match get_prop(vm, host, value, "byteLength") {
        Ok(len) => Some(f64_to_u32(f64_of(vm, host, len)) as usize),
        Err(_) => None,
    };
    let total = buffer_byte_len(vm, buffer_id);
    let view_start = base_offset.min(total);
    let view_end = match byte_length {
        Some(len) => view_start.saturating_add(len).min(total),
        None => total,
    };
    let start = view_start.checked_add(src_offset)?;
    if start > view_end {
        return None;
    }
    let end = if length > 0 {
        let end = start.checked_add(length)?;
        if end > view_end {
            return None;
        }
        end
    } else {
        view_end
    };
    crate::web_apis::wasm_bridge::copy_buffer_range(vm, host, buffer_id, start, end)
}

fn elem_size_of_kind(kind: u8) -> Option<usize> {
    match kind {
        TYPED_DATA_VIEW | TYPED_INT8 | TYPED_UINT8 | TYPED_UINT8_CLAMPED => Some(1),
        TYPED_INT16 | TYPED_UINT16 | TYPED_FLOAT16 => Some(2),
        TYPED_INT32 | TYPED_UINT32 | TYPED_FLOAT32 => Some(4),
        TYPED_FLOAT64 | TYPED_BIGINT64 | TYPED_BIGUINT64 => Some(8),
        _ => None,
    }
}

fn typed_element_range(
    vm: &Vm,
    value: Value,
    kind_code: u8,
    src_offset: usize,
    src_length: usize,
) -> Option<(ObjectId, usize, usize)> {
    let id = value.as_object()?;
    let parts = view_parts(vm, id)?;
    if parts.kind != kind_code {
        return None;
    }
    let elem_size = elem_size_of_kind(parts.kind)?;
    let available = parts.length as usize;
    if src_offset > available {
        return None;
    }
    let count = if src_length > 0 {
        src_length.min(available - src_offset)
    } else {
        available - src_offset
    };
    let start = (parts.byte_offset as usize).checked_add(src_offset.checked_mul(elem_size)?)?;
    let end = start.checked_add(count.checked_mul(elem_size)?)?;
    Some((parts.buffer, start, end))
}

/// Appends a `Float32Array` or array-like as `f32` values into `out`.
pub(super) fn read_f32_into(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    val: Value,
    src_offset: usize,
    src_length: usize,
    out: &mut Vec<f32>,
) {
    if let Some((buffer, start, end)) =
        typed_element_range(vm, val, TYPED_FLOAT32, src_offset, src_length)
        && let Some(bytes) = crate::web_apis::wasm_bridge::copy_buffer_range(vm, host, buffer, start, end)
    {
        out.extend(
            bytes
                .chunks_exact(4)
                .map(|chunk| f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]])),
        );
        return;
    }
    read_element_values(vm, host, val, src_offset, src_length, out, |value| {
        value as f32
    });
}

/// Appends an `Int32Array` or array-like as `i32` values into `out`.
pub(super) fn read_i32_into(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    val: Value,
    src_offset: usize,
    src_length: usize,
    out: &mut Vec<i32>,
) {
    if let Some((buffer, start, end)) =
        typed_element_range(vm, val, TYPED_INT32, src_offset, src_length)
        && let Some(bytes) = crate::web_apis::wasm_bridge::copy_buffer_range(vm, host, buffer, start, end)
    {
        out.extend(
            bytes
                .chunks_exact(4)
                .map(|chunk| i32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]])),
        );
        return;
    }
    read_element_values(vm, host, val, src_offset, src_length, out, f64_to_i32);
}

/// Appends a `Uint32Array` or array-like as `u32` values into `out`.
pub(super) fn read_u32_into(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    val: Value,
    src_offset: usize,
    src_length: usize,
    out: &mut Vec<u32>,
) {
    if let Some((buffer, start, end)) =
        typed_element_range(vm, val, TYPED_UINT32, src_offset, src_length)
        && let Some(bytes) = crate::web_apis::wasm_bridge::copy_buffer_range(vm, host, buffer, start, end)
    {
        out.extend(
            bytes
                .chunks_exact(4)
                .map(|chunk| u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]])),
        );
        return;
    }
    read_element_values(vm, host, val, src_offset, src_length, out, f64_to_u32);
}

/// Reads a `Float32Array` or array-like as `f32` values.
pub(super) fn read_f32_list(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    val: Value,
    src_offset: usize,
    src_length: usize,
) -> Vec<f32> {
    let mut values = Vec::new();
    read_f32_into(vm, host, val, src_offset, src_length, &mut values);
    values
}

/// Reads an `Int32Array` or array-like as `i32` values.
pub(super) fn read_i32_list(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    val: Value,
    src_offset: usize,
    src_length: usize,
) -> Vec<i32> {
    let mut values = Vec::new();
    read_i32_into(vm, host, val, src_offset, src_length, &mut values);
    values
}

/// Reads a `Uint32Array` or array-like as `u32` values.
pub(super) fn read_u32_list(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    val: Value,
    src_offset: usize,
    src_length: usize,
) -> Vec<u32> {
    let mut values = Vec::new();
    read_u32_into(vm, host, val, src_offset, src_length, &mut values);
    values
}

fn read_element_values<T>(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    val: Value,
    src_offset: usize,
    src_length: usize,
    out: &mut Vec<T>,
    convert: impl Fn(f64) -> T,
) {
    let available = array_like_len(vm, host, val);
    if src_offset >= available {
        return;
    }
    let count = if src_length > 0 {
        src_length.min(available - src_offset)
    } else {
        available - src_offset
    };
    out.reserve(count);
    for index in src_offset..src_offset + count {
        let key = element_key(index);
        let item = get_element(vm, host, val, key).unwrap_or(Value::UNDEFINED);
        out.push(convert(f64_of(vm, host, item)));
    }
}

fn array_like_len(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, val: Value) -> usize {
    if let Some(id) = val.as_object()
        && let Some(parts) = view_parts(vm, id)
    {
        return parts.length as usize;
    }
    let atom = vm.intern("length");
    let Ok(length) = wind::vm::get_property(vm, host, val, atom) else {
        return 0;
    };
    let number = f64_of(vm, host, length);
    if number.is_finite() && number > 0.0 {
        number.min(f64::from(u32::MAX)) as usize
    } else {
        0
    }
}

/// Writes bytes into a TypedArray, DataView, or ArrayBuffer through a temporary byte view.
pub(super) fn write_buffer_bytes(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    val: Value,
    dst_offset: usize,
    bytes: &[u8],
) -> bool {
    if let Some(byte_off) = typed_offset_bytes(vm, val, dst_offset) {
        if write_view_bytes(vm, val, byte_off, bytes) {
            return true;
        }
        if let Some(id) = val.as_object() {
            let ext_target = match vm.heap.kind_of(id) {
                ObjectKind::ArrayBuffer => Some((id, byte_off)),
                ObjectKind::TypedArray => view_parts(vm, id)
                    .and_then(|p| (p.byte_offset as usize).checked_add(byte_off).map(|o| (p.buffer, o))),
                _ => None,
            };
            if let Some((buf_id, start)) = ext_target
                && let Some(handle) =
                    wind::builtins::typed_array::view::external_buffer_handle(vm, buf_id)
                && start
                    .checked_add(bytes.len())
                    .is_some_and(|end| end <= buffer_byte_len(vm, buf_id))
            {
                return host.host_buffer_write(vm, handle, start as u32, bytes);
            }
        }
    }
    let Some(id) = val.as_object() else {
        return false;
    };
    let Some((buffer, start)) = write_target(vm, id, dst_offset, bytes.len()) else {
        return false;
    };
    let Some(view) = uint8_view(vm, host, buffer) else {
        return false;
    };
    vm.with_rooted([view], |vm| {
        for (offset, &byte) in bytes.iter().enumerate() {
            let key = element_key(start + offset);
            let written = set_element(vm, host, view, key, Value::from_i32(i32::from(byte)), false);
            if !written.unwrap_or(false) {
                return false;
            }
        }
        true
    })
}

fn typed_offset_bytes(vm: &Vm, val: Value, dst_offset: usize) -> Option<usize> {
    let id = val.as_object()?;
    match vm.heap.kind_of(id) {
        ObjectKind::TypedArray => {
            let parts = view_parts(vm, id)?;
            let elem_size = elem_size_of_kind(parts.kind)?;
            dst_offset.checked_mul(elem_size)
        }
        ObjectKind::ArrayBuffer => Some(dst_offset),
        _ => None,
    }
}

fn write_target(vm: &Vm, id: ObjectId, dst_offset: usize, len: usize) -> Option<(ObjectId, usize)> {
    match vm.heap.kind_of(id) {
        ObjectKind::TypedArray => {
            let parts = view_parts(vm, id)?;
            let elem_size = elem_size_of_kind(parts.kind)?;
            let offset = dst_offset.checked_mul(elem_size)?;
            let view_bytes = (parts.length as usize).checked_mul(elem_size)?;
            if offset.checked_add(len)? > view_bytes {
                return None;
            }
            let start = (parts.byte_offset as usize).checked_add(offset)?;
            Some((parts.buffer, start))
        }
        ObjectKind::ArrayBuffer => {
            if dst_offset.checked_add(len)? > buffer_byte_len(vm, id) {
                return None;
            }
            Some((id, dst_offset))
        }
        _ => None,
    }
}

fn uint8_view(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, buffer: ObjectId) -> Option<Value> {
    let ctor = global_value(vm, host, "Uint8Array");
    if !ctor.is_object() {
        return None;
    }
    let view = vm
        .construct_value(host, ctor, &[Value::from_object(buffer)])
        .ok()?;
    view.is_object().then_some(view)
}

/// Converts a `getParameter` result into its WebGL JavaScript value.
pub(super) fn param_to_js(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _ctx_node: u32,
    param: ParameterValue,
) -> Value {
    match param {
        ParameterValue::Int(value) => Value::from_i32(value),
        ParameterValue::Uint(value) => Value::from_u32(value),
        ParameterValue::Ints(values) => {
            let items = values.into_iter().map(Value::from_i32).collect();
            make_typed_or_array(vm, host, "Int32Array", items)
        }
        ParameterValue::Uints(values) => {
            let items = values.into_iter().map(Value::from_u32).collect();
            make_typed_or_array(vm, host, "Uint32Array", items)
        }
        ParameterValue::Float(value) => Value::from_number(f64::from(value)),
        ParameterValue::Floats(values) => {
            let items = values
                .into_iter()
                .map(|value| Value::from_number(f64::from(value)))
                .collect();
            make_typed_or_array(vm, host, "Float32Array", items)
        }
        ParameterValue::Bool(value) => bool_value(value),
        ParameterValue::BoolArray(values) => {
            let items: Vec<Value> = values.into_iter().map(bool_value).collect();
            make_js_array(vm, host, &items, None)
        }
        ParameterValue::String(value) => str_value(vm, &value),
        ParameterValue::Unsupported => Value::NULL,
    }
}

fn make_typed_or_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    ctor_name: &str,
    values: Vec<Value>,
) -> Value {
    if let Some(array) = construct_typed_array(vm, host, ctor_name, values.len()) {
        for (index, &value) in values.iter().enumerate() {
            let _ = set_element(vm, host, array, element_key(index), value, false);
        }
        return array;
    }
    make_js_array(vm, host, &values, None)
}

fn construct_typed_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    ctor_name: &str,
    len: usize,
) -> Option<Value> {
    let ctor = global_value(vm, host, ctor_name);
    if !ctor.is_object() {
        return None;
    }
    let len = u32::try_from(len).ok()?;
    vm.construct_value(host, ctor, &[Value::from_u32(len)]).ok()
}

/// Creates a `WebGLActiveInfo` object.
pub(super) fn make_active_info(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    name: &str,
    size: i32,
    gl_type: u32,
) -> Value {
    let proto = hidden_proto(vm, "__ks_gl_handle_WebGLActiveInfo");
    let obj = make_object_with_proto(vm, proto);
    let name_val = str_value(vm, name);
    install_data(vm, host, obj, "name", name_val, true, true, true);
    set_num_prop(vm, host, obj, "size", f64::from(size));
    set_num_prop(vm, host, obj, "type", f64::from(gl_type));
    Value::from_object(obj)
}

/// Creates a `WebGLShaderPrecisionFormat` object.
pub(super) fn make_precision_format(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    range_min: i32,
    range_max: i32,
    precision: i32,
) -> Value {
    let proto = hidden_proto(vm, "__ks_gl_handle_WebGLShaderPrecisionFormat");
    let obj = make_object_with_proto(vm, proto);
    set_num_prop(vm, host, obj, "rangeMin", f64::from(range_min));
    set_num_prop(vm, host, obj, "rangeMax", f64::from(range_max));
    set_num_prop(vm, host, obj, "precision", f64::from(precision));
    Value::from_object(obj)
}

/// Converts argument `i` to a WebIDL `unsigned long`-style clamped integer.
pub(super) fn arg_u32(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, args: &[Value], i: usize) -> u32 {
    f64_to_u32(f64_of(vm, host, arg_value(args, i)))
}

/// Converts argument `i` to a signed integer.
pub(super) fn arg_i32(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, args: &[Value], i: usize) -> i32 {
    f64_to_i32(f64_of(vm, host, arg_value(args, i)))
}

/// Converts argument `i` to a `f32`.
pub(super) fn arg_f32(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, args: &[Value], i: usize) -> f32 {
    f64_of(vm, host, arg_value(args, i)) as f32
}

/// Converts argument `i` to a JavaScript boolean.
pub(super) fn arg_bool(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    args: &[Value],
    i: usize,
) -> bool {
    bool_of(vm, arg_value(args, i))
}

/// Converts argument `i` to a DOMString.
pub(super) fn arg_str(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
    i: usize,
) -> String {
    str_of(vm, host, arg_value(args, i))
}

fn arg_value(args: &[Value], index: usize) -> Value {
    args.get(index).copied().unwrap_or(Value::UNDEFINED)
}

/// Sets a numeric data property on an object.
pub(super) fn set_num_prop(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    name: &str,
    v: impl Into<f64>,
) {
    let value = Value::from_number(v.into());
    install_data(vm, host, obj, name, value, true, true, true);
}

/// Installs one native method on a prototype.
pub(super) fn install_fn(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    proto: ObjectId,
    name: &str,
    f: NativeFnPtr,
) {
    install_method(vm, host, proto, name, f);
}

fn make_object_with_proto(vm: &mut Vm, proto: Option<ObjectId>) -> ObjectId {
    let mut header = ObjHeader::new(ObjectKind::Ordinary);
    header.proto = proto.or(vm.intrinsics.object_proto);
    vm.heap.alloc_object(SlabClass::Class0, header)
}

fn declare_hidden_proto(vm: &mut Vm, name: &str, proto: ObjectId) {
    let atom = vm.intern(name);
    vm.declare_global(atom, Value::from_object(proto), true);
}

fn hidden_proto(vm: &mut Vm, name: &str) -> Option<ObjectId> {
    let atom = vm.intern(name);
    vm.global_binding(atom)
        .map(|binding| binding.value)
        .and_then(|value| value.as_object())
}

fn get_internal(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: Value,
    name: &str,
) -> Option<Value> {
    get_prop(vm, host, obj, name)
        .ok()
        .filter(|value| !value.is_undefined())
}

fn set_internal(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, obj: Value, name: &str, value: Value) {
    let key = intern_js_str(vm, name);
    let desc = PropDesc::data(value, true, false, true);
    let _ = wind::vm::define_own_property(vm, host, obj, key, &desc);
}

fn get_prop(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: Value,
    name: &str,
) -> Result<Value, JsError> {
    let atom = vm.intern(name);
    wind::vm::get_property(vm, host, obj, atom)
}

fn global_value(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, name: &str) -> Value {
    let Some(global) = vm.global_object else {
        return Value::UNDEFINED;
    };
    get_prop(vm, host, Value::from_object(global), name).unwrap_or(Value::UNDEFINED)
}

fn str_value(vm: &mut Vm, text: &str) -> Value {
    intern_js_str(vm, text)
}

fn object_to_string(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> Option<String> {
    let atom = vm.intern("String");
    let ctor = vm.global_binding(atom)?.value;
    if !wind::vm::is_callable(vm, ctor) {
        return None;
    }
    let result = vm.call_value(ctor, Value::UNDEFINED, &[value], host).ok()?;
    let id = result.as_string()?;
    if let Some(text) = vm.heap.strings.try_flat_ascii(id) {
        return Some(text.to_owned());
    }
    Some(vm.heap.strings.to_rust_string_lossy(id))
}

fn str_of(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> String {
    if let Some(id) = value.as_string() {
        if let Some(text) = vm.heap.strings.try_flat_ascii(id) {
            return text.to_owned();
        }
        return vm.heap.strings.to_rust_string_lossy(id);
    }
    if let Some(number) = value.as_i32() {
        return number.to_string();
    }
    if let Some(number) = value.as_f64() {
        return wind::builtins::number_ops::number_to_string(number, 10);
    }
    if value.is_undefined() {
        return "undefined".to_owned();
    }
    if value.is_null() {
        return "null".to_owned();
    }
    if let Some(boolean) = value.as_bool() {
        return if boolean {
            "true".to_owned()
        } else {
            "false".to_owned()
        };
    }
    if value.is_object()
        && let Some(text) = object_to_string(vm, host, value)
    {
        return text;
    }
    with_js_str(vm, value, |text| text.to_owned())
}

fn primitive_number(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> Value {
    if !value.is_object() {
        return value;
    }
    for method in ["valueOf", "toString"] {
        if let Ok(function) = get_prop(vm, host, value, method)
            && wind::vm::is_callable(vm, function)
            && let Ok(result) = vm.call_value(function, value, &[], host)
            && !result.is_object()
        {
            return result;
        }
    }
    Value::UNDEFINED
}

fn f64_of(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> f64 {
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
        return f64_of(vm, host, primitive);
    }
    f64::NAN
}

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

fn bool_of(vm: &Vm, value: Value) -> bool {
    if let Some(boolean) = value.as_bool() {
        return boolean;
    }
    if value.is_nullish() {
        return false;
    }
    if let Some(number) = value.as_f64() {
        return number != 0.0 && !number.is_nan();
    }
    if let Some(id) = value.as_string() {
        return !vm.heap.strings.is_empty(id);
    }
    !value.is_undefined()
}

fn bool_value(value: bool) -> Value {
    if value { Value::TRUE } else { Value::FALSE }
}

fn f64_to_i32(number: f64) -> i32 {
    if number.is_nan() || number.is_infinite() {
        return 0;
    }
    number
        .trunc()
        .clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
}

fn f64_to_u32(number: f64) -> u32 {
    if number.is_nan() || number <= 0.0 {
        return 0;
    }
    if number >= f64::from(u32::MAX) {
        return u32::MAX;
    }
    number.trunc() as u32
}

fn element_key(index: usize) -> Value {
    match u32::try_from(index) {
        Ok(key) => Value::from_u32(key),
        Err(_) => Value::from_number(index as f64),
    }
}
