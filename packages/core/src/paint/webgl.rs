// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The `<canvas>` WebGL 1 & 2 API on `DomHandle`, backed by `kitesurf_webgl`.

use std::collections::{HashMap, HashSet};
use std::panic;
use std::sync::{Arc, Weak};

use blitz_dom::{local_name, ElementData, LocalName};
use blitz_traits::NodeId;
use kitesurf_webgl::cmd::execute_commands;
use kitesurf_webgl::gl::{constants, ContextConfig, GlContext, GlQuality, ParameterValue};
use kitesurf_webgl::shader::gale::EmittedShaderModule;
use kitesurf_webgl::shader::ir::GlApi;
use wasm_bindgen::prelude::*;

use crate::paint::canvas2d::MAX_CANVAS_DIM;
use crate::paint::scene_record::{
    clear_presented_hash, copy_rgba_with_hash, copy_unpremul_rgba_with_hash, image_hash_u64,
    remember_presented_hash,
};
use crate::DomHandle;

/// Per-context WebGL budget: a 1080p default framebuffer plus a full scene's textures
/// (Aquarium's ~60 MiB packed set).
const WEBGL_MAX_MEMORY_BYTES: usize = 80 * 1024 * 1024;

/// Every context in one isolate shares this budget, so several canvases cannot sum past the
/// 128 MiB Workers isolate limit.
const WEBGL_ISOLATE_MAX_MEMORY_BYTES: usize = 96 * 1024 * 1024;

/// Below this much remaining isolate budget a new context cannot hold a frame, so the oldest
/// live context is evicted to make room.
const WEBGL_MIN_CONTEXT_MEMORY_BYTES: usize = 4 * 1024 * 1024;

/// Allocations one transient decode may make: the RGBA output plus decoder state.
const MAX_DECODE_ALLOC_BYTES: u64 = 96 * 1024 * 1024;

/// The largest encoded image a transient decode accepts before downscaling to `MAX_CANVAS_DIM`.
const MAX_DECODE_DIM: u32 = 8192;

/// Decoded pixel cap before RGBA expansion: 4096² px = 64 MiB RGBA.
const MAX_DECODE_PIXELS: u64 = 4096 * 4096;

/// Display boxes smaller than this are CSS preview thumbnails, not framebuffer targets.
const MIN_DISPLAY_CLAMP_DIM: u32 = 256;

pub(crate) type LastPresentEntry = (u32, u32, u64, Weak<Vec<u8>>);

/// One software WebGL context per `<canvas>` node, released with the canvas.
#[derive(Default)]
pub(crate) struct WebGlRegistry {
    pub(crate) contexts: HashMap<u32, Box<GlContext>>,
    /// Context creation order, so a new context over budget can evict the oldest one.
    context_order: Vec<u32>,
    /// Contexts whose first draw this frame already scheduled a present.
    pub(crate) drawn_notified: HashSet<u32>,
    /// Size, content hash and a weak reference to each context's last published frame, so an
    /// unchanged frame is compared in place and not copied out or pushed again.
    pub(crate) last_present: HashMap<u32, LastPresentEntry>,
    /// Contexts tainted by a cross-origin source, refused for readback and export.
    pub(crate) tainted: HashSet<u32>,
}

impl WebGlRegistry {
    /// Drops the context backing `node_id`, if any.
    pub(crate) fn release(&mut self, node_id: u32) {
        self.contexts.remove(&node_id);
        self.context_order.retain(|id| *id != node_id);
        self.drawn_notified.remove(&node_id);
        self.last_present.remove(&node_id);
        self.tainted.remove(&node_id);
        clear_presented_hash();
    }

    /// Oldest context other than `node_id` that can be evicted to free isolate memory.
    fn oldest_other_context(&self, node_id: u32) -> Option<u32> {
        self.context_order
            .iter()
            .copied()
            .find(|id| *id != node_id && self.contexts.contains_key(id))
    }

    /// Encodes the default framebuffer as a straight-alpha RGBA8 PNG.
    pub(crate) fn encode_png(&mut self, node_id: u32) -> Vec<u8> {
        if self.tainted.contains(&node_id) {
            return Vec::new();
        }
        let Some(ctx) = self.contexts.get(&node_id) else {
            return Vec::new();
        };
        let Some((width, height, rgba)) = straight_framebuffer(ctx) else {
            return Vec::new();
        };
        crate::paint::screenshot::encode_png(&rgba, width, height).unwrap_or_default()
    }
}

/// Largest power-of-two side the WebGL memory budget lets a context advertise as its viewport
/// and texture limit. Mirrors `GlContext::max_allocatable_side`.
fn max_backing_side(max_memory_bytes: usize) -> u32 {
    let budget = max_memory_bytes / 2;
    let mut side = 1u32;
    while side < kitesurf_webgl::texture::MAX_TEXTURE_DIM {
        let next = side * 2;
        let bytes = (next as usize)
            .saturating_mul(next as usize)
            .saturating_mul(4);
        if bytes > budget {
            break;
        }
        side = next;
    }
    side
}

/// Straight-alpha RGBA8 copy of a WebGL canvas's drawing buffer. A premultiplied drawing
/// buffer is unpremultiplied for canvas display, export, and DOM upload.
fn straight_framebuffer(ctx: &GlContext) -> Option<(u32, u32, Vec<u8>)> {
    let (width, height) = ctx.dimensions();
    if width == 0 || height == 0 {
        return None;
    }
    let expected = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(4)?;
    let pixels = ctx.framebuffer_rgba8();
    let mut rgba = if pixels.is_empty() {
        let copied = ctx.copy_framebuffer_rgba8()?;
        if copied.len() != expected {
            return None;
        }
        copied
    } else {
        if pixels.len() != expected {
            return None;
        }
        pixels.to_vec()
    };
    if ctx.get_context_attributes().premultiplied_alpha {
        unpremultiply_rgba8_in_place(&mut rgba);
    }
    Some((width, height, rgba))
}

#[cfg(test)]
static PRESENT_COPIES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// True when unpremultiplying `plane` yields exactly `straight`, the last published frame,
/// so a premultiplied drawing buffer is gated in place without allocating a copy.
fn unpremul_matches(plane: &[u8], straight: &[u8]) -> bool {
    if plane.len() != straight.len() {
        return false;
    }
    plane
        .chunks_exact(4)
        .zip(straight.chunks_exact(4))
        .all(|(src, dst)| {
            let a = src[3];
            if a == 0 || a == 255 {
                return src == dst;
            }
            let a_u32 = u32::from(a);
            dst[3] == a
                && dst[..3].iter().zip(&src[..3]).all(|(&out, &c)| {
                    let v = (u32::from(c) * 255 + a_u32 / 2) / a_u32;
                    out == v.min(255) as u8
                })
        })
}

/// Copies the drawing buffer into straight-alpha RGBA8 once, hashing as it goes so an
/// already-owned plane is never copied a second time.
fn copy_present_frame(
    ctx: &GlContext,
    plane: &[u8],
    expected: usize,
    needs_unpremul: bool,
) -> Option<(Vec<u8>, u64)> {
    #[cfg(test)]
    PRESENT_COPIES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if plane.is_empty() {
        let mut owned = ctx.copy_framebuffer_rgba8()?;
        if owned.len() != expected {
            return None;
        }
        if needs_unpremul {
            unpremultiply_rgba8_in_place(&mut owned);
        }
        let hash = image_hash_u64(&owned);
        return Some((owned, hash));
    }
    if plane.len() != expected {
        return None;
    }
    if needs_unpremul {
        Some(copy_unpremul_rgba_with_hash(plane))
    } else {
        Some(copy_rgba_with_hash(plane))
    }
}

/// Straight-alpha pixels and hash to publish for `ctx`, or `None` when the buffer holds
/// nothing or is byte-identical to `prev`. An unchanged frame is rejected by comparing the
/// live plane in place, so it allocates and copies nothing.
fn present_frame(
    ctx: &GlContext,
    prev: Option<&LastPresentEntry>,
    needs_unpremul: bool,
) -> Option<(u32, u32, u64, Vec<u8>)> {
    let (width, height) = ctx.dimensions();
    if width == 0 || height == 0 {
        return None;
    }
    let expected = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(4)?;
    let last = prev
        .filter(|entry| entry.0 == width && entry.1 == height)
        .map(|entry| (entry.2, entry.3.upgrade()));
    let plane = ctx.framebuffer_rgba8();
    let last_frame = last
        .as_ref()
        .filter(|_| plane.len() == expected)
        .and_then(|(_, frame)| frame.as_ref())
        .map(|frame| frame.as_slice());
    if let Some(frame) = last_frame {
        let same = if needs_unpremul {
            unpremul_matches(plane, frame)
        } else {
            rgba_slices_equal(frame, plane)
        };
        if same {
            return None;
        }
    }
    let (pixels, hash) = copy_present_frame(ctx, plane, expected, needs_unpremul)?;
    let unchanged = last.as_ref().is_some_and(|(prev_hash, frame)| {
        *prev_hash == hash
            && match frame {
                Some(frame) => rgba_slices_equal(frame.as_slice(), &pixels),
                None => true,
            }
    });
    if unchanged {
        return None;
    }
    Some((width, height, hash, pixels))
}

/// Runs `f` on the context for `node_id`, dropping the context if the call panics so a
/// half-updated context can never poison the isolate.
#[inline(never)]
fn with_context<R>(
    handle: &DomHandle,
    node_id: u32,
    f: impl FnOnce(&mut GlContext) -> R,
) -> Option<R> {
    let mut registry = handle.webgl.try_borrow_mut().ok()?;
    let ctx = registry.contexts.get_mut(&node_id)?;
    let result = panic::catch_unwind(panic::AssertUnwindSafe(|| f(ctx)));
    match result {
        Ok(value) => Some(value),
        Err(_) => {
            registry.contexts.remove(&node_id);
            None
        }
    }
}

/// Byte-exact slice equality with a 64-byte SIMD128 scan on wasm32.
#[inline]
fn rgba_slices_equal(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use core::arch::wasm32::{i8x16_bitmask, u8x16_eq, u64x2, v128, v128_and};
        let load = |chunk: &[u8; 16]| -> v128 {
            let words = chunk.as_chunks::<8>().0;
            u64x2(u64::from_le_bytes(words[0]), u64::from_le_bytes(words[1]))
        };
        let (blocks_a, rem_a) = a.as_chunks::<64>();
        let (blocks_b, rem_b) = b.as_chunks::<64>();
        for (block_a, block_b) in blocks_a.iter().zip(blocks_b) {
            let lanes_a = block_a.as_chunks::<16>().0;
            let lanes_b = block_b.as_chunks::<16>().0;
            let eq01 = v128_and(
                u8x16_eq(load(&lanes_a[0]), load(&lanes_b[0])),
                u8x16_eq(load(&lanes_a[1]), load(&lanes_b[1])),
            );
            let eq23 = v128_and(
                u8x16_eq(load(&lanes_a[2]), load(&lanes_b[2])),
                u8x16_eq(load(&lanes_a[3]), load(&lanes_b[3])),
            );
            if i8x16_bitmask(v128_and(eq01, eq23)) != 0xFFFF {
                return false;
            }
        }
        rem_a == rem_b
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        a == b
    }
}

// Zero-copy `texImage2D` from a boa buffer: the upload reads the view's bytes
// in place. Returns 1 when handled, 0 for a non-boa value, -1 without a
// context, -2 on a borrow conflict, and -3 after a panic drops the context.
#[cfg(target_arch = "wasm32")]
#[cfg_attr(hotpath_wasm, hotpath::measure)]
#[inline(never)]
#[allow(
    clippy::too_many_arguments,
    reason = "The wasm ABI exposes the upload rectangle as flat arguments."
)]
fn webgl_tex_image_2d_boa_impl(
    handle: &DomHandle,
    node_id: u32,
    target: u32,
    level: i32,
    internal_fmt: u32,
    width: i32,
    height: i32,
    format: u32,
    ty: u32,
    value: &JsValue,
    elem_offset: u32,
) -> i32 {
    let mut registry = match handle.webgl.try_borrow_mut() {
        Ok(registry) => registry,
        Err(_) => return -2,
    };
    let Some(ctx) = registry.contexts.get_mut(&node_id) else {
        return -1;
    };
    let ctx: &mut GlContext = ctx;
    let result = panic::catch_unwind(panic::AssertUnwindSafe(|| {
        crate::js::boa_bridge::boa_with_buffer_bytes(value, elem_offset as usize, |bytes| {
            ctx.tex_image_2d(
                target,
                level,
                internal_fmt,
                width,
                height,
                format,
                ty,
                Some(bytes),
            );
        })
    }));
    match result {
        Ok(Some(())) => 1,
        Ok(None) => 0,
        Err(_) => {
            registry.release(node_id);
            -3
        }
    }
}

// Zero-copy `texSubImage2D` from a boa buffer; same return codes as the
// full-upload helper.
#[cfg(target_arch = "wasm32")]
#[inline(never)]
#[allow(
    clippy::too_many_arguments,
    reason = "The wasm ABI exposes the upload rectangle as flat arguments."
)]
fn webgl_tex_sub_image_2d_boa_impl(
    handle: &DomHandle,
    node_id: u32,
    target: u32,
    level: i32,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    format: u32,
    ty: u32,
    value: &JsValue,
    elem_offset: u32,
) -> i32 {
    let mut registry = match handle.webgl.try_borrow_mut() {
        Ok(registry) => registry,
        Err(_) => return -2,
    };
    let Some(ctx) = registry.contexts.get_mut(&node_id) else {
        return -1;
    };
    let ctx: &mut GlContext = ctx;
    let result = panic::catch_unwind(panic::AssertUnwindSafe(|| {
        crate::js::boa_bridge::boa_with_buffer_bytes(value, elem_offset as usize, |bytes| {
            ctx.tex_sub_image_2d(target, level, x, y, width, height, format, ty, bytes);
        })
    }));
    match result {
        Ok(Some(())) => 1,
        Ok(None) => 0,
        Err(_) => {
            registry.release(node_id);
            -3
        }
    }
}

/// The `<canvas>` display box in physical pixels: the pixels the page actually shows. A canvas
/// whose backing store is larger than this box is capped to it so raster work matches output.
fn display_box(handle: &DomHandle, internal_id: NodeId) -> Option<(u32, u32)> {
    let doc = handle.doc.try_borrow().ok()?;
    let node = doc.get_node(internal_id)?;
    let size = node.final_layout().size;
    let scale = doc.viewport().scale();
    let width = (size.width * scale).round() as u32;
    let height = (size.height * scale).round() as u32;
    (width > 0 && height > 0).then_some((width, height))
}

/// Drops display boxes too small to cap the drawing buffer without crushing a thumbnail.
fn clampable_display_box(box_size: Option<(u32, u32)>) -> Option<(u32, u32)> {
    box_size.filter(|&(width, height)| {
        width >= MIN_DISPLAY_CLAMP_DIM && height >= MIN_DISPLAY_CLAMP_DIM
    })
}

/// Resizing wipes the drawing buffer, so never clamp a preserved buffer that holds a frame.
fn would_wipe_preserved(ctx: &GlContext, has_content: bool) -> bool {
    has_content && ctx.get_context_attributes().preserve_drawing_buffer
}

/// Pixels of a `<img>` or `<canvas>` source: document-owned bytes, a transient
/// decode that dies with the upload, or 16-bit RGBA samples kept for wide targets.
enum DecodedPixels {
    Owned(Vec<u8>),
    Wide(Vec<u16>),
    Blob(peniko::Blob<u8>),
}

impl DecodedPixels {
    fn as_slice(&self) -> &[u8] {
        match self {
            Self::Owned(bytes) => bytes,
            Self::Wide(_) => &[],
            Self::Blob(blob) => blob.data(),
        }
    }

    fn as_u16(&self) -> Option<&[u16]> {
        match self {
            Self::Wide(samples) => Some(samples),
            Self::Owned(_) | Self::Blob(_) => None,
        }
    }
}

/// Copies a WebGL canvas's live framebuffer, for a `<canvas>` uploaded as a
/// texture before its own frame present has published an image.
fn webgl_framebuffer(handle: &DomHandle, node_id: u32) -> Option<(u32, u32, DecodedPixels)> {
    let registry = handle.webgl.try_borrow().ok()?;
    let ctx = registry.contexts.get(&node_id)?;
    let (width, height, rgba) = straight_framebuffer(ctx)?;
    Some((width, height, DecodedPixels::Owned(rgba)))
}

/// Decodes a detached image for one upload, bounded to `MAX_DECODE_DIM` and a 96 MiB allocation
/// budget shared with decoder scratch, then downscales to `MAX_CANVAS_DIM`. A larger photo uploads
/// a smaller texture instead of failing the `texImage2D` call.
#[cold]
#[inline(never)]
fn decode_transient(encoded: &peniko::Blob<u8>) -> Option<(u32, u32, DecodedPixels)> {
    let reader = image::ImageReader::new(std::io::Cursor::new(encoded.data()))
        .with_guessed_format()
        .ok()?;
    let (width, height) = reader.into_dimensions().ok()?;
    if width == 0
        || height == 0
        || width > MAX_DECODE_DIM
        || height > MAX_DECODE_DIM
        || u64::from(width) * u64::from(height) > MAX_DECODE_PIXELS
    {
        return None;
    }
    let mut reader = image::ImageReader::new(std::io::Cursor::new(encoded.data()))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(width);
    limits.max_image_height = Some(height);
    limits.max_alloc = Some(MAX_DECODE_ALLOC_BYTES);
    reader.limits(limits);
    use image::ImageDecoder as _;
    let mut decoder = reader.into_decoder().ok()?;
    let orientation = decoder
        .orientation()
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut decoded = image::DynamicImage::from_decoder(decoder).ok()?;
    decoded.apply_orientation(orientation);
    let wide = matches!(
        &decoded,
        image::DynamicImage::ImageLuma16(_)
            | image::DynamicImage::ImageLumaA16(_)
            | image::DynamicImage::ImageRgb16(_)
            | image::DynamicImage::ImageRgba16(_)
    );
    let (out_w, out_h) = (decoded.width(), decoded.height());
    let swapped = matches!(
        orientation,
        image::metadata::Orientation::Rotate90
            | image::metadata::Orientation::Rotate270
            | image::metadata::Orientation::Rotate90FlipH
            | image::metadata::Orientation::Rotate270FlipH
    );
    let expected = if swapped {
        (height, width)
    } else {
        (width, height)
    };
    if (out_w, out_h) != expected {
        return None;
    }
    if out_w > MAX_DECODE_DIM
        || out_h > MAX_DECODE_DIM
        || u64::from(out_w) * u64::from(out_h) > MAX_DECODE_PIXELS
    {
        return None;
    }
    if wide && out_w <= MAX_CANVAS_DIM && out_h <= MAX_CANVAS_DIM {
        let rgba = decoded.into_rgba16();
        return Some((out_w, out_h, DecodedPixels::Wide(rgba.into_raw())));
    }
    let rgba = decoded.into_rgba8();
    if out_w > MAX_CANVAS_DIM || out_h > MAX_CANVAS_DIM {
        let scale = (MAX_CANVAS_DIM as f64) / (out_w.max(out_h) as f64);
        let scaled_w = ((out_w as f64) * scale).round().max(1.0) as u32;
        let scaled_h = ((out_h as f64) * scale).round().max(1.0) as u32;
        let resized = image::imageops::resize(
            &rgba,
            scaled_w,
            scaled_h,
            image::imageops::FilterType::Triangle,
        );
        return Some((scaled_w, scaled_h, DecodedPixels::Owned(resized.into_raw())));
    }
    Some((out_w, out_h, DecodedPixels::Owned(rgba.into_raw())))
}

#[derive(Clone, Copy)]
struct UnpackState {
    alignment: i32,
    flip_y: bool,
    premultiply: bool,
    row_length: i32,
    skip_pixels: i32,
    skip_rows: i32,
    image_height: i32,
    skip_images: i32,
}

impl UnpackState {
    fn tight() -> Self {
        Self {
            alignment: 1,
            flip_y: false,
            premultiply: false,
            row_length: 0,
            skip_pixels: 0,
            skip_rows: 0,
            image_height: 0,
            skip_images: 0,
        }
    }
}

fn unpack_int(ctx: &mut GlContext, pname: u32) -> i32 {
    match ctx.get_parameter(pname) {
        ParameterValue::Int(value) => value,
        ParameterValue::Uint(value) => value as i32,
        _ => 0,
    }
}

fn snapshot_unpack(ctx: &mut GlContext, webgl2: bool) -> UnpackState {
    let flip_y = matches!(
        ctx.get_parameter(constants::UNPACK_FLIP_Y_WEBGL),
        ParameterValue::Bool(true)
    );
    let premultiply = matches!(
        ctx.get_parameter(constants::UNPACK_PREMULTIPLY_ALPHA_WEBGL),
        ParameterValue::Bool(true)
    );
    let alignment = unpack_int(ctx, constants::UNPACK_ALIGNMENT);
    let (row_length, skip_pixels, skip_rows, image_height, skip_images) = if webgl2 {
        (
            unpack_int(ctx, constants::UNPACK_ROW_LENGTH),
            unpack_int(ctx, constants::UNPACK_SKIP_PIXELS),
            unpack_int(ctx, constants::UNPACK_SKIP_ROWS),
            unpack_int(ctx, constants::UNPACK_IMAGE_HEIGHT),
            unpack_int(ctx, constants::UNPACK_SKIP_IMAGES),
        )
    } else {
        (0, 0, 0, 0, 0)
    };
    UnpackState {
        alignment,
        flip_y,
        premultiply,
        row_length,
        skip_pixels,
        skip_rows,
        image_height,
        skip_images,
    }
}

fn apply_unpack(ctx: &mut GlContext, webgl2: bool, state: UnpackState) {
    ctx.pixel_storei(constants::UNPACK_ALIGNMENT, state.alignment);
    ctx.pixel_storei(
        constants::UNPACK_FLIP_Y_WEBGL,
        if state.flip_y { 1 } else { 0 },
    );
    ctx.pixel_storei(
        constants::UNPACK_PREMULTIPLY_ALPHA_WEBGL,
        if state.premultiply { 1 } else { 0 },
    );
    if webgl2 {
        ctx.pixel_storei(constants::UNPACK_ROW_LENGTH, state.row_length);
        ctx.pixel_storei(constants::UNPACK_SKIP_PIXELS, state.skip_pixels);
        ctx.pixel_storei(constants::UNPACK_SKIP_ROWS, state.skip_rows);
        ctx.pixel_storei(constants::UNPACK_IMAGE_HEIGHT, state.image_height);
        ctx.pixel_storei(constants::UNPACK_SKIP_IMAGES, state.skip_images);
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "The unpack descriptor mirrors the WebGL source upload arguments."
)]
fn wide_source_pixel(
    samples: &[u16],
    src_w: usize,
    src_h: usize,
    col: usize,
    row: usize,
    slice: usize,
    height: usize,
    is_3d: bool,
    unpack: UnpackState,
) -> [u16; 4] {
    let Some(src_x) = (unpack.skip_pixels.max(0) as usize).checked_add(col) else {
        return [0; 4];
    };
    let skip_rows = unpack.skip_rows.max(0) as usize;
    let logical_y = if is_3d {
        let img_h = if unpack.image_height > 0 {
            unpack.image_height as usize
        } else {
            height
        };
        let Some(slice_index) = (unpack.skip_images.max(0) as usize).checked_add(slice) else {
            return [0; 4];
        };
        let Some(y) = slice_index
            .checked_mul(img_h)
            .and_then(|v| v.checked_add(skip_rows))
            .and_then(|v| v.checked_add(row))
        else {
            return [0; 4];
        };
        y
    } else {
        let Some(y) = skip_rows.checked_add(row) else {
            return [0; 4];
        };
        y
    };
    let src_y = if unpack.flip_y {
        let Some(y) = src_h.checked_sub(1).and_then(|v| v.checked_sub(logical_y)) else {
            return [0; 4];
        };
        y
    } else {
        logical_y
    };
    if src_x >= src_w || src_y >= src_h {
        return [0; 4];
    }
    let Some(index) = src_y
        .checked_mul(src_w)
        .and_then(|v| v.checked_add(src_x))
        .and_then(|v| v.checked_mul(4))
    else {
        return [0; 4];
    };
    match samples.get(index..index + 4) {
        Some(px) => [px[0], px[1], px[2], px[3]],
        None => [0; 4],
    }
}

fn pack_u16_bits(value: u16, bits: u32) -> u32 {
    let max = (1u32 << bits) - 1;
    (u32::from(value) * max + 32767) / 65535
}

#[inline(always)]
fn write_wide_source_pixel(out: &mut Vec<u8>, mut px: [u16; 4], ty: u32, unpack: UnpackState) {
    if unpack.premultiply {
        let alpha = u32::from(px[3]);
        for channel in &mut px[..3] {
            let scaled = (u32::from(*channel) * alpha + 32767) / 65535;
            *channel = scaled.min(65535) as u16;
        }
    }
    if ty == constants::UNSIGNED_INT_2_10_10_10_REV {
        let word = pack_u16_bits(px[0], 10)
            | (pack_u16_bits(px[1], 10) << 10)
            | (pack_u16_bits(px[2], 10) << 20)
            | (pack_u16_bits(px[3], 2) << 30);
        out.extend_from_slice(&word.to_le_bytes());
    } else {
        for value in px {
            out.extend_from_slice(&(f32::from(value) / 65535.0).to_le_bytes());
        }
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "The encoder mirrors the WebGL source upload arguments."
)]
fn encode_wide_upload(
    samples: &[u16],
    src_w: u32,
    src_h: u32,
    width: u32,
    height: u32,
    depth: u32,
    format: u32,
    ty: u32,
    is_3d: bool,
    unpack: UnpackState,
    max_bytes: usize,
) -> Option<Vec<u8>> {
    let texel_bytes = match (format, ty) {
        (constants::RGBA, constants::UNSIGNED_INT_2_10_10_10_REV) => 4,
        (constants::RGBA, constants::FLOAT) => 16,
        _ => return None,
    };
    let total = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(depth as usize)?
        .checked_mul(texel_bytes)?;
    if total > max_bytes {
        return None;
    }
    let mut out = Vec::with_capacity(total);
    let (src_w, src_h) = (src_w as usize, src_h as usize);
    for slice in 0..depth as usize {
        for row in 0..height as usize {
            for col in 0..width as usize {
                let px = wide_source_pixel(
                    samples,
                    src_w,
                    src_h,
                    col,
                    row,
                    slice,
                    height as usize,
                    is_3d,
                    unpack,
                );
                write_wide_source_pixel(&mut out, px, ty, unpack);
            }
        }
    }
    Some(out)
}

fn quantize_rgba16_to_rgba8(samples: &[u16]) -> Vec<u8> {
    samples
        .iter()
        .map(|value| ((u32::from(*value) + 128) / 257).min(255) as u8)
        .collect()
}

#[cold]
#[inline(never)]
fn origin_of(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(parsed) => {
            let origin = parsed.origin().ascii_serialization();
            if origin == "null" {
                String::new()
            } else {
                origin
            }
        }
        Err(_) => String::new(),
    }
}

// `url` parsing carries inlined slice checks; keep them out of the origin-clean caller.
#[cold]
#[inline(never)]
fn url_origin_clean(url: &str, base: &str, doc_origin: &str) -> bool {
    let Ok(base_url) = url::Url::parse(base) else {
        return false;
    };
    let Ok(abs) = base_url.join(url) else {
        return false;
    };
    if matches!(abs.scheme(), "data" | "blob") {
        return true;
    }
    !doc_origin.is_empty() && abs.origin().ascii_serialization() == doc_origin
}

#[inline(never)]
fn candidate_origin_clean(url: &str, base: &str, doc_origin: &str) -> bool {
    url_origin_clean(url, base, doc_origin)
}

// Mirrors the shim's whitespace-anchored srcset scan (blitz pick_srcset_candidate).
fn visit_srcset(srcset: &str, visit: &mut impl FnMut(&str)) {
    let is_separator = |c: char| matches!(c, ',' | '\t' | '\n' | '\x0c' | '\r' | ' ');
    let is_space = |c: char| matches!(c, '\t' | '\n' | '\x0c' | '\r' | ' ');
    let mut rest = srcset;
    while !rest.is_empty() {
        rest = rest.trim_start_matches(is_separator);
        if rest.is_empty() {
            break;
        }
        let (url, tail) = rest.split_once(is_space).unwrap_or((rest, ""));
        let url = url.strip_suffix(',').unwrap_or(url);
        if !url.is_empty() {
            visit(url);
        }
        rest = tail.split_once(',').map_or("", |(_, after)| after);
    }
}

fn attr_value<'a>(element: &'a ElementData, name: &LocalName) -> Option<&'a str> {
    element
        .attrs
        .iter()
        .find(|attribute| attribute.name.local.eq_ignore_ascii_case(name))
        .map(|attribute| attribute.value.as_str())
}

fn parse_html_dim_attr(raw: &str) -> Option<u32> {
    let digits: &str = raw
        .trim_start_matches(['\t', '\n', '\x0c', '\r', ' '])
        .split(|c: char| !c.is_ascii_digit())
        .next()?;
    if digits.is_empty() {
        return None;
    }
    digits.parse::<u32>().ok()
}

fn unpremultiply_rgba8_in_place(rgba: &mut [u8]) {
    for px in rgba.chunks_exact_mut(4) {
        let a = px[3];
        if a == 0 || a == 255 {
            continue;
        }
        let a_u32 = u32::from(a);
        for c in &mut px[..3] {
            let v = (u32::from(*c) * 255 + a_u32 / 2) / a_u32;
            *c = v.min(255) as u8;
        }
    }
}

fn rasterize_svg_image(
    svg: &blitz_dom::node::SvgImageData,
    attr_w: Option<u32>,
    attr_h: Option<u32>,
) -> Option<(u32, u32, DecodedPixels)> {
    use anyrender::ImageRenderer as _;
    let aspect = svg.viewbox_aspect_ratio().filter(|&r| r > 0.0);
    let (w, h) = match (attr_w, attr_h) {
        (Some(w), Some(h)) if w > 0 && h > 0 => (w, h),
        (Some(w), None) if w > 0 => match aspect {
            Some(r) => (w, (w as f32 / r).round().max(1.0) as u32),
            None => (0, 0),
        },
        (None, Some(h)) if h > 0 => match aspect {
            Some(r) => ((h as f32 * r).round().max(1.0) as u32, h),
            None => (0, 0),
        },
        (Some(0), _) | (_, Some(0)) => (0, 0),
        (None, None) => match (svg.intrinsic_width(), svg.intrinsic_height()) {
            (Some(w), Some(h)) if w > 0.0 && h > 0.0 => (w.round() as u32, h.round() as u32),
            (Some(w), None) if w > 0.0 => match aspect {
                Some(r) => (w.round() as u32, (w / r).round().max(1.0) as u32),
                None => (0, 0),
            },
            (None, Some(h)) if h > 0.0 => match aspect {
                Some(r) => ((h * r).round().max(1.0) as u32, h.round() as u32),
                None => (0, 0),
            },
            _ => (0, 0),
        },
        _ => (0, 0),
    };
    if w == 0 || h == 0 {
        return Some((0, 0, DecodedPixels::Owned(Vec::new())));
    }
    let (w, h) = if w > MAX_CANVAS_DIM
        || h > MAX_CANVAS_DIM
        || (w as u64) * (h as u64) > MAX_DECODE_PIXELS
    {
        let scale = (MAX_CANVAS_DIM as f64 / f64::from(w))
            .min(MAX_CANVAS_DIM as f64 / f64::from(h))
            .min((MAX_DECODE_PIXELS as f64 / (f64::from(w) * f64::from(h))).sqrt());
        (
            ((f64::from(w) * scale).round() as u32).clamp(1, MAX_CANVAS_DIM),
            ((f64::from(h) * scale).round() as u32).clamp(1, MAX_CANVAS_DIM),
        )
    } else {
        (w, h)
    };
    let tree_size = svg.tree.size();
    let tw = f64::from(tree_size.width());
    let th = f64::from(tree_size.height());
    if !(tw > 0.0 && th > 0.0) {
        return Some((0, 0, DecodedPixels::Owned(Vec::new())));
    }
    let transform = kurbo::Affine::scale_non_uniform(f64::from(w) / tw, f64::from(h) / th);
    let byte_len = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
    let mut rgba = vec![0u8; byte_len];
    let mut renderer = anyrender_vello_cpu::VelloCpuImageRenderer::new(w, h);
    renderer.render(
        |scene| {
            anyrender_svg::render_svg_tree(scene, &svg.tree, transform);
        },
        &mut rgba,
    );
    unpremultiply_rgba8_in_place(&mut rgba);
    Some((w, h, DecodedPixels::Owned(rgba)))
}

// Rust-side copy of the shim's img origin check: every URL the loader could have
// used for this <img> must be data/blob or same-origin with the document.
#[inline(never)]
fn img_origin_clean(handle: &DomHandle, internal_id: NodeId) -> bool {
    let loader_href = handle.base_url.clone();
    let base_href = handle.document_base_url();
    let doc_origin = origin_of(&loader_href);
    let doc = match handle.doc.try_borrow() {
        Ok(doc) => doc,
        Err(_) => return false,
    };
    let Some(node) = doc.get_node(internal_id) else {
        return false;
    };
    let Some(element) = node.element_data() else {
        return false;
    };
    let mut clean = true;
    let mut visit = |url: &str| {
        if !candidate_origin_clean(url, &loader_href, &doc_origin) {
            clean = false;
        }
        if clean
            && base_href != loader_href
            && !candidate_origin_clean(url, &base_href, &doc_origin)
        {
            clean = false;
        }
    };
    if let Some(src) = attr_value(element, &local_name!("src")) {
        if !src.is_empty() {
            visit(src);
        }
    }
    if let Some(srcset) = attr_value(element, &local_name!("srcset")) {
        visit_srcset(srcset, &mut visit);
    }
    let parent_picture = node.parent_id().filter(|&parent_id| {
        doc.get_node(parent_id)
            .and_then(|parent| parent.element_data())
            .is_some_and(|parent| {
                parent
                    .name
                    .local
                    .eq_ignore_ascii_case(&local_name!("picture"))
            })
    });
    if let Some(parent_id) = parent_picture {
        if let Some(parent_node) = doc.get_node(parent_id) {
            for child in parent_node.children() {
                if child == internal_id {
                    break;
                }
                let Some(child_element) = doc.get_node(child).and_then(|node| node.element_data())
                else {
                    continue;
                };
                if !child_element
                    .name
                    .local
                    .eq_ignore_ascii_case(&local_name!("source"))
                {
                    continue;
                }
                if let Some(srcset) = attr_value(child_element, &local_name!("srcset")) {
                    visit_srcset(srcset, &mut visit);
                }
            }
        }
    }
    clean
}

#[inline(never)]
fn source_origin_clean(handle: &DomHandle, source_node_id: u32, internal_id: NodeId) -> bool {
    let is_canvas = {
        let doc = match handle.doc.try_borrow() {
            Ok(doc) => doc,
            Err(_) => return false,
        };
        let Some(node) = doc.get_node(internal_id) else {
            return false;
        };
        let Some(element) = node.element_data() else {
            return false;
        };
        element
            .name
            .local
            .eq_ignore_ascii_case(&local_name!("canvas"))
    };
    if is_canvas {
        let clean_2d = match handle.canvas2d.try_borrow() {
            Ok(reg) => reg.is_origin_clean(source_node_id),
            Err(_) => false,
        };
        if !clean_2d {
            return false;
        }
        return match handle.webgl.try_borrow() {
            Ok(reg) => !reg.tainted.contains(&source_node_id),
            Err(_) => false,
        };
    }
    img_origin_clean(handle, internal_id)
}

/// Decoded RGBA8 pixels of an `<img>` or `<canvas>` source, materializing an
/// encoded image only when the document paints it.
fn decoded_image(
    handle: &DomHandle,
    source_node_id: u32,
    internal_id: NodeId,
) -> Option<(u32, u32, DecodedPixels)> {
    let is_source = |el: &&ElementData| {
        el.name.local.eq_ignore_ascii_case(&local_name!("img"))
            || el.name.local.eq_ignore_ascii_case(&local_name!("canvas"))
    };
    let (is_canvas, canvas_dims) = {
        let doc = handle.doc.try_borrow().ok()?;
        let node = doc.get_node(internal_id)?;
        let element = node.element_data().filter(is_source)?;
        let is_canvas = element
            .name
            .local
            .eq_ignore_ascii_case(&local_name!("canvas"));
        let canvas_dims = is_canvas.then(|| {
            (
                attr_value(element, &local_name!("width"))
                    .and_then(parse_html_dim_attr)
                    .unwrap_or(300),
                attr_value(element, &local_name!("height"))
                    .and_then(parse_html_dim_attr)
                    .unwrap_or(150),
            )
        });
        (is_canvas, canvas_dims)
    };
    // A <canvas> source may have no presented image yet, so read its live
    // backing store instead. The borrow drops before the caller takes webgl.
    if is_canvas {
        if let Ok(mut reg) = handle.canvas2d.try_borrow_mut() {
            if !reg.is_origin_clean(source_node_id) {
                return None;
            }
            if let Some((w, h, rgba)) = reg.read_rgba(source_node_id) {
                return Some((w, h, DecodedPixels::Owned(rgba)));
            }
        }
        let clean = handle
            .webgl
            .try_borrow()
            .ok()
            .is_some_and(|reg| !reg.tainted.contains(&source_node_id));
        if !clean {
            return None;
        }
        if let Some(pixels) = webgl_framebuffer(handle, source_node_id) {
            return Some(pixels);
        }
        let (w, h) = canvas_dims.unwrap_or((300, 150));
        if w == 0 || h == 0 {
            return Some((0, 0, DecodedPixels::Owned(Vec::new())));
        }
        if w > MAX_CANVAS_DIM || h > MAX_CANVAS_DIM || (w as u64) * (h as u64) > MAX_DECODE_PIXELS {
            return None;
        }
        return Some((
            w,
            h,
            DecodedPixels::Owned(vec![0u8; (w as usize) * (h as usize) * 4]),
        ));
    }
    let svg_info = {
        let doc = handle.doc.try_borrow().ok()?;
        let node = doc.get_node(internal_id)?;
        let element = node.element_data().filter(is_source)?;
        element.svg_image_data().map(|svg| {
            let attr_w = attr_value(element, &local_name!("width")).and_then(parse_html_dim_attr);
            let attr_h = attr_value(element, &local_name!("height")).and_then(parse_html_dim_attr);
            (svg.clone(), attr_w, attr_h)
        })
    };
    if let Some((svg, attr_w, attr_h)) = svg_info {
        return rasterize_svg_image(&svg, attr_w, attr_h);
    }
    let encoded = {
        let doc = handle.doc.try_borrow().ok()?;
        let node = doc.get_node(internal_id)?;
        let element = node.element_data().filter(is_source)?;
        let image = element.raster_image_data()?;
        if !image.encoded {
            return Some((
                image.width,
                image.height,
                DecodedPixels::Blob(image.data.clone()),
            ));
        }
        image.data.clone()
    };
    // Decode encoded <img> bytes directly so EXIF orientation and 16-bit channels
    // are preserved without materializing a second copy into the document.
    decode_transient(&encoded)
}

/// A `getActiveUniform`/`getActiveAttrib` entry.
#[derive(serde::Serialize)]
struct ActiveInfo<'a> {
    name: &'a str,
    size: u32,
    #[serde(rename = "type")]
    ty: u32,
}

/// A `getShaderPrecisionFormat` result.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct PrecisionFormat {
    range_min: i32,
    range_max: i32,
    precision: i32,
}

/// The `WebGLContextAttributes` this renderer answers `getContextAttributes` with.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct ContextAttributes {
    alpha: bool,
    depth: bool,
    stencil: bool,
    antialias: bool,
    premultiplied_alpha: bool,
    preserve_drawing_buffer: bool,
    fail_if_major_performance_caveat: bool,
    desynchronized: bool,
    power_preference: &'static str,
    xr_compatible: bool,
}

#[wasm_bindgen]
impl DomHandle {
    #[wasm_bindgen(js_name = "webglCreate")]
    #[allow(
        clippy::too_many_arguments,
        reason = "The wasm ABI exposes the context attributes as flat arguments."
    )]
    pub fn webgl_create(
        &self,
        node_id: u32,
        width: u32,
        height: u32,
        webgl2: bool,
        alpha: bool,
        depth: bool,
        stencil: bool,
        premult: bool,
        preserve: bool,
        antialias: bool,
    ) -> bool {
        // A canvas created after layout already knows its box, so frame 1 renders capped.
        let box_size = clampable_display_box(
            self.resolve_node_id(node_id)
                .and_then(|internal_id| display_box(self, internal_id)),
        );
        let Ok(mut registry) = self.webgl.try_borrow_mut() else {
            return false;
        };
        // A drawing buffer never exceeds the advertised viewport limit; resize preserves the
        // viewport, so the initial session size has to match the clamped buffer from creation.
        let max_side = max_backing_side(WEBGL_MAX_MEMORY_BYTES);
        let requested_width = width.min(max_side);
        let requested_height = height.min(max_side);
        if registry.contexts.contains_key(&node_id) {
            registry.release(node_id);
        }
        loop {
            // Charge the whole isolate: a per-context cap alone lets several canvases sum past it.
            let used: usize = registry
                .contexts
                .iter()
                .filter(|(id, _)| **id != node_id)
                .map(|(_, ctx)| ctx.memory_used_bytes())
                .sum();
            let remaining = WEBGL_ISOLATE_MAX_MEMORY_BYTES.saturating_sub(used);
            if remaining < WEBGL_MIN_CONTEXT_MEMORY_BYTES {
                let Some(victim) = registry.oldest_other_context(node_id) else {
                    return false;
                };
                registry.release(victim);
                #[cfg(target_arch = "wasm32")]
                crate::js::webgl_fastpath::release(victim);
                continue;
            }
            let max_memory_bytes = WEBGL_MAX_MEMORY_BYTES.min(remaining);
            let side = max_backing_side(max_memory_bytes);
            let (width, height) = if requested_width > side || requested_height > side {
                match registry.oldest_other_context(node_id) {
                    Some(victim) => {
                        registry.release(victim);
                        #[cfg(target_arch = "wasm32")]
                        crate::js::webgl_fastpath::release(victim);
                        continue;
                    }
                    // No context can be freed: fall back to the smaller advertised side.
                    None => (requested_width.min(side), requested_height.min(side)),
                }
            } else {
                (requested_width, requested_height)
            };
            let config = ContextConfig {
                width,
                height,
                api: if webgl2 { GlApi::WebGl2 } else { GlApi::WebGl1 },
                depth,
                stencil,
                alpha,
                premultiplied_alpha: premult,
                preserve_drawing_buffer: preserve,
                max_memory_bytes,
            };
            match GlContext::new(config) {
                Ok(mut ctx) => {
                    ctx.set_antialias(antialias);
                    ctx.set_quality(GlQuality::balanced());
                    if let Some((display_width, display_height)) = box_size {
                        ctx.set_display_size(display_width, display_height);
                    }
                    registry.contexts.insert(node_id, Box::new(ctx));
                    registry.context_order.push(node_id);
                    registry.drawn_notified.remove(&node_id);
                    registry.last_present.remove(&node_id);
                    registry.tainted.remove(&node_id);
                    return true;
                }
                Err(_) => {
                    // Over-budget creation evicts the oldest live context, as browsers lose the
                    // oldest WebGL context when too many are active.
                    let Some(victim) = registry.oldest_other_context(node_id) else {
                        return false;
                    };
                    registry.release(victim);
                    #[cfg(target_arch = "wasm32")]
                    crate::js::webgl_fastpath::release(victim);
                }
            }
        }
    }

    #[wasm_bindgen(js_name = "webglResize")]
    pub fn webgl_resize(&self, node_id: u32, width: u32, height: u32) {
        with_context(self, node_id, |ctx| {
            let _ = ctx.resize(width, height);
        });
        if let Ok(mut registry) = self.webgl.try_borrow_mut() {
            registry.last_present.remove(&node_id);
        }
    }

    #[wasm_bindgen(js_name = "webglDrawingBufferStorage")]
    pub fn webgl_drawing_buffer_storage(&self, node_id: u32, format: u32, width: u32, height: u32) {
        with_context(self, node_id, |ctx| {
            let _ = ctx.set_drawing_buffer_storage(format, width, height);
        });
        if let Ok(mut registry) = self.webgl.try_borrow_mut() {
            registry.last_present.remove(&node_id);
        }
    }

    #[wasm_bindgen(js_name = "webglExec")]
    pub fn webgl_exec(&self, node_id: u32, cmds: &[u8]) -> i32 {
        self.webgl_exec_inner(node_id, cmds)
    }

    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    fn webgl_exec_inner(&self, node_id: u32, cmds: &[u8]) -> i32 {
        let Ok(mut registry) = self.webgl.try_borrow_mut() else {
            return -2;
        };
        let result = match registry.contexts.get_mut(&node_id) {
            Some(ctx) => {
                let ctx: &mut GlContext = ctx;
                panic::catch_unwind(panic::AssertUnwindSafe(|| execute_commands(ctx, cmds)))
            }
            None => return -1,
        };
        match result {
            Ok(Ok(_)) => 0,
            Ok(Err(_)) => -2,
            Err(_) => {
                registry.contexts.remove(&node_id);
                -3
            }
        }
    }

    #[wasm_bindgen(js_name = "webglPresent")]
    pub fn webgl_present(&self, node_id: u32, force: bool) -> i32 {
        self.webgl_present_inner(node_id, force)
    }

    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    fn webgl_present_inner(&self, node_id: u32, force: bool) -> i32 {
        let Some(internal_id) = self.resolve_node_id(node_id) else {
            return -1;
        };
        let box_size = clampable_display_box(display_box(self, internal_id));
        let mut registry = match self.webgl.try_borrow_mut() {
            Ok(registry) => registry,
            Err(_) => return -2,
        };
        registry.drawn_notified.remove(&node_id);
        let prev = registry
            .last_present
            .get(&node_id)
            .map(|(w, h, hash, frame)| (*w, *h, *hash, frame.clone()));
        let Some(ctx) = registry.contexts.get_mut(&node_id) else {
            return -1;
        };
        let ctx: &mut GlContext = ctx;
        // Keep one catch_unwind in `webgl_present` so wasm32 CFGStackify never sees two regions.
        let rendered = panic::catch_unwind(panic::AssertUnwindSafe(|| {
            let dirty = ctx.take_dirty();
            if !dirty && !force {
                return None;
            }
            let attrs = ctx.get_context_attributes();
            let needs_unpremul = attrs.premultiplied_alpha && attrs.alpha;
            present_frame(ctx, prev.as_ref(), needs_unpremul)
        }));
        let rendered = match rendered {
            Ok(rendered) => rendered,
            Err(_) => {
                registry.contexts.remove(&node_id);
                return -3;
            }
        };
        let Some((width, height, hash, rgba)) = rendered else {
            // Apply the display-box cap even on a no-op present so the first drawn frame
            // after layout already renders at the display box size.
            if let Some((display_width, display_height)) = box_size {
                let has_content = registry.last_present.contains_key(&node_id);
                if let Some(ctx) = registry.contexts.get_mut(&node_id) {
                    if !would_wipe_preserved(ctx, has_content) {
                        ctx.set_display_size(display_width, display_height);
                    }
                }
            }
            return 2;
        };
        let rgba = Arc::new(rgba);
        registry
            .last_present
            .insert(node_id, (width, height, hash, Arc::downgrade(&rgba)));
        drop(registry);
        let mut doc = match self.doc.try_borrow_mut() {
            Ok(doc) => doc,
            Err(_) => return -2,
        };
        let rc = doc.kitesurf_set_canvas_image(internal_id, width, height, Arc::clone(&rgba));
        drop(doc);
        if rc >= 0 {
            let ptr = rgba.as_ptr() as usize;
            let len = rgba.len();
            remember_presented_hash(ptr, len, hash, rgba);
        }
        if rc == 1 {
            self.layout_dirty.set(true);
        }
        // Cap the next frame only after this one is published, so the resize never discards
        // the pixels just read out.
        if let Some((display_width, display_height)) = box_size {
            if let Ok(mut registry) = self.webgl.try_borrow_mut() {
                let has_content = registry.last_present.contains_key(&node_id);
                if let Some(ctx) = registry.contexts.get_mut(&node_id) {
                    if !would_wipe_preserved(ctx, has_content) {
                        ctx.set_display_size(display_width, display_height);
                    }
                }
            }
        }
        rc
    }

    #[wasm_bindgen(js_name = "webglEndFrame")]
    pub fn webgl_end_frame(&self, node_id: u32) {
        with_context(self, node_id, |ctx| ctx.end_frame());
    }

    #[wasm_bindgen(js_name = "webglRelease")]
    pub fn webgl_release(&self, node_id: u32) {
        if let Ok(mut registry) = self.webgl.try_borrow_mut() {
            registry.release(node_id);
        }
        #[cfg(target_arch = "wasm32")]
        crate::js::webgl_fastpath::release(node_id);
    }

    /// Registers one live context with the Boa fast path: `flush` drains the queued
    /// command bytes, `mark_drawn` schedules the present, `extract_loc` maps a
    /// `WebGLUniformLocation` to its GL name (-1 inactive, -2 not a location).
    #[wasm_bindgen(js_name = "webglBindFastPath")]
    pub fn webgl_bind_fast_path(
        &self,
        gl: JsValue,
        node_id: u32,
        flush: js_sys::Function,
        mark_drawn: js_sys::Function,
        extract_loc: js_sys::Function,
    ) {
        #[cfg(target_arch = "wasm32")]
        crate::js::webgl_fastpath::bind(
            std::rc::Rc::downgrade(&self.webgl),
            gl,
            node_id,
            flush,
            mark_drawn,
            extract_loc,
        );
        #[cfg(not(target_arch = "wasm32"))]
        let _ = (gl, node_id, flush, mark_drawn, extract_loc);
    }

    #[wasm_bindgen(js_name = "webglCreateObject")]
    pub fn webgl_create_object(&self, node_id: u32, kind: u32, extra: u32) -> u32 {
        with_context(self, node_id, |ctx| match kind {
            1 => ctx.create_buffer(),
            2 => ctx.create_shader(extra),
            3 => ctx.create_program(),
            4 => ctx.create_texture(),
            5 => ctx.create_framebuffer(),
            6 => ctx.create_renderbuffer(),
            7 => ctx.create_vertex_array(),
            8 => ctx.create_sampler(),
            9 => ctx.create_transform_feedback(),
            _ => 0,
        })
        .unwrap_or(0)
    }

    #[wasm_bindgen(js_name = "webglDeleteObject")]
    pub fn webgl_delete_object(&self, node_id: u32, kind: u32, id: u32) -> bool {
        with_context(self, node_id, |ctx| match kind {
            1 => {
                ctx.delete_buffer(id);
                true
            }
            2 => {
                ctx.delete_shader(id);
                true
            }
            3 => {
                ctx.delete_program(id);
                true
            }
            4 => {
                ctx.delete_texture(id);
                true
            }
            5 => {
                ctx.delete_framebuffer(id);
                true
            }
            6 => {
                ctx.delete_renderbuffer(id);
                true
            }
            7 => {
                ctx.delete_vertex_array(id);
                true
            }
            8 => {
                ctx.delete_sampler(id);
                true
            }
            9 => ctx.delete_transform_feedback(id),
            _ => true,
        })
        .unwrap_or(false)
    }

    #[wasm_bindgen(js_name = "webglShaderSource")]
    pub fn webgl_shader_source(&self, node_id: u32, shader: u32, source: &str) {
        with_context(self, node_id, |ctx| ctx.shader_source(shader, source));
    }

    #[wasm_bindgen(js_name = "webglCompileShader")]
    pub fn webgl_compile_shader(&self, node_id: u32, shader: u32) {
        with_context(self, node_id, |ctx| {
            let _ = ctx.compile_shader(shader);
        });
    }

    #[wasm_bindgen(js_name = "webglAttachShader")]
    pub fn webgl_attach_shader(&self, node_id: u32, program: u32, shader: u32) {
        with_context(self, node_id, |ctx| ctx.attach_shader(program, shader));
    }

    #[wasm_bindgen(js_name = "webglDetachShader")]
    pub fn webgl_detach_shader(&self, node_id: u32, program: u32, shader: u32) {
        with_context(self, node_id, |ctx| ctx.detach_shader(program, shader));
    }

    #[wasm_bindgen(js_name = "webglBindAttribLocation")]
    pub fn webgl_bind_attrib_location(&self, node_id: u32, program: u32, index: u32, name: &str) {
        with_context(self, node_id, |ctx| {
            ctx.bind_attrib_location(program, index, name);
        });
    }

    #[wasm_bindgen(js_name = "webglLinkProgram")]
    pub fn webgl_link_program(&self, node_id: u32, program: u32) {
        with_context(self, node_id, |ctx| {
            let _ = ctx.link_program(program);
        });
    }

    #[wasm_bindgen(js_name = "webglValidateProgram")]
    pub fn webgl_validate_program(&self, node_id: u32, program: u32) {
        // `GlContext` validates everything it can while linking, so there is no second pass.
        let _ = (node_id, program);
    }

    /// Emits the linked fragment program as a standalone Gale `wasm32+simd128` module.
    ///
    /// Returns `{ wasm, digest, buildId, abiVersion, inputs, uniforms, hasDiscard, usesAux }`,
    /// or `undefined` when the fragment bytecode is outside the emitter's covered set.
    #[wasm_bindgen(js_name = "webglEmitProgramWasm")]
    pub fn webgl_emit_program_wasm(&self, node_id: u32, program: u32) -> JsValue {
        let module = with_context(self, node_id, |ctx| ctx.emit_program_wasm(program)).flatten();
        match module {
            Some(module) => emitted_module_to_js(&module),
            None => JsValue::UNDEFINED,
        }
    }

    /// Installs a compiled Wasm fragment kernel living in `table_index` on a linked program.
    ///
    /// Returns `false` when the slot or the program cannot take a compiled kernel, so the
    /// caller keeps the VM path.
    #[wasm_bindgen(js_name = "webglAttachCompiledFs")]
    #[allow(
        clippy::too_many_arguments,
        reason = "The wasm ABI exposes the kernel metadata as flat arguments."
    )]
    pub fn webgl_attach_compiled_fs(
        &self,
        node_id: u32,
        program: u32,
        table_index: u32,
        inputs: u8,
        uniforms: u8,
        has_discard: bool,
        uses_aux: bool,
    ) -> bool {
        let Some(shader) = crate::webgl_gale::frag_shader_from_table_index(
            table_index,
            inputs,
            uniforms,
            has_discard,
            uses_aux,
        ) else {
            return false;
        };
        with_context(self, node_id, |ctx| ctx.attach_compiled_fs(program, shader)).unwrap_or(false)
    }

    #[wasm_bindgen(js_name = "webglTexParameterf")]
    pub fn webgl_tex_parameterf(&self, node_id: u32, target: u32, pname: u32, param: f32) {
        with_context(self, node_id, |ctx| {
            ctx.tex_parameterf(target, pname, param);
        });
    }

    #[wasm_bindgen(js_name = "webglSamplerParameterf")]
    pub fn webgl_sampler_parameterf(&self, node_id: u32, sampler: u32, pname: u32, param: f32) {
        // Sampler objects only expose the integer setter, so a fractional LOD keeps its floor.
        with_context(self, node_id, |ctx| {
            ctx.sampler_parameteri(sampler, pname, param as i32);
        });
    }

    #[wasm_bindgen(js_name = "webglCopyTexImage2D")]
    #[allow(
        clippy::too_many_arguments,
        reason = "The wasm ABI exposes the copy rectangle as flat arguments."
    )]
    pub fn webgl_copy_tex_image_2d(
        &self,
        node_id: u32,
        target: u32,
        level: i32,
        internal: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        border: i32,
    ) {
        // WebGL requires a zero border, so there is nothing to forward.
        let _ = border;
        with_context(self, node_id, |ctx| {
            ctx.copy_tex_image_2d(target, level, internal, x, y, w, h);
        });
    }

    #[wasm_bindgen(js_name = "webglCopyTexSubImage3D")]
    #[allow(
        clippy::too_many_arguments,
        reason = "The wasm ABI exposes the copy rectangle as flat arguments."
    )]
    pub fn webgl_copy_tex_sub_image_3d(
        &self,
        node_id: u32,
        target: u32,
        level: i32,
        xoff: i32,
        yoff: i32,
        zoff: i32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
    ) {
        with_context(self, node_id, |ctx| {
            ctx.copy_tex_sub_image_3d(target, level, xoff, yoff, zoff, x, y, w, h);
        });
    }

    #[wasm_bindgen(js_name = "webglClearBufferiv")]
    pub fn webgl_clear_bufferiv(&self, node_id: u32, buffer: u32, drawbuffer: i32, values: &[i32]) {
        with_context(self, node_id, |ctx| {
            ctx.clear_buffer_iv(buffer, drawbuffer as u32, values);
        });
    }

    #[wasm_bindgen(js_name = "webglClearBufferuiv")]
    pub fn webgl_clear_bufferuiv(
        &self,
        node_id: u32,
        buffer: u32,
        drawbuffer: i32,
        values: &[u32],
    ) {
        with_context(self, node_id, |ctx| {
            ctx.clear_buffer_uiv(buffer, drawbuffer as u32, values);
        });
    }

    #[wasm_bindgen(js_name = "webglClearBufferfi")]
    pub fn webgl_clear_bufferfi(
        &self,
        node_id: u32,
        buffer: u32,
        drawbuffer: i32,
        depth: f32,
        stencil: i32,
    ) {
        with_context(self, node_id, |ctx| {
            ctx.clear_bufferfi(buffer, drawbuffer as u32, depth, stencil);
        });
    }

    #[wasm_bindgen(js_name = "webglUniformUiv")]
    pub fn webgl_uniform_uiv(&self, node_id: u32, loc: i32, comps: u32, values: &[u32]) {
        with_context(self, node_id, |ctx| match comps {
            1 => ctx.uniform_1uiv(loc, values),
            2 => ctx.uniform_2uiv(loc, values),
            3 => ctx.uniform_3uiv(loc, values),
            4 => ctx.uniform_4uiv(loc, values),
            _ => {}
        });
    }

    #[wasm_bindgen(js_name = "webglUniformMatrixNonSq")]
    pub fn webgl_uniform_matrix_non_sq(
        &self,
        node_id: u32,
        loc: i32,
        cols: u32,
        rows: u32,
        transpose: bool,
        values: &[f32],
    ) {
        with_context(self, node_id, |ctx| match (cols, rows) {
            (2, 3) => ctx.uniform_matrix_2x3fv(loc, transpose, values),
            (3, 2) => ctx.uniform_matrix_3x2fv(loc, transpose, values),
            (2, 4) => ctx.uniform_matrix_2x4fv(loc, transpose, values),
            (4, 2) => ctx.uniform_matrix_4x2fv(loc, transpose, values),
            (3, 4) => ctx.uniform_matrix_3x4fv(loc, transpose, values),
            (4, 3) => ctx.uniform_matrix_4x3fv(loc, transpose, values),
            _ => {}
        });
    }

    #[wasm_bindgen(js_name = "webglVertexAttribI4")]
    #[allow(clippy::too_many_arguments)]
    pub fn webgl_vertex_attrib_i4(
        &self,
        node_id: u32,
        index: u32,
        unsigned: bool,
        x: i32,
        y: i32,
        z: i32,
        w: i32,
    ) {
        with_context(self, node_id, |ctx| {
            if unsigned {
                ctx.vertex_attrib_i4ui(index, x as u32, y as u32, z as u32, w as u32);
            } else {
                ctx.vertex_attrib_i4i(index, x, y, z, w);
            }
        });
    }

    #[wasm_bindgen(js_name = "webglDrawRangeElements")]
    #[allow(clippy::too_many_arguments)]
    pub fn webgl_draw_range_elements(
        &self,
        node_id: u32,
        mode: u32,
        start: u32,
        end: u32,
        count: i32,
        ty: u32,
        offset: u32,
    ) {
        with_context(self, node_id, |ctx| {
            ctx.draw_range_elements(mode, start, end, count, ty, offset as usize);
        });
    }

    #[wasm_bindgen(js_name = "webglTransformFeedbackVaryings")]
    pub fn webgl_transform_feedback_varyings(
        &self,
        node_id: u32,
        program: u32,
        varyings: js_sys::Array,
        buffer_mode: u32,
    ) {
        let names: Vec<String> = varyings
            .iter()
            .filter_map(|value| value.as_string())
            .collect();
        with_context(self, node_id, |ctx| {
            ctx.transform_feedback_varyings(program, names, buffer_mode);
        });
    }

    #[wasm_bindgen(js_name = "webglGetTransformFeedbackVarying")]
    pub fn webgl_get_transform_feedback_varying(
        &self,
        node_id: u32,
        program: u32,
        index: u32,
    ) -> JsValue {
        let info = with_context(self, node_id, |ctx| {
            ctx.get_transform_feedback_varying(program, index)
        });
        match info {
            Some(Some((name, ty, size))) => to_js(&ActiveInfo {
                name: &name,
                size: size as u32,
                ty,
            }),
            _ => JsValue::NULL,
        }
    }

    #[wasm_bindgen(js_name = "webglGetIndexedParameter")]
    pub fn webgl_get_indexed_parameter(&self, node_id: u32, target: u32, index: u32) -> JsValue {
        match with_context(self, node_id, |ctx| {
            ctx.get_indexed_parameter(target, index)
        }) {
            Some(value) => parameter_to_js(value),
            None => JsValue::NULL,
        }
    }

    #[wasm_bindgen(js_name = "webglBeginQuery")]
    pub fn webgl_begin_query(&self, node_id: u32, target: u32) {
        with_context(self, node_id, |ctx| ctx.begin_query(target));
    }

    #[wasm_bindgen(js_name = "webglEndQuery")]
    pub fn webgl_end_query(&self, node_id: u32, target: u32) {
        with_context(self, node_id, |ctx| ctx.end_query(target));
    }

    #[wasm_bindgen(js_name = "webglGetQueryResult")]
    pub fn webgl_get_query_result(&self, node_id: u32, target: u32) -> i32 {
        with_context(self, node_id, |ctx| ctx.query_result(target)).unwrap_or(0)
    }

    #[wasm_bindgen(js_name = "webglGetError")]
    pub fn webgl_get_error(&self, node_id: u32) -> u32 {
        with_context(self, node_id, |ctx| ctx.get_error()).unwrap_or(constants::NO_ERROR)
    }

    #[wasm_bindgen(js_name = "webglIsEnabled")]
    pub fn webgl_is_enabled(&self, node_id: u32, cap: u32) -> bool {
        with_context(self, node_id, |ctx| ctx.is_enabled(cap)).unwrap_or(false)
    }

    #[wasm_bindgen(js_name = "webglGetParameter")]
    pub fn webgl_get_parameter(&self, node_id: u32, pname: u32) -> JsValue {
        match with_context(self, node_id, |ctx| ctx.get_parameter(pname)) {
            Some(value) => parameter_to_js(value),
            None => JsValue::NULL,
        }
    }

    #[wasm_bindgen(js_name = "webglGetVertexAttrib")]
    pub fn webgl_get_vertex_attrib(&self, node_id: u32, index: u32, pname: u32) -> JsValue {
        match with_context(self, node_id, |ctx| ctx.get_vertex_attrib(index, pname)) {
            Some(Some(value)) => parameter_to_js(value),
            _ => JsValue::NULL,
        }
    }

    #[wasm_bindgen(js_name = "webglGetVertexAttribOffset")]
    pub fn webgl_get_vertex_attrib_offset(&self, node_id: u32, index: u32, pname: u32) -> u32 {
        with_context(self, node_id, |ctx| {
            ctx.get_vertex_attrib_offset(index, pname)
        })
        .unwrap_or(0)
    }

    #[wasm_bindgen(js_name = "webglGetUniform")]
    pub fn webgl_get_uniform(&self, node_id: u32, program: u32, location: i32) -> JsValue {
        match with_context(self, node_id, |ctx| ctx.get_uniform(program, location)) {
            Some(Some(value)) => parameter_to_js(value),
            _ => JsValue::NULL,
        }
    }

    #[wasm_bindgen(js_name = "webglGetShaderParameter")]
    pub fn webgl_get_shader_parameter(&self, node_id: u32, shader: u32, pname: u32) -> Option<i32> {
        with_context(self, node_id, |ctx| ctx.get_shader_parameter(shader, pname)).flatten()
    }

    #[wasm_bindgen(js_name = "webglGetShaderInfoLog")]
    pub fn webgl_get_shader_info_log(&self, node_id: u32, shader: u32) -> String {
        with_context(self, node_id, |ctx| {
            ctx.get_shader_info_log(shader).to_string()
        })
        .unwrap_or_default()
    }

    #[wasm_bindgen(js_name = "webglGetShaderSource")]
    pub fn webgl_get_shader_source(&self, node_id: u32, shader: u32) -> String {
        with_context(self, node_id, |ctx| ctx.get_shader_source(shader))
            .flatten()
            .unwrap_or_default()
    }

    #[wasm_bindgen(js_name = "webglGetProgramParameter")]
    pub fn webgl_get_program_parameter(
        &self,
        node_id: u32,
        program: u32,
        pname: u32,
    ) -> Option<i32> {
        with_context(self, node_id, |ctx| {
            ctx.get_program_parameter(program, pname)
        })
        .flatten()
    }

    #[wasm_bindgen(js_name = "webglGetProgramInfoLog")]
    pub fn webgl_get_program_info_log(&self, node_id: u32, program: u32) -> String {
        with_context(self, node_id, |ctx| {
            ctx.get_program_info_log(program).to_string()
        })
        .unwrap_or_default()
    }

    #[wasm_bindgen(js_name = "webglGetUniformLocation")]
    pub fn webgl_get_uniform_location(&self, node_id: u32, program: u32, name: &str) -> i32 {
        with_context(self, node_id, |ctx| ctx.get_uniform_location(program, name)).unwrap_or(-1)
    }

    #[wasm_bindgen(js_name = "webglGetAttribLocation")]
    pub fn webgl_get_attrib_location(&self, node_id: u32, program: u32, name: &str) -> i32 {
        with_context(self, node_id, |ctx| ctx.get_attrib_location(program, name)).unwrap_or(-1)
    }

    #[wasm_bindgen(js_name = "webglGetFragDataLocation")]
    pub fn webgl_get_frag_data_location(&self, node_id: u32, program: u32, name: &str) -> i32 {
        with_context(self, node_id, |ctx| {
            ctx.get_frag_data_location(program, name)
        })
        .unwrap_or(-1)
    }

    #[wasm_bindgen(js_name = "webglGetActiveUniform")]
    pub fn webgl_get_active_uniform(&self, node_id: u32, program: u32, index: u32) -> JsValue {
        let info = with_context(self, node_id, |ctx| {
            ctx.active_uniforms(program).into_iter().nth(index as usize)
        });
        match info {
            Some(Some((name, size, ty))) => to_js(&ActiveInfo {
                name: &name,
                size,
                ty,
            }),
            _ => JsValue::NULL,
        }
    }

    #[wasm_bindgen(js_name = "webglGetActiveAttrib")]
    pub fn webgl_get_active_attrib(&self, node_id: u32, program: u32, index: u32) -> JsValue {
        let info = with_context(self, node_id, |ctx| {
            ctx.get_active_attribs(program)
                .into_iter()
                .nth(index as usize)
        });
        match info {
            Some(Some((name, size, ty))) => to_js(&ActiveInfo {
                name: &name,
                size,
                ty,
            }),
            _ => JsValue::NULL,
        }
    }

    #[wasm_bindgen(js_name = "webglGetUniformBlockIndex")]
    pub fn webgl_get_uniform_block_index(&self, node_id: u32, program: u32, name: &str) -> u32 {
        with_context(self, node_id, |ctx| {
            ctx.get_uniform_block_index(program, name)
        })
        .unwrap_or(constants::INVALID_INDEX)
    }

    #[wasm_bindgen(js_name = "webglGetActiveUniformBlockName")]
    pub fn webgl_get_active_uniform_block_name(
        &self,
        node_id: u32,
        program: u32,
        index: u32,
    ) -> String {
        with_context(self, node_id, |ctx| {
            ctx.get_active_uniform_block_name(program, index)
                .unwrap_or_default()
        })
        .unwrap_or_default()
    }

    #[wasm_bindgen(js_name = "webglGetUniformIndices")]
    pub fn webgl_get_uniform_indices(
        &self,
        node_id: u32,
        program: u32,
        names_joined: &str,
    ) -> JsValue {
        let names: Vec<String> = names_joined.split('\0').map(str::to_string).collect();
        match with_context(self, node_id, |ctx| {
            ctx.get_uniform_indices(program, &names)
        }) {
            Some(Some(indices)) => js_sys::Uint32Array::from(indices.as_slice()).into(),
            _ => JsValue::NULL,
        }
    }

    #[wasm_bindgen(js_name = "webglGetActiveUniformBlockParameter")]
    pub fn webgl_get_active_uniform_block_parameter(
        &self,
        node_id: u32,
        program: u32,
        block_index: u32,
        pname: u32,
    ) -> JsValue {
        match with_context(self, node_id, |ctx| {
            ctx.get_active_uniform_block_parameter(program, block_index, pname)
        }) {
            Some(Some(value)) => parameter_to_js(value),
            _ => JsValue::NULL,
        }
    }

    #[wasm_bindgen(js_name = "webglGetActiveUniforms")]
    pub fn webgl_get_active_uniforms(
        &self,
        node_id: u32,
        program: u32,
        indices: &[u32],
        pname: u32,
    ) -> JsValue {
        let values = with_context(self, node_id, |ctx| {
            ctx.get_active_uniforms(program, indices, pname)
        });
        let Some(Some(values)) = values else {
            return JsValue::NULL;
        };
        let array = js_sys::Array::new();
        if pname == constants::UNIFORM_IS_ROW_MAJOR {
            for value in values {
                array.push(&JsValue::from_bool(value != 0));
            }
        } else {
            for value in values {
                array.push(&JsValue::from_f64(value as f64));
            }
        }
        array.into()
    }

    #[wasm_bindgen(js_name = "webglCheckFramebufferStatus")]
    pub fn webgl_check_framebuffer_status(&self, node_id: u32, target: u32) -> u32 {
        with_context(self, node_id, |ctx| ctx.check_framebuffer_status(target)).unwrap_or(0)
    }

    #[wasm_bindgen(js_name = "webglGetSupportedExtensions")]
    pub fn webgl_get_supported_extensions(&self, node_id: u32) -> JsValue {
        let Some(extensions) = with_context(self, node_id, |ctx| ctx.get_supported_extensions())
        else {
            return JsValue::NULL;
        };
        let array = js_sys::Array::new();
        for &name in extensions {
            array.push(&JsValue::from_str(name));
        }
        array.into()
    }

    #[wasm_bindgen(js_name = "webglEnableExtension")]
    pub fn webgl_enable_extension(&self, node_id: u32, name: &str) {
        with_context(self, node_id, |ctx| ctx.enable_extension(name));
    }

    #[wasm_bindgen(js_name = "webglGetShaderPrecisionFormat")]
    pub fn webgl_get_shader_precision_format(
        &self,
        node_id: u32,
        stype: u32,
        ptype: u32,
    ) -> JsValue {
        let format = with_context(self, node_id, |ctx| {
            ctx.get_shader_precision_format(stype, ptype)
        });
        match format {
            Some(Some((range_min, range_max, precision))) => to_js(&PrecisionFormat {
                range_min,
                range_max,
                precision,
            }),
            _ => JsValue::NULL,
        }
    }

    #[wasm_bindgen(js_name = "webglGetContextAttributes")]
    pub fn webgl_get_context_attributes(&self, node_id: u32) -> JsValue {
        let attributes = with_context(self, node_id, |ctx| {
            let config = ctx.get_context_attributes();
            ContextAttributes {
                alpha: config.alpha,
                depth: config.depth,
                stencil: config.stencil,
                antialias: ctx.antialias_active(),
                premultiplied_alpha: config.premultiplied_alpha,
                preserve_drawing_buffer: config.preserve_drawing_buffer,
                fail_if_major_performance_caveat: false,
                desynchronized: false,
                power_preference: "default",
                xr_compatible: false,
            }
        });
        match attributes {
            Some(attributes) => to_js(&attributes),
            None => JsValue::NULL,
        }
    }

    #[wasm_bindgen(js_name = "webglIsContextLost")]
    pub fn webgl_is_context_lost(&self, node_id: u32) -> bool {
        with_context(self, node_id, |ctx| ctx.is_context_lost()).unwrap_or(true)
    }

    #[wasm_bindgen(js_name = "webglForceContextLoss")]
    pub fn webgl_force_context_loss(&self, node_id: u32) {
        with_context(self, node_id, |ctx| ctx.force_context_loss());
    }

    #[wasm_bindgen(js_name = "webglRestoreContext")]
    pub fn webgl_restore_context(&self, node_id: u32) {
        with_context(self, node_id, |ctx| ctx.restore_context());
    }

    #[wasm_bindgen(js_name = "webglGetTexParameter")]
    pub fn webgl_get_tex_parameter(&self, node_id: u32, target: u32, pname: u32) -> f64 {
        match with_context(self, node_id, |ctx| ctx.get_tex_parameter(target, pname)) {
            Some(ParameterValue::Int(value)) => value as f64,
            Some(ParameterValue::Float(value)) => value as f64,
            Some(ParameterValue::Bool(value)) => {
                if value {
                    1.0
                } else {
                    0.0
                }
            }
            _ => f64::NAN,
        }
    }

    #[wasm_bindgen(js_name = "webglGetBufferParameter")]
    pub fn webgl_get_buffer_parameter(&self, node_id: u32, target: u32, pname: u32) -> Option<i32> {
        parameter_opt_int(with_context(self, node_id, |ctx| {
            ctx.get_buffer_parameter(target, pname)
        }))
    }

    #[wasm_bindgen(js_name = "webglGetRenderbufferParameter")]
    pub fn webgl_get_renderbuffer_parameter(
        &self,
        node_id: u32,
        target: u32,
        pname: u32,
    ) -> Option<i32> {
        parameter_opt_int(with_context(self, node_id, |ctx| {
            ctx.get_renderbuffer_parameter(target, pname)
        }))
    }

    #[wasm_bindgen(js_name = "webglGetFramebufferAttachmentParameter")]
    pub fn webgl_get_framebuffer_attachment_parameter(
        &self,
        node_id: u32,
        target: u32,
        attachment: u32,
        pname: u32,
    ) -> Option<i32> {
        parameter_opt_int(with_context(self, node_id, |ctx| {
            ctx.get_framebuffer_attachment_parameter(target, attachment, pname)
        }))
    }

    #[wasm_bindgen(js_name = "webglGetBufferSubData")]
    pub fn webgl_get_buffer_sub_data(
        &self,
        node_id: u32,
        target: u32,
        src_byte_offset: u32,
        length: u32,
    ) -> Vec<u8> {
        // No buffer can exceed the per-context budget, so a longer request cannot be satisfied.
        if length as usize > WEBGL_MAX_MEMORY_BYTES {
            return Vec::new();
        }
        with_context(self, node_id, |ctx| {
            // Clamp to the bound buffer before allocating: a page can ask for 80 MiB from a
            // 4-byte buffer, and the reply becomes a second copy in the isolate.
            let size = match ctx.get_buffer_parameter(target, constants::BUFFER_SIZE) {
                ParameterValue::Int(size) if size > 0 => size as usize,
                _ => return Vec::new(),
            };
            let len = (length as usize).min(size.saturating_sub(src_byte_offset as usize));
            let mut out = vec![0u8; len];
            ctx.get_buffer_sub_data(target, src_byte_offset as usize, &mut out);
            out
        })
        .unwrap_or_default()
    }

    #[wasm_bindgen(js_name = "webglReadPixels")]
    #[allow(clippy::too_many_arguments)]
    pub fn webgl_read_pixels(
        &self,
        node_id: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        format: u32,
        ty: u32,
    ) -> Vec<u8> {
        if let Ok(registry) = self.webgl.try_borrow() {
            if registry.tainted.contains(&node_id) {
                return Vec::new();
            }
        }
        with_context(self, node_id, |ctx| {
            ctx.read_pixels_typed(x, y, w, h, format, ty)
        })
        .unwrap_or_default()
    }

    #[wasm_bindgen(js_name = "webglReadPixelsInto")]
    #[allow(
        clippy::too_many_arguments,
        reason = "The wasm ABI exposes the readback rectangle as flat arguments."
    )]
    pub fn webgl_read_pixels_into(
        &self,
        node_id: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        format: u32,
        ty: u32,
        dst: &js_sys::Uint8Array,
    ) -> u32 {
        if let Ok(registry) = self.webgl.try_borrow() {
            if registry.tainted.contains(&node_id) {
                return 0;
            }
        }
        let available = (dst.length() as usize).min(WEBGL_MAX_MEMORY_BYTES);
        let mut bytes = dst.subarray(0, available as u32).to_vec();
        let written = with_context(self, node_id, |ctx| {
            ctx.read_pixels_into(x, y, w, h, format, ty, &mut bytes)
        })
        .unwrap_or(0);
        if written > 0 {
            let copied = written.min(bytes.len());
            dst.subarray(0, copied as u32).copy_from(&bytes[..copied]);
        }
        written as u32
    }

    #[wasm_bindgen(js_name = "webglReadPixelsToPbo")]
    #[allow(
        clippy::too_many_arguments,
        reason = "The wasm ABI exposes the readback rectangle as flat arguments."
    )]
    pub fn webgl_read_pixels_to_pbo(
        &self,
        node_id: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        format: u32,
        ty: u32,
        offset: u32,
    ) {
        if let Ok(registry) = self.webgl.try_borrow() {
            if registry.tainted.contains(&node_id) {
                return;
            }
        }
        with_context(self, node_id, |ctx| {
            ctx.read_pixels_to_pbo(x, y, w, h, format, ty, offset as usize);
        });
    }

    #[wasm_bindgen(js_name = "webglMarkTainted")]
    #[inline(never)]
    pub fn webgl_mark_tainted(&self, node_id: u32) {
        if let Ok(mut registry) = self.webgl.try_borrow_mut() {
            registry.tainted.insert(node_id);
        }
    }

    #[wasm_bindgen(js_name = "webglUploadDomImage")]
    #[allow(
        clippy::too_many_arguments,
        reason = "The wasm ABI exposes the upload rectangle as flat arguments."
    )]
    pub fn webgl_upload_dom_image(
        &self,
        node_id: u32,
        target: u32,
        level: i32,
        internal_fmt: u32,
        format: u32,
        ty: u32,
        sub: bool,
        xoff: i32,
        yoff: i32,
        src_node_id: u32,
    ) -> bool {
        self.upload_dom_image_rect_inner(
            node_id,
            target,
            level,
            internal_fmt,
            None,
            None,
            1,
            format,
            ty,
            sub,
            false,
            xoff,
            yoff,
            0,
            src_node_id,
        )
    }

    #[wasm_bindgen(js_name = "webglUploadDomImageRect")]
    #[allow(
        clippy::too_many_arguments,
        reason = "The wasm ABI exposes the upload rectangle as flat arguments."
    )]
    pub fn webgl_upload_dom_image_rect(
        &self,
        node_id: u32,
        target: u32,
        level: i32,
        internal_fmt: u32,
        width: Option<i32>,
        height: Option<i32>,
        depth: i32,
        format: u32,
        ty: u32,
        sub: bool,
        is_3d: bool,
        xoff: i32,
        yoff: i32,
        zoff: i32,
        src_node_id: u32,
    ) -> bool {
        self.upload_dom_image_rect_inner(
            node_id,
            target,
            level,
            internal_fmt,
            width,
            height,
            depth,
            format,
            ty,
            sub,
            is_3d,
            xoff,
            yoff,
            zoff,
            src_node_id,
        )
    }

    #[wasm_bindgen(js_name = "webglUploadRgba8")]
    #[allow(
        clippy::too_many_arguments,
        reason = "The wasm ABI exposes the upload rectangle as flat arguments."
    )]
    pub fn webgl_upload_rgba8(
        &self,
        node_id: u32,
        target: u32,
        level: i32,
        internal_fmt: u32,
        width: i32,
        height: i32,
        depth: i32,
        format: u32,
        ty: u32,
        sub: bool,
        is_3d: bool,
        xoff: i32,
        yoff: i32,
        zoff: i32,
        src_w: u32,
        src_h: u32,
        rgba8: &[u8],
        is_image_bitmap: bool,
    ) -> bool {
        with_context(self, node_id, |ctx| match (sub, is_3d) {
            (true, true) => ctx.tex_sub_image_3d_from_rgba8(
                target,
                level,
                xoff,
                yoff,
                zoff,
                width,
                height,
                depth,
                format,
                ty,
                src_w,
                src_h,
                rgba8,
                is_image_bitmap,
            ),
            (false, true) => ctx.tex_image_3d_from_rgba8(
                target,
                level,
                internal_fmt,
                width,
                height,
                depth,
                format,
                ty,
                src_w,
                src_h,
                rgba8,
                is_image_bitmap,
            ),
            (true, false) => ctx.tex_sub_image_2d_from_rgba8(
                target,
                level,
                xoff,
                yoff,
                width,
                height,
                format,
                ty,
                src_w,
                src_h,
                rgba8,
                is_image_bitmap,
            ),
            (false, false) => ctx.tex_image_2d_from_rgba8(
                target,
                level,
                internal_fmt,
                width,
                height,
                format,
                ty,
                src_w,
                src_h,
                rgba8,
                is_image_bitmap,
            ),
        })
        .is_some()
    }

    #[wasm_bindgen(js_name = "webglTexPbo")]
    #[allow(
        clippy::too_many_arguments,
        reason = "The wasm ABI exposes the PBO upload rectangle as flat arguments."
    )]
    pub fn webgl_tex_pbo(
        &self,
        node_id: u32,
        is_3d: bool,
        is_sub: bool,
        target: u32,
        level: i32,
        internal_fmt: u32,
        x: i32,
        y: i32,
        z: i32,
        width: i32,
        height: i32,
        depth: i32,
        format: u32,
        ty: u32,
        offset: f64,
    ) {
        // Non-finite or out-of-range offsets become -1, which Rust rejects as INVALID_VALUE.
        let offset = if offset.is_finite() && offset >= 0.0 && offset <= i64::MAX as f64 {
            offset as i64
        } else {
            -1
        };
        with_context(self, node_id, |ctx| match (is_3d, is_sub) {
            (true, true) => ctx.tex_sub_image_3d_pbo(
                target, level, x, y, z, width, height, depth, format, ty, offset,
            ),
            (true, false) => ctx.tex_image_3d_pbo(
                target,
                level,
                internal_fmt,
                width,
                height,
                depth,
                format,
                ty,
                offset,
            ),
            (false, true) => {
                ctx.tex_sub_image_2d_pbo(target, level, x, y, width, height, format, ty, offset)
            }
            (false, false) => ctx.tex_image_2d_pbo(
                target,
                level,
                internal_fmt,
                width,
                height,
                format,
                ty,
                offset,
            ),
        });
    }

    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    #[allow(
        clippy::too_many_arguments,
        reason = "The wasm ABI exposes the upload rectangle as flat arguments."
    )]
    fn upload_dom_image_rect_inner(
        &self,
        node_id: u32,
        target: u32,
        level: i32,
        internal_fmt: u32,
        width: Option<i32>,
        height: Option<i32>,
        depth: i32,
        format: u32,
        ty: u32,
        sub: bool,
        is_3d: bool,
        xoff: i32,
        yoff: i32,
        zoff: i32,
        src_node_id: u32,
    ) -> bool {
        let Some(internal_id) = self.resolve_node_id(src_node_id) else {
            return false;
        };
        if !source_origin_clean(self, src_node_id, internal_id) {
            return false;
        }
        let Some((src_w_u32, src_h_u32, data)) = decoded_image(self, src_node_id, internal_id)
        else {
            return false;
        };
        let (Ok(src_w), Ok(src_h)) = (i32::try_from(src_w_u32), i32::try_from(src_h_u32)) else {
            return false;
        };
        let width = width.unwrap_or(src_w);
        let height = height.unwrap_or(src_h);
        let wide = data.as_u16();
        if let Some(samples) = wide {
            let supported = format == constants::RGBA
                && matches!(
                    ty,
                    constants::UNSIGNED_INT_2_10_10_10_REV | constants::FLOAT
                );
            if supported && width >= 0 && height >= 0 && depth >= 0 {
                let done = with_context(self, node_id, |ctx| {
                    let webgl2 = ctx.get_context_attributes().api == GlApi::WebGl2;
                    let state = snapshot_unpack(ctx, webgl2);
                    let max_bytes = ctx.get_context_attributes().max_memory_bytes;
                    let Some(bytes) = encode_wide_upload(
                        samples,
                        src_w_u32,
                        src_h_u32,
                        width as u32,
                        height as u32,
                        depth as u32,
                        format,
                        ty,
                        is_3d,
                        state,
                        max_bytes,
                    ) else {
                        return false;
                    };
                    apply_unpack(ctx, webgl2, UnpackState::tight());
                    match (sub, is_3d) {
                        (true, true) => ctx.tex_sub_image_3d(
                            target, level, xoff, yoff, zoff, width, height, depth, format, ty,
                            &bytes,
                        ),
                        (false, true) => ctx.tex_image_3d(
                            target,
                            level,
                            internal_fmt,
                            width,
                            height,
                            depth,
                            format,
                            ty,
                            Some(&bytes),
                        ),
                        (true, false) => ctx.tex_sub_image_2d(
                            target, level, xoff, yoff, width, height, format, ty, &bytes,
                        ),
                        (false, false) => ctx.tex_image_2d(
                            target,
                            level,
                            internal_fmt,
                            width,
                            height,
                            format,
                            ty,
                            Some(&bytes),
                        ),
                    }
                    apply_unpack(ctx, webgl2, state);
                    true
                })
                .unwrap_or(false);
                if done {
                    return true;
                }
            }
        }
        let fallback = wide.map(quantize_rgba16_to_rgba8);
        let pixels = fallback.as_deref().unwrap_or_else(|| data.as_slice());
        with_context(self, node_id, |ctx| match (sub, is_3d) {
            (true, true) => ctx.tex_sub_image_3d_from_rgba8(
                target, level, xoff, yoff, zoff, width, height, depth, format, ty, src_w_u32,
                src_h_u32, pixels, false,
            ),
            (false, true) => ctx.tex_image_3d_from_rgba8(
                target,
                level,
                internal_fmt,
                width,
                height,
                depth,
                format,
                ty,
                src_w_u32,
                src_h_u32,
                pixels,
                false,
            ),
            (true, false) => ctx.tex_sub_image_2d_from_rgba8(
                target, level, xoff, yoff, width, height, format, ty, src_w_u32, src_h_u32, pixels,
                false,
            ),
            (false, false) => ctx.tex_image_2d_from_rgba8(
                target,
                level,
                internal_fmt,
                width,
                height,
                format,
                ty,
                src_w_u32,
                src_h_u32,
                pixels,
                false,
            ),
        })
        .is_some()
    }

    /// Zero-copy `texImage2D` from a boa buffer source. Returns 1 when handled, 0 for
    /// a non-boa value, -1 without a context, -2 on a borrow conflict, and -3 on panic.
    #[wasm_bindgen(js_name = "webglTexImage2DBoa")]
    #[inline(never)]
    #[allow(
        clippy::too_many_arguments,
        reason = "The wasm ABI exposes the upload rectangle as flat arguments."
    )]
    pub fn webgl_tex_image_2d_boa(
        &self,
        node_id: u32,
        target: u32,
        level: i32,
        internal_fmt: u32,
        width: i32,
        height: i32,
        format: u32,
        ty: u32,
        value: JsValue,
        elem_offset: u32,
    ) -> i32 {
        #[cfg(target_arch = "wasm32")]
        let rc = webgl_tex_image_2d_boa_impl(
            self,
            node_id,
            target,
            level,
            internal_fmt,
            width,
            height,
            format,
            ty,
            &value,
            elem_offset,
        );
        #[cfg(not(target_arch = "wasm32"))]
        let rc = {
            let _ = (
                node_id,
                target,
                level,
                internal_fmt,
                width,
                height,
                format,
                ty,
                value,
                elem_offset,
            );
            0
        };
        rc
    }

    /// Zero-copy `texSubImage2D` from a boa buffer source; same return codes as
    /// `webglTexImage2DBoa`.
    #[wasm_bindgen(js_name = "webglTexSubImage2DBoa")]
    #[inline(never)]
    #[allow(
        clippy::too_many_arguments,
        reason = "The wasm ABI exposes the upload rectangle as flat arguments."
    )]
    pub fn webgl_tex_sub_image_2d_boa(
        &self,
        node_id: u32,
        target: u32,
        level: i32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        format: u32,
        ty: u32,
        value: JsValue,
        elem_offset: u32,
    ) -> i32 {
        #[cfg(target_arch = "wasm32")]
        let rc = webgl_tex_sub_image_2d_boa_impl(
            self,
            node_id,
            target,
            level,
            x,
            y,
            width,
            height,
            format,
            ty,
            &value,
            elem_offset,
        );
        #[cfg(not(target_arch = "wasm32"))]
        let rc = {
            let _ = (
                node_id,
                target,
                level,
                x,
                y,
                width,
                height,
                format,
                ty,
                value,
                elem_offset,
            );
            0
        };
        rc
    }

    /// Bytes of a boa-backed buffer source as a V8 `Uint8Array`, or `undefined`.
    #[wasm_bindgen(js_name = "webglUnwrapBuffer")]
    #[inline(never)]
    pub fn webgl_unwrap_buffer(&self, value: JsValue) -> JsValue {
        #[cfg(target_arch = "wasm32")]
        let out =
            crate::js::boa_bridge::boa_buffer_bytes(&value).map_or(JsValue::UNDEFINED, Into::into);
        #[cfg(not(target_arch = "wasm32"))]
        let out = {
            let _ = value;
            JsValue::UNDEFINED
        };
        out
    }

    /// Copies `data` into a boa-backed buffer source at `byte_offset`.
    #[wasm_bindgen(js_name = "webglWriteBuffer")]
    #[inline(never)]
    pub fn webgl_write_buffer(&self, value: JsValue, byte_offset: u32, data: &[u8]) -> bool {
        #[cfg(target_arch = "wasm32")]
        let written =
            crate::js::boa_bridge::boa_write_buffer_bytes(&value, byte_offset as usize, data);
        #[cfg(not(target_arch = "wasm32"))]
        let written = {
            let _ = (value, byte_offset, data);
            false
        };
        written
    }

    /// Copies a boa-backed view's elements straight into `dst`, the persistent
    /// staging array of one `uniform*`/`bufferData` call. Returns the byte count,
    /// -1 for a foreign or mismatched source, or `-(needed) - 2` when `dst` is
    /// too small. `elem_count < 0` copies every remaining element.
    #[wasm_bindgen(js_name = "webglCopyBoaBuffer")]
    #[inline(never)]
    pub fn webgl_copy_boa_buffer(
        &self,
        value: JsValue,
        expected_kind: u8,
        elem_offset: u32,
        elem_count: i32,
        dst: &js_sys::Uint8Array,
        dst_byte_offset: u32,
    ) -> i32 {
        #[cfg(target_arch = "wasm32")]
        let copied = crate::js::boa_bridge::boa_copy_typed_bytes(
            &value,
            expected_kind,
            elem_offset as usize,
            usize::try_from(elem_count).ok(),
            dst,
            dst_byte_offset,
        );
        #[cfg(not(target_arch = "wasm32"))]
        let copied = {
            let _ = (
                value,
                expected_kind,
                elem_offset,
                elem_count,
                dst,
                dst_byte_offset,
            );
            -1
        };
        copied
    }
}

/// Sets one property on a JS object, ignoring the failure of a non-extensible target.
fn set_prop(object: &js_sys::Object, key: &str, value: JsValue) {
    let _ = js_sys::Reflect::set(object, &JsValue::from_str(key), &value);
}

/// JS view of one emitted Gale shader module: bytes plus the metadata the linker needs.
fn emitted_module_to_js(module: &EmittedShaderModule) -> JsValue {
    let object = js_sys::Object::new();
    set_prop(
        &object,
        "wasm",
        js_sys::Uint8Array::from(module.wasm_bytes.as_slice()).into(),
    );
    set_prop(
        &object,
        "digest",
        js_sys::Uint8Array::from(module.program_digest.as_slice()).into(),
    );
    set_prop(
        &object,
        "buildId",
        js_sys::Uint8Array::from(module.build_id.as_slice()).into(),
    );
    set_prop(
        &object,
        "abiVersion",
        JsValue::from_f64(f64::from(module.abi_version)),
    );
    set_prop(
        &object,
        "inputs",
        JsValue::from_f64(f64::from(module.inputs)),
    );
    set_prop(
        &object,
        "uniforms",
        JsValue::from_f64(f64::from(module.uniforms)),
    );
    set_prop(
        &object,
        "hasDiscard",
        JsValue::from_bool(module.has_discard),
    );
    set_prop(&object, "usesAux", JsValue::from_bool(module.uses_aux));
    object.into()
}

/// Maps a `getParameter` result to the JS value WebGL returns for that parameter.
fn parameter_to_js(value: ParameterValue) -> JsValue {
    match value {
        ParameterValue::Int(value) => JsValue::from_f64(value as f64),
        ParameterValue::Uint(value) => JsValue::from_f64(value as f64),
        ParameterValue::Ints(values) => js_sys::Int32Array::from(values.as_slice()).into(),
        ParameterValue::Uints(values) => js_sys::Uint32Array::from(values.as_slice()).into(),
        ParameterValue::Float(value) => JsValue::from_f64(value as f64),
        ParameterValue::Floats(values) => js_sys::Float32Array::from(values.as_slice()).into(),
        ParameterValue::Bool(value) => JsValue::from_bool(value),
        ParameterValue::BoolArray(values) => {
            let array = js_sys::Array::new();
            for value in values {
                array.push(&JsValue::from_bool(value));
            }
            array.into()
        }
        ParameterValue::String(value) => JsValue::from_str(&value),
        ParameterValue::Unsupported => JsValue::NULL,
    }
}

/// The integer a scalar `get*Parameter` result carries, or `None` when it has none.
fn parameter_opt_int(value: Option<ParameterValue>) -> Option<i32> {
    match value {
        Some(ParameterValue::Int(value)) => Some(value),
        _ => None,
    }
}

/// Serializes `value` for the shim, or returns `null` when it cannot be represented.
fn to_js<T: serde::Serialize>(value: &T) -> JsValue {
    serde_wasm_bindgen::to_value(value).unwrap_or(JsValue::NULL)
}

#[cfg(test)]
mod tests {
    use super::{
        clampable_display_box, decode_transient, decoded_image, encode_wide_upload, present_frame,
        parse_html_dim_attr, quantize_rgba16_to_rgba8, rasterize_svg_image, rgba_slices_equal,
        unpremultiply_rgba8_in_place, UnpackState, MIN_DISPLAY_CLAMP_DIM,
    };
    use std::sync::atomic::Ordering;
    use std::sync::Arc;

    use kitesurf_webgl::gl::{constants, ContextConfig, GlContext};
    use kitesurf_webgl::shader::ir::GlApi;

    use crate::DomHandle;

    fn jpeg_with_exif_orientation(width: u16, height: u16, rgba: &[u8], tag: u8) -> Vec<u8> {
        let mut jpeg = Vec::new();
        let mut encoder = jpeg_encoder::Encoder::new(&mut jpeg, 100);
        encoder.set_sampling_factor(jpeg_encoder::SamplingFactor::F_1_1);
        encoder
            .encode(rgba, width, height, jpeg_encoder::ColorType::Rgba)
            .expect("jpeg encode");
        let mut exif = Vec::new();
        exif.extend_from_slice(b"Exif\0\0");
        exif.extend_from_slice(b"MM\0*");
        exif.extend_from_slice(&8u32.to_be_bytes());
        exif.extend_from_slice(&1u16.to_be_bytes());
        exif.extend_from_slice(&0x0112u16.to_be_bytes());
        exif.extend_from_slice(&3u16.to_be_bytes());
        exif.extend_from_slice(&1u32.to_be_bytes());
        exif.extend_from_slice(&[0, tag, 0, 0]);
        exif.extend_from_slice(&0u32.to_be_bytes());
        let mut out = Vec::with_capacity(jpeg.len() + exif.len() + 4);
        out.extend_from_slice(&jpeg[..2]);
        out.extend_from_slice(&[0xff, 0xe1]);
        out.extend_from_slice(&((exif.len() + 2) as u16).to_be_bytes());
        out.extend_from_slice(&exif);
        out.extend_from_slice(&jpeg[2..]);
        out
    }

    fn red_blue_split_pixels(width: u32, height: u32) -> Vec<u8> {
        let mut pixels = Vec::with_capacity((width * height * 4) as usize);
        for _ in 0..height {
            for x in 0..width {
                if x < width / 2 {
                    pixels.extend_from_slice(&[255, 0, 0, 255]);
                } else {
                    pixels.extend_from_slice(&[0, 0, 255, 255]);
                }
            }
        }
        pixels
    }

    #[test]
    fn display_clamp_skips_thumbnail_boxes() {
        // A 500x500 canvas with a 16x16 CSS box keeps its 500x500 backing store.
        assert_eq!(clampable_display_box(Some((16, 16))), None);
        let large = Some((800, 600));
        assert_eq!(clampable_display_box(large), large);
        let edge = Some((MIN_DISPLAY_CLAMP_DIM, MIN_DISPLAY_CLAMP_DIM));
        assert_eq!(clampable_display_box(edge), edge);
        let narrow = Some((800, MIN_DISPLAY_CLAMP_DIM - 1));
        assert_eq!(clampable_display_box(narrow), None);
    }

    #[test]
    fn decode_transient_applies_exif_orientation() {
        let pixels = red_blue_split_pixels(16, 8);
        let oriented = peniko::Blob::new(std::sync::Arc::new(jpeg_with_exif_orientation(
            16, 8, &pixels, 6,
        )));
        let (w, h, decoded) = decode_transient(&oriented).expect("oriented decode");
        assert_eq!((w, h), (8, 16));
        let rgba = decoded.as_slice();
        assert_eq!(rgba.len(), 8 * 16 * 4);
        assert!(
            rgba[0] > 180 && rgba[2] < 80,
            "top-left should be red: {rgba:?}"
        );
        let bottom = 8 * 8 * 4;
        assert!(
            rgba[bottom + 2] > 180 && rgba[bottom] < 80,
            "bottom-left should be blue: {rgba:?}"
        );

        let plain = peniko::Blob::new(std::sync::Arc::new(jpeg_with_exif_orientation(
            16, 8, &pixels, 1,
        )));
        let (pw, ph, plain_decoded) = decode_transient(&plain).expect("plain decode");
        assert_eq!((pw, ph), (16, 8));
        let plain_rgba = plain_decoded.as_slice();
        assert!(plain_rgba[0] > 180 && plain_rgba[2] < 80);
        let right = 8 * 4;
        assert!(plain_rgba[right + 2] > 180 && plain_rgba[right] < 80);
    }

    #[test]
    fn decode_transient_preserves_16bit_channels() {
        let mut raw = Vec::with_capacity(8 * 3);
        for step in 0u16..8 {
            raw.extend_from_slice(&[step * 64, 0, 0]);
        }
        let buffer = image::ImageBuffer::from_raw(8, 1, raw).expect("rgb16 buffer");
        let mut out = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb16(buffer)
            .write_to(&mut out, image::ImageFormat::Png)
            .expect("png encode");
        let blob = peniko::Blob::new(std::sync::Arc::new(out.into_inner()));
        let (width, height, decoded) = decode_transient(&blob).expect("decode png16");
        assert_eq!((width, height), (8, 1));
        let wide = decoded.as_u16().expect("16-bit pixels stay wide");
        let reds: Vec<u16> = wide.chunks_exact(4).map(|pixel| pixel[0]).collect();
        assert_eq!(reds, vec![0, 64, 128, 192, 256, 320, 384, 448]);
        assert!(wide.chunks_exact(4).all(|pixel| pixel[3] == 65535));
    }

    #[test]
    fn encode_wide_upload_keeps_10bit_gradient_values() {
        let mut samples = Vec::with_capacity(8 * 4);
        for step in 0u16..8 {
            samples.extend_from_slice(&[step * 64, 0, 0, 65535]);
        }
        let unpack = UnpackState {
            alignment: 1,
            flip_y: false,
            premultiply: false,
            row_length: 0,
            skip_pixels: 0,
            skip_rows: 0,
            image_height: 0,
            skip_images: 0,
        };
        let bytes = encode_wide_upload(
            &samples,
            8,
            1,
            8,
            1,
            1,
            kitesurf_webgl::gl::constants::RGBA,
            kitesurf_webgl::gl::constants::UNSIGNED_INT_2_10_10_10_REV,
            false,
            unpack,
            1 << 20,
        )
        .expect("packed upload");
        assert_eq!(bytes.len(), 8 * 4);
        let values: Vec<u32> = bytes
            .chunks_exact(4)
            .map(|chunk| u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]) & 0x3ff)
            .collect();
        assert_eq!(values, vec![0, 1, 2, 3, 4, 5, 6, 7]);
        let fallback = quantize_rgba16_to_rgba8(&samples);
        assert_eq!(&fallback[0..4], &[0, 0, 0, 255]);
    }

    #[test]
    fn rasterize_svg_image_attr_size_overrides_natural_size() {
        let svg = blitz_dom::util::parse_svg_image(
            br##"<svg xmlns="http://www.w3.org/2000/svg" width="2" height="2">
              <rect fill="#f00" width="2" height="1"/>
              <rect fill="#0f0" y="1" width="2" height="1"/>
            </svg>"##,
        )
        .expect("parse svg");
        let (w, h, pixels) = rasterize_svg_image(&svg, None, None).expect("rasterized");
        assert_eq!((w, h), (2, 2));
        let slice = pixels.as_slice();
        assert_eq!(&slice[0..4], &[255, 0, 0, 255]);
        assert_eq!(&slice[8..12], &[0, 255, 0, 255]);

        let (wa, ha, larger) = rasterize_svg_image(&svg, Some(4), Some(4)).expect("attr override");
        assert_eq!((wa, ha), (4, 4));
        let scaled = larger.as_slice();
        assert_eq!(scaled.len(), 4 * 4 * 4);
        assert_eq!(&scaled[0..4], &[255, 0, 0, 255]);
        assert_eq!(&scaled[(3 * 4) * 4..(3 * 4 + 1) * 4], &[0, 255, 0, 255]);

        let (wz, hz, empty) = rasterize_svg_image(&svg, Some(0), Some(0)).expect("zero attrs");
        assert_eq!((wz, hz), (0, 0));
        assert!(empty.as_slice().is_empty());

        let viewbox_only = blitz_dom::util::parse_svg_image(
            br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100">
              <rect width="50" height="50" fill="blue"/>
              <rect x="50" y="50" width="50" height="50" fill="yellow"/>
            </svg>"#,
        )
        .expect("parse viewbox svg");
        let (w0, h0, empty) = rasterize_svg_image(&viewbox_only, None, None).expect("zero sized");
        assert_eq!((w0, h0), (0, 0));
        assert!(empty.as_slice().is_empty());

        let (ws, hs, scaled) =
            rasterize_svg_image(&viewbox_only, Some(4), Some(4)).expect("attr sized");
        assert_eq!((ws, hs), (4, 4));
        let s = scaled.as_slice();
        assert_eq!(&s[0..4], &[0, 0, 255, 255]);
        assert_eq!(&s[12..16], &[0, 0, 0, 0]);
        assert_eq!(&s[(3 * 4 + 3) * 4..(3 * 4 + 4) * 4], &[255, 255, 0, 255]);
    }

    #[test]
    fn uninitialized_canvas_uses_html_attributes_for_zeroed_pixels() {
        let dom = DomHandle::new(
            "<!doctype html><canvas width=16 height=16></canvas>",
            "https://page.test/",
        );
        let canvas = dom.query_selector("canvas").expect("canvas") as u32;
        let internal = dom.resolve_node_id(canvas).expect("internal node");
        let (w, h, pixels) = decoded_image(&dom, canvas, internal).expect("decoded canvas");
        assert_eq!((w, h), (16, 16));
        assert_eq!(pixels.as_slice().len(), 16 * 16 * 4);
        assert!(pixels.as_slice().iter().all(|&byte| byte == 0));

        let zero = DomHandle::new(
            "<!doctype html><canvas width=0 height=0></canvas>",
            "https://page.test/",
        );
        let canvas = zero.query_selector("canvas").expect("canvas") as u32;
        let internal = zero.resolve_node_id(canvas).expect("internal node");
        let (w, h, pixels) = decoded_image(&zero, canvas, internal).expect("zero canvas");
        assert_eq!((w, h), (0, 0));
        assert!(pixels.as_slice().is_empty());
    }

    fn present_test_context(width: u32, height: u32, premultiplied_alpha: bool) -> GlContext {
        GlContext::new(ContextConfig {
            width,
            height,
            api: GlApi::WebGl1,
            depth: true,
            stencil: true,
            alpha: true,
            premultiplied_alpha,
            preserve_drawing_buffer: true,
            max_memory_bytes: 1 << 20,
        })
        .expect("test context")
    }

    #[test]
    fn present_frame_skips_unchanged_buffer_and_clear_invalidates_gate() {
        for premultiplied in [false, true] {
            let mut ctx = present_test_context(4, 4, premultiplied);
            let (w, h, hash, pixels) =
                present_frame(&ctx, None, premultiplied).expect("first frame");
            assert_eq!((w, h), (4, 4));
            let first = Arc::new(pixels);
            let prev = (w, h, hash, Arc::downgrade(&first));
            let copies = super::PRESENT_COPIES.load(Ordering::Relaxed);
            assert!(
                present_frame(&ctx, Some(&prev), premultiplied).is_none(),
                "an unchanged buffer must not be copied, premultiplied {premultiplied}"
            );
            assert_eq!(super::PRESENT_COPIES.load(Ordering::Relaxed), copies);

            ctx.clear_color(0.5, 0.25, 0.125, 0.5);
            ctx.clear(constants::COLOR_BUFFER_BIT);
            let (_, _, next_hash, next) =
                present_frame(&ctx, Some(&prev), premultiplied).expect("cleared frame");
            assert_ne!(next_hash, hash, "a clear must invalidate the gate");
            if premultiplied {
                assert_eq!(&next[0..4], &[255, 128, 64, 128]);
            }
            assert!(super::PRESENT_COPIES.load(Ordering::Relaxed) > copies);

            let next = Arc::new(next);
            let prev = (w, h, next_hash, Arc::downgrade(&next));
            let copies = super::PRESENT_COPIES.load(Ordering::Relaxed);
            assert!(present_frame(&ctx, Some(&prev), premultiplied).is_none());
            assert_eq!(super::PRESENT_COPIES.load(Ordering::Relaxed), copies);
        }
    }

    #[test]
    fn unpremultiply_rgba8_restores_straight_channels_and_preserves_edges() {
        let mut rgba = [0, 0, 0, 0, 128, 64, 32, 128, 10, 20, 30, 255];
        unpremultiply_rgba8_in_place(&mut rgba);
        assert_eq!(&rgba[0..4], &[0, 0, 0, 0]);
        assert_eq!(&rgba[4..8], &[255, 128, 64, 128]);
        assert_eq!(&rgba[8..12], &[10, 20, 30, 255]);
        assert_eq!(parse_html_dim_attr(" 100px"), Some(100));
        assert_eq!(parse_html_dim_attr("abc"), None);
    }

    #[test]
    fn rgba_slices_equal_matches_equality_on_all_lengths() {
        assert!(rgba_slices_equal(&[], &[]));
        for len in [0usize, 1, 15, 16, 63, 64, 65, 127, 128, 129, 256, 4097] {
            let bytes: Vec<u8> = (0..len).map(|i| (i * 37 + 11) as u8).collect();
            assert!(rgba_slices_equal(&bytes, &bytes.clone()), "len {len}");
        }
    }

    #[test]
    fn rgba_slices_equal_rejects_length_mismatch() {
        let bytes: Vec<u8> = (0..130).map(|i| (i * 37 + 11) as u8).collect();
        for len in 0..bytes.len() {
            assert!(!rgba_slices_equal(&bytes[..len], &bytes), "prefix {len}");
            assert!(!rgba_slices_equal(&bytes, &bytes[..len]), "prefix {len}");
        }
    }

    #[test]
    fn rgba_slices_equal_detects_single_bit_at_every_offset() {
        for len in [1usize, 15, 16, 63, 64, 65, 127, 128, 129, 130] {
            let base: Vec<u8> = (0..len).map(|i| (i * 37 + 11) as u8).collect();
            for offset in 0..len {
                for bit in [0x01u8, 0x80] {
                    let mut flipped = base.clone();
                    flipped[offset] ^= bit;
                    assert!(
                        !rgba_slices_equal(&base, &flipped),
                        "len {len} offset {offset}"
                    );
                    assert!(
                        !rgba_slices_equal(&flipped, &base),
                        "len {len} offset {offset}"
                    );
                }
            }
        }
    }

    #[test]
    fn rgba_slices_equal_detects_each_lane_and_tail_diff() {
        let base: Vec<u8> = (0..130).map(|i| (i * 37 + 11) as u8).collect();
        for offset in [
            0usize, 15, 16, 31, 32, 47, 48, 63, 64, 79, 80, 95, 96, 111, 112, 127, 128, 129,
        ] {
            let mut changed = base.clone();
            changed[offset] ^= 0x80;
            assert!(!rgba_slices_equal(&base, &changed), "offset {offset}");
        }
        for len in [65usize, 127, 129] {
            let mut tail = base[..len].to_vec();
            tail[len - 1] ^= 1;
            assert!(!rgba_slices_equal(&base[..len], &tail), "tail len {len}");
        }
    }

    #[test]
    fn rgba_slices_equal_accepts_full_hd_frame() {
        let frame: Vec<u8> = (0..1920 * 1080 * 4).map(|i| (i % 251) as u8).collect();
        assert!(rgba_slices_equal(&frame, &frame.clone()));
        let mut changed = frame.clone();
        let last = changed.len() - 1;
        changed[last] ^= 1;
        assert!(!rgba_slices_equal(&frame, &changed));
    }
}
